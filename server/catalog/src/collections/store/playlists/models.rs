//! Playlist store row, entry, sync, and scoped-handle types.

use super::super::super::db::CollectionsDb;
use super::super::super::models::{AlbumPick, FiledKind, PlaylistSyncAttention, SourceAlbumKind};
use super::super::super::rotation::RotationIdea;

/// Import provenance (`catalog_playlists.source_ref`) for a user's Spotify
/// Liked Songs playlist.
pub const SPOTIFY_LIKED_SOURCE_REF: &str = "spotify:liked";

/// One playlist with its list aggregates.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRow {
    /// Playlist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Owning user id. A playlist from v2 with no owner has none.
    pub owner_id: Option<String>,
    /// Owner display name, else username, when the owner still exists:
    /// what the owner reads.
    pub owner_name: Option<String>,
    /// The owner's display name when they chose it: the only name of
    /// theirs another user may see.
    pub owner_listed_name: Option<String>,
    /// Public playlists are visible to every user.
    pub is_public: bool,
    /// Import provenance (`<source>:<id>`).
    pub source_ref: Option<String>,
    /// Creation time, epoch seconds.
    pub created_at: u64,
    /// Last mutation time, epoch seconds.
    pub updated_at: u64,
    /// True when an uploaded cover exists.
    pub has_cover: bool,
    /// Every entry.
    pub track_count: usize,
    /// Summed entry durations, seconds, when any entry has one.
    pub total_duration: Option<f64>,
    /// Entries pointing at a library file.
    pub streamable_count: usize,
    /// Summed durations of those entries, seconds.
    pub streamable_duration: f64,
    /// True when the playlist is shared with the user reading it.
    pub shared_with_caller: bool,
    /// True when it is shared with the user reading it to edit.
    pub shared_to_edit: bool,
    /// True when the playlist is shared with anyone.
    pub has_members: bool,
    /// Up to four entry covers in position order.
    pub cover_urls: Vec<String>,
    /// The list on rotation it is, when it is one.
    pub rotation: Option<RotationMark>,
    /// Why an enabled sync on this playlist needs attention, when it does.
    /// Populated only for the owner in [`VisiblePlaylists::list_with_sync`].
    pub sync_attention: Option<PlaylistSyncAttention>,
}

impl PlaylistRow {
    /// Whether only the app writes it: a list on rotation, or a list
    /// Discover keeps for its owner's apps.
    pub fn app_kept(&self) -> bool {
        self.rotation.is_some()
            || self
                .source_ref
                .as_deref()
                .is_some_and(crate::collections::discover_lists::is_discover_list)
    }
}

/// What makes a playlist a list on rotation: its row in
/// `catalog_rotation_lists`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotationMark {
    /// The idea it is made from.
    pub idea: RotationIdea,
    /// The decade it shows, for the decade idea.
    pub decade: Option<i32>,
    /// True when its owner keeps it on rotation.
    pub pinned: bool,
    /// When it was last live, ms; none when never stamped.
    pub last_live_at: Option<i64>,
}

/// One row of the full list: a playlist the caller may read, or only the
/// existence of another user's private one.
#[derive(Debug, Clone, PartialEq)]
pub enum Listed {
    /// A playlist the caller may read.
    Readable(PlaylistRow),
    /// Another user's private playlist, or a private one with no owner.
    Hidden {
        /// Playlist id.
        id: String,
        /// Owning user id, when it has an owner.
        owner_id: Option<String>,
        /// Every entry.
        track_count: usize,
        /// The owner's display name, when they chose it.
        owner_name: Option<String>,
    },
}

/// One entry to insert.
#[derive(Debug, Clone, Default)]
pub struct NewEntry {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album name.
    pub album_name: String,
    /// Album id.
    pub album_id: Option<String>,
    /// Artist id.
    pub artist_id: Option<String>,
    /// Source-specific track id.
    pub track_source_id: Option<String>,
    /// Cover URL; stored only when `entry_cover` keeps it.
    pub cover_url: Option<String>,
    /// Preferred source type.
    pub source_type: String,
    /// Sources carrying the track.
    pub available_sources: Option<Vec<String>>,
    /// Audio format.
    pub format: Option<String>,
    /// Track number.
    pub track_number: Option<i32>,
    /// Disc number.
    pub disc_number: Option<i32>,
    /// Duration, seconds.
    pub duration: Option<f64>,
    /// Plex rating key.
    pub plex_rating_key: Option<String>,
    /// Local track id, when the entry is a library file.
    pub library_file_id: Option<String>,
    /// The recording `source_type` gave for this entry, lowercase, when
    /// known.
    pub recording_mbid: Option<String>,
    /// The ISRC a playlist file gave for an entry the library lacked,
    /// uppercased.
    pub isrc: Option<String>,
}

/// What a playlist's source said about one song's album, kept with the
/// song so its album can be looked for again without asking the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceAlbum {
    /// The source's album id.
    pub source_id: Option<String>,
    /// Album title.
    pub title: String,
    /// The album's first artist.
    pub artist: String,
    /// What the source files the album as.
    pub kind: Option<SourceAlbumKind>,
    /// Tracks on the album, as the source counts them.
    pub tracks: Option<u32>,
}

/// The album a playlist entry's source lists it on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntrySourceAlbum {
    /// The source's album id.
    pub source_id: Option<String>,
    /// The album's title, when a sync asks for the song on the artist's
    /// own album instead.
    pub listed_on: Option<String>,
    /// The source album's title.
    pub album_title: String,
    /// The source album's first artist.
    pub album_artist: String,
    /// What the source files the album as.
    pub album_kind: Option<SourceAlbumKind>,
    /// Tracks on the album, as the source counts them.
    pub album_tracks: Option<u32>,
    /// How its album was chosen, when not as the source files it.
    pub album_pick: Option<AlbumPick>,
}

/// One entry of a playlist with its source song's album context, for manual
/// album matching and clearing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchEntry {
    /// Entry id.
    pub entry_id: String,
    /// Album name currently on the entry.
    pub album_name: String,
    /// True when the entry has no file and no source it plays from.
    pub missing: bool,
    /// Track title.
    pub track_name: String,
    /// Artist text, every credit included.
    pub artist_name: String,
    /// The song's ISRC.
    pub isrc: Option<String>,
    /// The source song row's id, when the entry is source-backed.
    pub source_song_id: Option<String>,
    /// The source's album id, when the entry is source-backed.
    pub album_source_id: Option<String>,
    /// The source album's title, when the entry is source-backed.
    pub album_title: Option<String>,
    /// The source album's first artist, when the entry is source-backed.
    pub album_artist: Option<String>,
    /// What the source files the album as.
    pub album_kind: Option<SourceAlbumKind>,
    /// Tracks on the album, as the source counts them.
    pub album_tracks: Option<u32>,
    /// How its album was chosen, when not as the source files it.
    pub album_pick: Option<AlbumPick>,
    /// The request kind the sync filed for this source song, when it did.
    pub filed_kind: Option<FiledKind>,
    /// The request key the sync filed for this source song, when it did.
    pub filed_key: Option<String>,
}

/// How far a manual album match applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchScope {
    /// The whole source album, across the owner's playlists.
    Album,
    /// Only the clicked song.
    Entry,
}

/// The target release group and scope for a manual album match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualAlbumMatch<'a> {
    /// Release-group MBID.
    pub group: &'a str,
    /// Release-group title from MusicBrainz.
    pub album_title: &'a str,
    /// Whether sibling entries on the same source album follow.
    pub scope: MatchScope,
}

/// What a manual album match or clear wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualAlbumWritten {
    /// Entries updated across the playlists.
    pub updated_entries: u32,
    /// Distinct playlists whose entries changed, current playlist first.
    pub updated_playlists: Vec<String>,
    /// Waiting requests no updated source song references any more, by kind
    /// and key.
    pub orphaned_requests: Vec<(FiledKind, String)>,
    /// The clicked entry's source album id, when source-backed.
    pub source_album_id: Option<String>,
    /// What the source files the clicked entry's album as.
    pub album_kind: Option<SourceAlbumKind>,
    /// The source album's first artist.
    pub album_artist: String,
    /// The clicked entry's album name after the write.
    pub album_name: String,
}

/// Outcome of a manual album match or clear write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualAlbumOutcome {
    /// The write happened.
    Done(ManualAlbumWritten),
    /// The playlist is gone, not the owner's, or the entry is gone.
    Missing,
    /// The entry plays now or is on another album, so it stays as it is.
    EntryChanged,
    /// The clicked source-backed entry has no manual album match to clear.
    NotManual,
}

/// One song taken from a playlist's source and the entry it becomes.
#[derive(Debug, Clone)]
pub struct SourceEntry {
    /// The source's id for the song.
    pub song_id: String,
    /// What the source said about its album.
    pub album: SourceAlbum,
    /// The entry.
    pub entry: NewEntry,
    /// How the song's album was chosen, when a person matched it by hand.
    pub album_pick: Option<AlbumPick>,
}

/// One song a playlist took from its source that a sync has not followed
/// up, with its entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSourceSong {
    /// The source's id for the song.
    pub song_id: String,
    /// Its entry.
    pub entry_id: String,
    /// Track title.
    pub track_name: String,
    /// Artist text, every credit included.
    pub artist_name: String,
    /// Album name on the entry.
    pub album_name: String,
    /// The release group the entry was given, when one was.
    pub album_id: Option<String>,
    /// The recording the entry carries, when it carries one.
    pub recording_mbid: Option<String>,
    /// The song's ISRC.
    pub isrc: Option<String>,
    /// Length, milliseconds.
    pub duration_ms: Option<i64>,
    /// The entry plays already: a library file or a source of its own.
    pub playable: bool,
    /// What the source said about its album.
    pub album: SourceAlbum,
    /// How its album was chosen, when not as the source files it.
    pub pick: Option<AlbumPick>,
    /// Looks for an album made so far.
    pub looks: i64,
}

/// A song a sync moved to the artist's own album, as its entry is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedSong {
    /// The source's id for the song.
    pub song_id: String,
    /// What the source said about its album.
    pub album: SourceAlbum,
    /// The artist's own album the entry is on.
    pub own_group: Option<String>,
    /// The recording the entry was given on it.
    pub recording_mbid: Option<String>,
    /// The request the sync filed for the song, by kind and MusicBrainz
    /// id, when it filed one.
    pub filed: Option<(FiledKind, String)>,
    /// That request covers another of the playlist's songs too.
    pub filed_shared: bool,
}

/// Where a sync puts the songs it adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePlace {
    /// After every entry, in the source's order.
    End,
    /// Before every entry, in the source's order: Liked Songs, newest
    /// first.
    Top,
}

/// What one sync write took from the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceTaken {
    /// The new entries, in the order they were given.
    pub added: Vec<String>,
    /// Songs found already on the playlist, from an import made before its
    /// songs were kept.
    pub seeded: usize,
}

/// A song an import kept that still waits for its album: no source, no
/// file and no album, with the names the file gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptEntry {
    /// Entry id.
    pub entry_id: String,
    /// Track title.
    pub title: String,
    /// Artist text, every credit included.
    pub artist: String,
    /// Album name.
    pub album: String,
    /// The ISRC the file gave, uppercased.
    pub isrc: Option<String>,
}

/// Uploaded cover bytes.
#[derive(Debug, Clone)]
pub struct CoverImage {
    /// Mime type.
    pub content_type: String,
    /// Image bytes.
    pub bytes: Vec<u8>,
}

/// A playlist as one write left it, without its entries. Times are epoch
/// seconds.
#[derive(Debug, Clone)]
pub struct SavedPlaylist {
    /// Playlist id.
    pub id: String,
    /// Name as stored.
    pub name: String,
    /// Public flag.
    pub is_public: bool,
    /// When it was made.
    pub created_at: u64,
    /// When it last changed.
    pub updated_at: u64,
}

/// One track a membership check asks about, by exact names.
#[derive(Debug, Clone)]
pub struct EntryNames<'a> {
    /// Track title.
    pub track_name: &'a str,
    /// Artist name.
    pub artist_name: &'a str,
    /// Album name.
    pub album_name: &'a str,
}

/// Outcome of a write that names a playlist or entry by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written<T> {
    /// The write happened.
    Done(T),
    /// The playlist is gone or not the caller's, or the entry is gone.
    Missing,
    /// The caller's library is restricted and a song added to someone
    /// else's playlist is one they may not play ([`refuses_entries`]).
    Refused,
}

/// The playlist store. Every read and write goes through
/// [`Self::owned_by`] or [`Self::visible_to`].
#[derive(Clone, Debug)]
pub struct PlaylistStore {
    pub(super) db: CollectionsDb,
}

/// One user's own playlists.
#[derive(Clone, Copy, Debug)]
pub struct OwnedPlaylists<'a> {
    pub(super) store: &'a PlaylistStore,
    pub(super) user_id: &'a str,
}

/// The playlists one user may change the songs of: their own, and those
/// shared with them to edit. Everything else about a playlist stays its
/// owner's, through [`OwnedPlaylists`].
#[derive(Clone, Copy, Debug)]
pub struct EditablePlaylists<'a> {
    pub(super) store: &'a PlaylistStore,
    pub(super) user_id: &'a str,
    /// Only the owner's own playlists, for work done for the owner with
    /// no request (Weekly Mix, Spotify import): editors never widen it.
    pub(super) owner_only: bool,
}

/// What one user may read: their own playlists, public ones and those
/// shared with them.
#[derive(Clone, Copy, Debug)]
pub struct VisiblePlaylists<'a> {
    pub(super) store: &'a PlaylistStore,
    pub(super) user_id: &'a str,
}

/// Playlists with no owner, as an admin may act on them.
#[derive(Clone, Copy, Debug)]
pub struct StrayPlaylists<'a> {
    pub(super) store: &'a PlaylistStore,
}
