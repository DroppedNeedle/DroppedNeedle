//! Transport DTOs for the collections routes. Wire format is snake_case.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

pub use super::rotation::RotationIdea;
use super::state::AutoDownloadState;
use super::store::ratings::RatedKind;
use crate::local::models::LibraryPlace;

// Playlists.

/// What a playlist's source files a song's album as: the values of
/// `catalog_playlist_source_songs.album_kind`. Any other value the source
/// sends is stored as none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceAlbumKind {
    /// An album.
    Album,
    /// A single or an EP.
    Single,
    /// A compilation: a greatest hits, a soundtrack, a various-artists set.
    Compilation,
}

droppedneedle_kernel::spelled!(SourceAlbumKind {
    Album => "album",
    Single => "single",
    Compilation => "compilation",
});

/// How a synced song's album was chosen when it is not the source's own
/// filing: the values of `catalog_playlist_source_songs.album_pick`. No
/// value is as the source files it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlbumPick {
    /// Moved to the artist's own album, where the same recording is.
    OwnAlbum,
    /// A person kept the source's album over the artist's own.
    KeptSpotify,
}

droppedneedle_kernel::spelled!(AlbumPick {
    OwnAlbum => "own_album",
    KeptSpotify => "kept_spotify",
});

/// What a sync filed for a song: the values of
/// `catalog_playlist_source_songs.filed_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FiledKind {
    /// The song's album.
    Album,
    /// The song alone.
    Track,
}

droppedneedle_kernel::spelled!(FiledKind {
    Album => "album",
    Track => "track",
});

/// One track inside a playlist.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistTrack {
    /// Track row id.
    pub id: String,
    /// Zero-based position in the playlist.
    pub position: usize,
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album name.
    pub album_name: String,
    /// Album id, when the track resolved to the library.
    pub album_id: Option<String>,
    /// Artist id, when resolved.
    pub artist_id: Option<String>,
    /// Library track source id, when resolved.
    pub track_source_id: Option<String>,
    /// Cover art address, when known: one of DroppedNeedle's own cover
    /// routes, root-relative, or an https image on Spotify, Deezer, Last.fm,
    /// TheAudioDB or YouTube. Any other stored address reads as null.
    pub cover_url: Option<String>,
    /// Preferred source type, empty when unresolved.
    pub source_type: String,
    /// Sources carrying this track, when known.
    pub available_sources: Option<Vec<String>>,
    /// Audio format, when known.
    pub format: Option<String>,
    /// Track number, when known.
    pub track_number: Option<i32>,
    /// Disc number, when known.
    pub disc_number: Option<i32>,
    /// Duration in seconds, when known.
    pub duration: Option<f64>,
    /// Row creation time, epoch seconds.
    pub created_at: u64,
    /// Plex rating key, when the track came from Plex.
    pub plex_rating_key: Option<String>,
    /// Local library file id, when the track resolved locally.
    pub library_file_id: Option<String>,
    /// The MusicBrainz recording `source_type` gave for this entry, when
    /// known.
    pub recording_mbid: Option<String>,
    /// The live library album its file is on, when the song resolved to
    /// the library: what Add names.
    #[serde(default)]
    pub local_album_id: Option<String>,
    /// Where that album stands in the caller's library, on a playlist's
    /// detail; absent where a read did not work it out (the player apps'),
    /// and `not_held` for a song with no library file. A restricted
    /// person's own song `waiting` does not play until approved.
    #[serde(default)]
    pub place: Option<crate::local::models::LibraryPlace>,
}

/// Where a playlist came from, as the server tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistKind {
    /// Made by a person.
    Own,
    /// Imported from another service or a file.
    Imported,
    /// The Weekly Mix the app makes.
    WeeklyMix,
    /// A list on rotation the app makes from the owner's library.
    Rotation,
    /// A list Discover keeps for its owner's apps: the library's tracks of
    /// their weekly set, their own shelves or a Daily Mix. The web list
    /// leaves these out.
    Discover,
}

/// A list on rotation, as its owner reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RotationInfo {
    /// The idea it is made from.
    pub idea: RotationIdea,
    /// The decade it shows, for the decade idea: 1990 for the 1990s.
    pub decade: Option<i32>,
    /// The calendar year it counts, for Needle Drop: 2026 for Needle Drop 2026.
    pub year: Option<i32>,
    /// True when the owner keeps it on rotation past Monday.
    pub pinned: bool,
    /// True for the ideas that stay on whenever they have songs.
    pub always_on: bool,
    /// When the lists on rotation next change: Monday 00:00 UTC, epoch
    /// seconds.
    pub next_change_at: u64,
}

/// A person's lists on rotation, from their stored rows.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RotationStatus {
    /// False when they turned lists on rotation off.
    pub enabled: bool,
    /// True when the lists drawn from the whole library put the songs by
    /// the artists of their taste first; on until they turn it off.
    pub follow_taste: bool,
    /// When the lists next change: Monday 00:00 UTC, epoch seconds.
    pub next_change_at: u64,
    /// Ideas with enough songs that are not live now, in idea order.
    pub waiting: Vec<RotationIdea>,
    /// Ideas with some songs but too few to go live, in idea order.
    pub thin: Vec<RotationIdea>,
}

/// Body that turns lists on rotation on or off, or makes them follow the
/// person's taste or not. A switch it leaves out stays as it is.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RotationSwitchBody {
    /// True turns them on.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// True puts the songs by the artists of their taste first.
    #[serde(default)]
    pub follow_taste: Option<bool>,
}

/// Body that keeps a list on rotation past Monday, or lets it go.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RotationPinBody {
    /// True keeps it on rotation.
    pub pinned: bool,
}

/// Why an owner's enabled playlist sync needs attention on the playlists list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistSyncAttentionKind {
    /// The playlist's sync source is turned off on this server.
    SourceOff,
    /// No link, a link that no longer opens, or a credential the source refused.
    NotLinked,
    /// Liked Songs without the permission to read them.
    NeedsReconnect,
    /// The source no longer has the playlist, or no longer gives its songs.
    PlaylistGone,
    /// The source could not be reached, failed, or answered something unreadable.
    Unavailable,
    /// The source asked to slow down.
    RateLimited,
    /// New songs could not be saved.
    SaveFailed,
    /// An admin turned down requests for this playlist.
    GrantRejected,
    /// An admin took back requests for this playlist.
    GrantRevoked,
    /// The owner's request limit is full.
    HoldQuota,
    /// Storage is full.
    HoldStorage,
}

/// Summary attention badge for an owner's enabled playlist sync.
/// Strictly owner-only; omitted when sync is off, healthy, or the caller does
/// not own the playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSyncAttention {
    /// Most pressing reason the sync needs attention.
    pub kind: PlaylistSyncAttentionKind,
    /// True when syncing itself stopped (`source_off` or a pass failure),
    /// false when only requests are held (`grant` or `hold`).
    pub stopped: bool,
}

/// Playlist summary for lists and visibility answers.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSummary {
    /// Playlist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Track count.
    pub track_count: usize,
    /// Total duration in seconds, when any track reports one.
    pub total_duration: Option<f64>,
    /// Up to four track covers for the list tile.
    pub cover_urls: Vec<String>,
    /// Custom cover URL, when one was uploaded.
    pub custom_cover_url: Option<String>,
    /// Import provenance (`<source>:<id>`), when the playlist was imported.
    pub source_ref: Option<String>,
    /// Creation time, epoch seconds.
    pub created_at: u64,
    /// Last mutation time, epoch seconds.
    pub updated_at: u64,
    /// Public playlists are visible to other users.
    pub is_public: bool,
    /// True when the caller owns the playlist.
    pub is_owner: bool,
    /// True when the caller owns the playlist and shares it with chosen
    /// people.
    pub is_shared: bool,
    /// True when the caller may change its songs: they own it, or it is
    /// shared with them to edit.
    pub can_edit: bool,
    /// True when the caller may delete it: its owner, or an admin when it
    /// has no owner.
    pub can_delete: bool,
    /// Owner display name. To anyone but the owner, only a name the owner
    /// chose; None when they chose none or it has no owner.
    pub owner_name: Option<String>,
    /// Always false on a full summary; true on redacted rows.
    pub is_redacted: bool,
    /// Where it came from.
    pub kind: PlaylistKind,
    /// The list on rotation it is, when it is one.
    pub rotation: Option<RotationInfo>,
    /// Why an enabled sync on this playlist needs attention, when it does.
    /// Strictly owner-only; omitted for non-owners and healthy/off syncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_attention: Option<PlaylistSyncAttention>,
}

/// Full playlist detail: summary fields plus tracks.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistDetail {
    /// Playlist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Up to four track covers for the header.
    pub cover_urls: Vec<String>,
    /// Custom cover URL, when one was uploaded.
    pub custom_cover_url: Option<String>,
    /// Import provenance (`<source>:<id>`), when the playlist was imported.
    pub source_ref: Option<String>,
    /// Tracks in position order.
    pub tracks: Vec<PlaylistTrack>,
    /// Track count.
    pub track_count: usize,
    /// Total duration in seconds, when any track reports one.
    pub total_duration: Option<f64>,
    /// Creation time, epoch seconds.
    pub created_at: u64,
    /// Last mutation time, epoch seconds.
    pub updated_at: u64,
    /// Public playlists are visible to other users.
    pub is_public: bool,
    /// True when the caller owns the playlist.
    pub is_owner: bool,
    /// True when the caller owns the playlist and shares it with chosen
    /// people.
    pub is_shared: bool,
    /// True when the caller may change its songs: they own it, or it is
    /// shared with them to edit.
    pub can_edit: bool,
    /// True when the caller may delete it: its owner, or an admin when it
    /// has no owner.
    pub can_delete: bool,
    /// Owner display name. To anyone but the owner, only a name the owner
    /// chose; None when they chose none or it has no owner.
    pub owner_name: Option<String>,
    /// Always false on a full detail; true on redacted rows.
    pub is_redacted: bool,
    /// Where it came from.
    pub kind: PlaylistKind,
    /// The list on rotation it is, when it is one.
    pub rotation: Option<RotationInfo>,
}

/// A private playlist the caller may not read: existence, count, and owner
/// only. Never the name, tracks, or covers. An admin also gets the ones with
/// no owner, which they may delete.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RedactedPlaylist {
    /// Playlist id.
    pub id: String,
    /// Track count.
    pub track_count: usize,
    /// Owner display name, only when the owner chose it. None when they
    /// chose none or it has no owner.
    pub owner_name: Option<String>,
    /// True for an admin when it has no owner.
    pub can_delete: bool,
    /// Always true.
    pub is_redacted: bool,
}

/// One row of the playlist list: a full summary or a redacted stub.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum PlaylistListItem {
    /// Full summary for owned and public playlists.
    Full(PlaylistSummary),
    /// Redacted stub for other users' private playlists.
    Redacted(RedactedPlaylist),
}

/// Playlist list answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistListResponse {
    /// Playlists visible to the caller.
    pub playlists: Vec<PlaylistListItem>,
}

/// File a playlist export is written as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// Extended M3U, the format Navidrome reads.
    #[default]
    M3u8,
    /// CSV with a header row.
    Csv,
}

/// Playlist export query.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ExportQuery {
    /// `m3u8` (default) or `csv`.
    pub format: Option<ExportFormat>,
    /// Added before each entry's path, for a player that stores music under
    /// a folder of its own. At most 200 characters; no control characters.
    pub prefix: Option<String>,
}

/// File a playlist import is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImportFormat {
    /// Extended M3U (`.m3u` or `.m3u8`).
    M3u8,
    /// CSV with a header row.
    Csv,
}

/// Playlist import body. `content` is capped at 2 MB.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ImportPlaylistBody {
    /// Name for the new playlist. Must not be blank.
    pub name: String,
    /// The file's format.
    pub format: ImportFormat,
    /// The file's text.
    pub content: String,
    /// Leave out the rows the library lacks. Off by default, so an import
    /// keeps them as entries to request.
    #[serde(default)]
    pub library_only: bool,
}

/// One entry an import could not match.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportUnmatched {
    /// Title the file gave, or its file name when it gave none.
    pub title: String,
    /// Artist the file gave, empty when it gave none.
    pub artist: String,
    /// Why the entry was left out.
    pub reason: ImportUnmatchedReason,
}

/// Why an import left an entry out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportUnmatchedReason {
    /// The entry names no path, title or artist.
    NamesNothing,
    /// No live local file matches it.
    NoMatch,
    /// An earlier entry in the file already added that track.
    Duplicate,
}

/// Playlist import answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportPlaylistResponse {
    /// The new playlist's id.
    pub playlist_id: String,
    /// Its name as stored.
    pub name: String,
    /// Entries that became playlist tracks.
    pub matched: usize,
    /// Entries the library lacks, kept with no source to request.
    pub kept: usize,
    /// Entries that did not, in file order.
    pub unmatched: Vec<ImportUnmatched>,
    /// Entries past the 10,000 an import reads, counted but not read.
    pub over_limit: usize,
}

/// Create-playlist body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreatePlaylistBody {
    /// Display name. Must not be blank.
    pub name: String,
    /// Import provenance (`<source>:<id>`), when the playlist was imported.
    pub source_ref: Option<String>,
}

/// Rename-playlist body. A missing name leaves the playlist unchanged.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpdatePlaylistBody {
    /// New display name. Must not be blank when present.
    pub name: Option<String>,
}

/// Visibility-toggle body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VisibilityBody {
    /// True makes the playlist public; false makes it private.
    pub is_public: bool,
}

/// One person a playlist is shared with.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaylistMember {
    /// User id.
    pub user_id: String,
    /// Display name.
    pub display_name: String,
    /// True when they may change its songs.
    pub can_edit: bool,
}

/// The people a playlist is shared with, first shared first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MembersResponse {
    /// Members.
    pub members: Vec<PlaylistMember>,
}

/// One of a person's playlist folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistFolder {
    /// Folder id.
    pub id: String,
    /// Name.
    pub name: String,
    /// The folder it sits in; none at the top.
    pub parent_id: Option<String>,
    /// Its place among its parent's items, as the person set it; none
    /// sorts after the rest, by name.
    pub sort_order: Option<i64>,
}

/// Where a person filed one playlist: in a folder, or at the top.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistPlacement {
    /// Playlist id.
    pub playlist_id: String,
    /// The folder; none at the top.
    pub folder_id: Option<String>,
    /// Its place among the folder's items.
    pub sort_order: Option<i64>,
}

/// A person's playlist folders and where they filed their playlists. A
/// playlist with no placement shows at the top.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistFoldersResponse {
    /// Every folder, flat: `parent_id` builds the tree.
    pub folders: Vec<PlaylistFolder>,
    /// Every placement of a playlist they may still read.
    pub placements: Vec<PlaylistPlacement>,
}

/// New folder body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateFolderBody {
    /// Name.
    pub name: String,
    /// The folder to make it in; none for the top.
    #[serde(default)]
    pub parent_id: Option<String>,
}

/// Folder change body: each field given changes, at least one.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateFolderBody {
    /// New name.
    #[serde(default)]
    pub name: Option<String>,
    /// The folder to move it into; `null` moves it to the top. Leaving it
    /// out keeps it where it is.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub parent_id: Option<Option<String>>,
}

/// Tell "sent as null" (`Some(None)`) apart from "left out" (`None`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// File a playlist in one folder, out of any others.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MovePlaylistBody {
    /// The folder; none for the top.
    #[serde(default)]
    pub folder_id: Option<String>,
}

/// Share-with body: everyone the playlist is shared with, replacing the
/// list; empty unshares it from everyone.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MembersBody {
    /// User ids.
    pub user_ids: Vec<String>,
    /// Those of them who may change its songs.
    #[serde(default)]
    pub editor_ids: Vec<String>,
}

/// One track to add.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TrackInput {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album name.
    pub album_name: String,
    /// Album id, when known.
    pub album_id: Option<String>,
    /// Artist id, when known.
    pub artist_id: Option<String>,
    /// Library track source id, when known.
    pub track_source_id: Option<String>,
    /// Cover art address, when known. Kept only when it is one of
    /// DroppedNeedle's own cover routes (a base path before `/api/v3/` is
    /// cut off) or an https image on Spotify, Deezer, Last.fm, TheAudioDB or
    /// YouTube; any other address is dropped and the track is still added.
    pub cover_url: Option<String>,
    /// Preferred source type.
    #[serde(default)]
    pub source_type: String,
    /// Sources carrying this track, when known.
    pub available_sources: Option<Vec<String>>,
    /// Audio format, when known.
    pub format: Option<String>,
    /// Track number, when known.
    pub track_number: Option<i32>,
    /// Disc number, when known.
    pub disc_number: Option<i32>,
    /// Duration in seconds, when known.
    pub duration: Option<f64>,
    /// Plex rating key, when the track came from Plex.
    pub plex_rating_key: Option<String>,
    /// The MusicBrainz recording `source_type` gave for this entry. Anything
    /// that is not an MBID is left out.
    pub recording_mbid: Option<String>,
}

/// Add-tracks body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddTracksBody {
    /// Tracks to append or insert.
    pub tracks: Vec<TrackInput>,
    /// Insert position. Missing appends; past-the-end clamps.
    pub position: Option<usize>,
}

/// Added-tracks answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddTracksResponse {
    /// The added tracks with their ids and positions.
    pub tracks: Vec<PlaylistTrack>,
}

/// Bulk-remove body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RemoveTracksBody {
    /// Track row ids to remove.
    pub track_ids: Vec<String>,
}

/// Bulk-remove answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RemoveTracksResponse {
    /// Always "ok".
    pub status: String,
    /// Human message.
    pub message: String,
    /// How many rows were removed.
    pub removed: usize,
}

/// Reorder body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReorderBody {
    /// Track row id to move.
    pub track_id: String,
    /// Desired position. Past-the-end clamps to the last slot.
    pub new_position: usize,
}

/// Reorder answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReorderResponse {
    /// Always "ok".
    pub status: String,
    /// Human message.
    pub message: String,
    /// Where the track actually landed.
    pub actual_position: usize,
}

/// Track source-update body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpdateTrackBody {
    /// Preferred source type.
    pub source_type: Option<String>,
    /// Sources carrying this track.
    pub available_sources: Option<Vec<String>>,
}

/// Track identity for membership checks.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TrackIdentifier {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album name.
    pub album_name: String,
    /// The library file, when the track is one: its other copies are the
    /// files of its verified recording.
    #[serde(default)]
    pub local_track_id: Option<String>,
    /// The recording a track with no library file names.
    #[serde(default)]
    pub recording_mbid: Option<String>,
}

/// Membership-check body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CheckTracksBody {
    /// Tracks to look up.
    pub tracks: Vec<TrackIdentifier>,
}

/// Membership-check answer: each request index maps to the ids of the
/// caller's visible playlists holding that track.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CheckTracksResponse {
    /// Request index (as a string) to playlist ids.
    pub membership: HashMap<String, Vec<String>>,
    /// Request index (as a string) to the caller's editable playlists that
    /// hold another copy of the track's recording; absent for none.
    #[serde(default)]
    pub other_copies: HashMap<String, Vec<HeldCopy>>,
}

/// An editable playlist holding another copy of an asked recording.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HeldCopy {
    /// The playlist.
    pub playlist_id: String,
    /// The library album of the copy it holds; `None` for an entry with
    /// no library file.
    pub album_title: Option<String>,
}

/// Source-resolution answer: each track id maps to its known sources.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResolveSourcesResponse {
    /// Track id to sources.
    pub sources: HashMap<String, Vec<String>>,
}

/// Cover-upload body: the image as base64 in JSON.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CoverUploadBody {
    /// Base64-encoded image bytes (png, jpeg, or webp, max 5 MiB decoded).
    pub image_base64: String,
    /// Mime type of the image.
    pub content_type: String,
}

/// Cover-upload answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CoverUploadResponse {
    /// URL serving the uploaded cover.
    pub cover_url: String,
}

/// Generic status answer for deletes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StatusResponse {
    /// Always "ok".
    pub status: String,
    /// Human message.
    pub message: String,
}

// Favorites.

/// Set-favorite body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetFavoriteBody {
    /// True favorites the item; false unfavorites it.
    pub favorited: bool,
    /// Display name to keep, when favoriting.
    pub name: Option<String>,
}

/// Favorite-status answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FavoriteStatusResponse {
    /// Favorited kind.
    pub kind: String,
    /// The id the favourite is stored under: the item's current id, which
    /// differs from the one sent after a merge.
    pub item_id: String,
    /// Current state.
    pub favorited: bool,
}

// Ratings.

/// Set-rating body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetRatingBody {
    /// 1 to 5 stars, or 0 to clear the rating.
    pub rating: u8,
    /// Rate or clear every playable copy of the track's verified recording
    /// with it, for the caller only. An unverified track rates just itself
    /// and answers an empty `recording_copy_ids`. Tracks only.
    #[serde(default)]
    pub include_recording_copies: bool,
}

/// Rating-status answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RatingStatusResponse {
    /// Rated kind.
    pub kind: RatedKind,
    /// The id the rating is stored under: the item's current id, which
    /// differs from the one sent after a merge.
    pub item_id: String,
    /// The caller's rating now, 0 when cleared.
    pub rating: u8,
    /// The copies the rating was written to when the body asked for every
    /// copy and the track is verified, this one included; else empty.
    pub recording_copy_ids: Vec<String>,
}

/// Rating-lookup body: local ids of each kind, at most 1000 of each.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct RatingLookupBody {
    /// Album ids.
    #[serde(default)]
    pub album_ids: Vec<String>,
    /// Track ids.
    #[serde(default)]
    pub track_ids: Vec<String>,
    /// Artist ids.
    #[serde(default)]
    pub artist_ids: Vec<String>,
}

/// The caller's ratings of the looked-up ids. Each map holds only the ids
/// the caller rated: an absent id is not rated.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RatingLookupResponse {
    /// Album id to rating.
    pub albums: HashMap<String, u8>,
    /// Track id to rating.
    pub tracks: HashMap<String, u8>,
    /// Artist id to rating.
    pub artists: HashMap<String, u8>,
}

// Follows.

/// Follow-status answer for one artist.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FollowStatusResponse {
    /// Artist MBID.
    pub artist_mbid: String,
    /// Whether the caller follows the artist.
    pub followed: bool,
    /// Whether auto-download is wanted.
    pub auto_download: bool,
    /// Approval state of the auto-download ask.
    pub auto_download_state: AutoDownloadState,
}

/// One followed artist.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FollowedArtist {
    /// Artist MBID.
    pub artist_mbid: String,
    /// Artist name as known when followed.
    pub name: String,
    /// Whether auto-download is wanted.
    pub auto_download: bool,
    /// Approval state of the auto-download ask.
    pub auto_download_state: AutoDownloadState,
    /// When the follow started, epoch seconds.
    pub followed_at: u64,
}

/// Followed-artist list answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FollowedArtistListResponse {
    /// Followed artists.
    pub artists: Vec<FollowedArtist>,
}

/// One new-release sighting.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewReleaseItem {
    /// Release-group MBID.
    pub release_group_mbid: String,
    /// Release title.
    pub title: String,
    /// Artist name.
    pub artist_name: String,
    /// Artist MBID.
    pub artist_mbid: String,
    /// Release-group primary type, when known.
    pub primary_type: Option<String>,
    /// First release date, when known.
    pub first_release_date: Option<String>,
    /// True when the server holds the album.
    pub in_library: bool,
    /// Where the album stands in the reader's library. Only the release
    /// log lists albums that are theirs.
    pub place: LibraryPlace,
    /// The copy the server holds, to Add, when the album is on the server
    /// but not the reader's.
    pub local_album_id: Option<String>,
}

/// Which release-date window the followed-artist release log reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseWindow {
    /// Releases already out within the `days` lookback (default).
    #[default]
    Recent,
    /// Strictly future releases (`first_release_date > today`), soonest first.
    Upcoming,
}

/// Release log window: `days` 1-365 (default 30), `limit` 1-500
/// (default 8), `include_owned` (default true), `window` (`recent` default
/// or `upcoming`).
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RecentReleasesQuery {
    /// Window in days, 1-365 (default 30; ignored when `window = upcoming`).
    pub days: Option<u32>,
    /// Most rows returned, 1-500 (default 8).
    pub limit: Option<usize>,
    /// Keep albums the library already holds (default true).
    pub include_owned: Option<bool>,
    /// `recent` (default) or `upcoming`.
    pub window: Option<ReleaseWindow>,
}

/// New-release list answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NewReleaseListResponse {
    /// Sightings for followed artists, newest first.
    pub items: Vec<NewReleaseItem>,
    /// Rows the filter matches, beyond this page too.
    pub total: usize,
}

/// Unseen-count answer.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnseenCountResponse {
    /// Sightings newer than the caller's seen watermark.
    pub count: usize,
}
