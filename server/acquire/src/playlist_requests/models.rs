//! The playlist request routes' bodies and replies.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::imports::jobs::ImportFailureReason;

/// Body asking for a playlist's missing albums.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PlaylistRequestBody {
    /// A UUID naming this press. Sending the same key again answers what
    /// the first press filed instead of filing again.
    pub idempotency_key: String,
    /// Ask only for this entry's album, from the entry's row.
    #[serde(default)]
    pub entry_id: Option<String>,
}

/// Body asking for a playlist's missing songs individually.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PlaylistTrackRequestBody {
    /// A UUID naming this press. Sending the same key again answers what
    /// the first press filed (or queued) instead of filing again.
    pub idempotency_key: String,
    /// Ask only for these playlist entries (1..=300); omitted asks for all
    /// eligible missing songs on the playlist.
    #[serde(default)]
    pub entry_ids: Option<Vec<String>>,
}

/// What a bulk song press did: filed inline when every eligible song already
/// knew its recording, or queued a background lookup job when recordings still
/// need to be resolved on MusicBrainz.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlaylistTrackRequestResult {
    /// All eligible songs were already resolved and filed inline.
    Completed {
        /// The batch the press filed.
        batch_id: Option<String>,
        /// Songs asked for.
        requested: u32,
        /// Songs the server already holds (joined the caller's library).
        in_library: u32,
        /// Songs someone has already asked for.
        already_requested: u32,
        /// Songs whose last request was rejected; not asked for again.
        rejected_before: u32,
        /// Songs past the per-press cap; pressing again asks for them.
        over_cap: u32,
        /// Songs left out because the caller's request quota is spent.
        over_quota: u32,
        /// Songs that could not be matched to a recording on their album.
        unresolved: u32,
        /// True when the asks wait for an admin's approval.
        needs_approval: bool,
    },
    /// Unresolved songs need MusicBrainz lookups; a background job is running.
    Queued {
        /// Total eligible songs the job will check.
        total: u32,
    },
}

/// Why a background playlist song-request job failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackRequestFailureReason {
    /// MusicBrainz could not be reached.
    Unavailable,
    /// Storage quota or disk budget refused the asks.
    StorageFull,
    /// Request quota is spent.
    QuotaExceeded,
    /// Any other failure.
    Other,
}

/// Where a playlist's background song-request job stands, while running or
/// after it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlaylistTrackJobState {
    /// Queued or running.
    Running {
        /// Songs checked so far.
        resolved: u32,
        /// Total eligible songs to check.
        total: u32,
    },
    /// The last background song-request job failed.
    Failed {
        /// Why.
        reason: TrackRequestFailureReason,
    },
}

/// What a press filed and why the rest were left out. Counts are albums.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlaylistRequestResult {
    /// The batch the press filed, when it filed any album.
    pub batch_id: Option<String>,
    /// Albums asked for.
    pub requested: u32,
    /// Albums the server holds whole: they joined the presser's library
    /// (or wait for approval) and download nothing.
    pub in_library: u32,
    /// Albums someone has already asked for.
    pub already_requested: u32,
    /// Albums whose last request was rejected; they are not asked for
    /// again by a press.
    pub rejected_before: u32,
    /// Albums past the most one press files; pressing again asks for them.
    pub over_cap: u32,
    /// Albums left out because the caller's request quota is spent;
    /// pressing again once it has room asks for them.
    pub over_quota: u32,
    /// True when the asks wait for an admin's approval.
    pub needs_approval: bool,
}

/// Where the Spotify import of a playlist stands, while it is not done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlaylistImportState {
    /// Queued or running.
    Running,
    /// The last import failed.
    Failed {
        /// Why.
        reason: ImportFailureReason,
    },
}

/// What a song the library lacks waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistEntryState {
    /// Its album can be asked for.
    Requestable,
    /// No album was found for it; it cannot be asked for.
    NoAlbumYet,
    /// Its album is still being looked up.
    FindingAlbum,
    /// Its request waits for an admin.
    AwaitingApproval,
    /// Its album or the song itself is being fetched.
    Downloading,
    /// A person picks the copy, or decides on held files.
    AwaitingReview,
    /// Its album is in the library but this song is not; only the song can
    /// be asked for.
    AlbumInLibrary,
    /// Its album's last request was rejected.
    Rejected,
    /// The playlist's Spotify sync asks for it by itself, a few songs a
    /// pass, and has not reached it yet.
    Queued,
}

/// One song's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct EntryRequestState {
    /// The playlist entry.
    pub entry_id: String,
    /// What it waits for.
    pub state: PlaylistEntryState,
    /// The album Spotify lists the song on, when a sync asks for it on the
    /// artist's own album instead.
    pub listed_on: Option<String>,
    /// The Spotify album id of a missing Spotify-sourced song.
    pub spotify_album_id: Option<String>,
    /// How many songs of this playlist are on that Spotify album.
    pub spotify_album_songs: u32,
    /// True when Spotify files that album as a compilation.
    pub spotify_album_compilation: bool,
    /// True when the playlist owner has a saved account override for that
    /// Spotify album.
    pub spotify_album_override: bool,
    /// True when a person matched the song's album by hand.
    pub manual_match: bool,
}

/// What a playlist's missing songs wait for. Songs with a file or a
/// source of their own are not listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlaylistRequestState {
    /// The playlist's Spotify import, while it runs or after it failed.
    pub import: Option<PlaylistImportState>,
    /// True while the albums of kept songs are being looked up.
    pub finding_albums: bool,
    /// Albums a press would ask for.
    pub requestable_albums: u32,
    /// Missing songs (including songs on partially owned albums) that a
    /// bulk song press would consider.
    pub requestable_songs: u32,
    /// Songs with no album found.
    pub no_album_songs: u32,
    /// The playlist's bulk song-request job, while running or after it failed.
    pub track_request_job: Option<PlaylistTrackJobState>,
    /// Each missing song, in playlist order.
    pub entries: Vec<EntryRequestState>,
}
