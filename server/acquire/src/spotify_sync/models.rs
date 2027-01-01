//! The sync's stored states and its wire shapes.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::requests::mix::import::SOURCE_REF_PREFIX;

/// Where a synced playlist gets its songs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncSource {
    /// A Spotify playlist, or Liked Songs.
    Spotify,
    /// A ListenBrainz playlist.
    Listenbrainz,
}

impl SyncSource {
    /// Exclusive-end binary prefix range `[lo, hi)` for `catalog_playlists.source_ref`.
    pub(super) const fn ref_range(self) -> (&'static str, &'static str) {
        match self {
            Self::Spotify => ("spotify:", "spotify;"),
            Self::Listenbrainz => ("listenbrainz:", "listenbrainz;"),
        }
    }
}

/// The source and id a playlist's `source_ref` names, when sync can keep it.
pub(super) fn sync_source(source_ref: Option<&str>) -> Option<(SyncSource, &str)> {
    let source_ref = source_ref?;
    [
        (SyncSource::Spotify, "spotify:"),
        (SyncSource::Listenbrainz, SOURCE_REF_PREFIX),
    ]
    .into_iter()
    .find_map(|(source, prefix)| Some((source, source_ref.strip_prefix(prefix)?)))
    .filter(|(_, id)| !id.is_empty())
}

/// Why the last pass did not reach the source or could not save: the values
/// of `acquire_playlist_syncs.failure`. The web UI words each one; the
/// cause goes to the log only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncFailure {
    /// No link, a link that no longer opens, or a credential the source refused.
    NotLinked,
    /// Liked Songs without the permission to read them.
    NeedsReconnect,
    /// The source no longer has the playlist, or no longer gives its songs.
    PlaylistGone,
    /// The source could not be reached, failed, or answered something
    /// unreadable.
    Unavailable,
    /// The source asked to slow down.
    RateLimited,
    /// New songs could not be saved.
    SaveFailed,
}

droppedneedle_kernel::spelled!(SyncFailure {
    NotLinked => "not_linked",
    NeedsReconnect => "needs_reconnect",
    PlaylistGone => "playlist_gone",
    Unavailable => "unavailable",
    RateLimited => "rate_limited",
    SaveFailed => "save_failed",
});

/// Why a sync's requests wait: the values of `acquire_playlist_syncs.hold`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncHold {
    /// The owner's request limit is full.
    Quota,
    /// The owner's storage budget, or the library's, is full.
    Storage,
}

droppedneedle_kernel::spelled!(SyncHold {
    Quota => "quota",
    Storage => "storage",
});

/// Whether a synced playlist's songs are requested by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncGrant {
    /// The owner is an admin or trusted, so no approval is needed.
    NotNeeded,
    /// Waiting for an admin.
    Waiting,
    /// An admin approved it.
    Approved,
    /// An admin turned it down.
    Rejected,
    /// An admin took an approval back.
    Revoked,
}

/// How far a sync has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncProgress {
    /// Sync is off.
    Off,
    /// On, and the first pass has not finished.
    Starting,
    /// On, with songs still to request.
    CatchingUp,
    /// On, with nothing left to request.
    CaughtUp,
}

/// A playlist's sync, as its owner or an editor sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSync {
    /// Where the playlist came from; `None` when it cannot be synced.
    pub source: Option<SyncSource>,
    /// Sync is on.
    pub enabled: bool,
    /// New songs are asked for as whole albums.
    pub whole_albums: bool,
    /// Whether the songs are requested by themselves.
    pub grant: SyncGrant,
    /// How far the sync has got.
    pub progress: SyncProgress,
    /// Songs the sync still has to request or look an album up for.
    pub songs_left: u32,
    /// Why requests wait, when they do.
    pub hold: Option<SyncHold>,
    /// Why the last pass failed, when it did.
    pub failure: Option<SyncFailure>,
    /// The source is turned off on this server.
    pub source_off: bool,
    /// When the last pass finished, epoch seconds.
    pub checked_at: Option<i64>,
}

/// Turn a playlist's sync on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistSyncBody {
    /// Sync on.
    pub enabled: bool,
    /// Ask for new songs' whole albums.
    #[serde(default)]
    pub whole_albums: bool,
}

/// How far a manual album match applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumMatchScope {
    /// The whole Spotify album, across the owner's playlists.
    Album,
    /// Only the clicked song.
    Entry,
}

/// Body for matching a playlist song to a MusicBrainz release group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumMatchBody {
    /// Release-group MBID.
    pub release_group_mbid: String,
    /// How far the match applies.
    pub scope: AlbumMatchScope,
}

/// What a manual album match or clear did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumMatchResult {
    /// The release group now on the entry, when one is.
    pub album_id: Option<String>,
    /// The album title now on the entry, when known.
    pub album_name: Option<String>,
    /// Entries updated across the owner's playlists.
    pub updated_entries: u32,
    /// Distinct playlists updated.
    pub updated_playlists: u32,
    /// Entries linked to library copies right after the write.
    pub linked: u32,
    /// An orphaned waiting request was withdrawn.
    pub cancelled: bool,
    /// The match was saved for the owner's Spotify album across playlists,
    /// imports and sync passes.
    pub scope_saved: bool,
}
