//! What travels on the live event stream: the event names the web UI
//! listens for and the JSON each one carries. Names and payloads match the
//! v2 stream (`api/v1/routes/events.py` and its publishers), so the web
//! UI's handlers read them unchanged.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::jam::{JamChanged, JamNotice};
use super::sonos::{SonosChanged, SonosEnd};
use crate::layouts::PageKey;
use crate::runtime_config::sections::{CodeCardsPolicy, PersonalizationMode};

/// One live session, already privacy-projected (same JSON as the
/// `discover` now-playing shape, so clients see no difference).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NowPlayingEntry {
    /// Session key (`user_id:device`).
    pub id: String,
    /// Display name of the listener.
    pub user_name: String,
    /// Track title (empty when redacted).
    pub track_name: String,
    /// Artist name (empty when redacted).
    pub artist_name: String,
    /// Album title (none when redacted or unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Cover art address (empty when redacted). Kept only when it is one of
    /// DroppedNeedle's own cover routes or an https image on Spotify,
    /// Deezer, Last.fm, TheAudioDB or YouTube.
    pub cover_url: String,
    /// Device label.
    pub device_name: String,
    /// True when paused.
    pub is_paused: bool,
    /// Playback source.
    pub source: String,
    /// Position in milliseconds when this was sent, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_ms: Option<i64>,
    /// Track length in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// True when the owner hides the track.
    #[serde(default)]
    pub redacted: bool,
}

/// The live presence snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NowPlayingSnapshot {
    /// Projected live sessions.
    pub sessions: Vec<NowPlayingEntry>,
}

/// Event names on the wire.
pub mod names {
    /// Initial handshake carrying this server boot's epoch and current event sequence.
    pub const STREAM_HELLO: &str = "stream.hello";
    /// Library activity revisions moved.
    pub const ACTIVITY_CHANGED: &str = "activity.changed";
    /// Live now-playing sessions, privacy-projected.
    pub const NOW_PLAYING: &str = "snapshot";
    /// The wanted watcher found new candidates (auto-download off).
    pub const WANTED_NEW_CANDIDATES: &str = "wanted_new_candidates";
    /// The wanted watcher started a download.
    pub const WANTED_AUTO_DISPATCHED: &str = "wanted_auto_dispatched";
    /// A wanted album reached the library.
    pub const WANTED_FULFILLED: &str = "wanted_fulfilled";
    /// A followed artist's new release was queued for download.
    pub const AUTO_DOWNLOAD_ENQUEUED: &str = "auto_download_enqueued";
    /// Someone else imported an album this user requested.
    pub const REQUEST_IMPORTED: &str = "request_imported";
    /// A playlist import finished filling its tracks.
    pub const PLAYLIST_IMPORTED: &str = "playlist_imported";
    /// A synced playlist took new songs or requested some.
    pub const PLAYLIST_SYNC_CHANGED: &str = "playlist_sync_changed";
    /// A Spotify saved-albums import finished.
    pub const SAVED_ALBUMS_IMPORTED: &str = "saved_albums_imported";
    /// A Spotify followed-artists import finished.
    pub const FOLLOWED_ARTISTS_IMPORTED: &str = "followed_artists_imported";
    /// The user's drop-import job moved.
    pub const DROP_IMPORT_UPDATED: &str = "drop_import_updated";
    /// The user's weekly mix was rebuilt (or could not be).
    pub const PERSONAL_MIX_REFRESHED: &str = "personal_mix_refreshed";
    /// New concerts were found for an artist the user follows.
    pub const CONCERTS_NEW: &str = "concerts_new";
    /// One of the user's downloads moved bytes or changed source.
    pub const DOWNLOAD_PROGRESS: &str = "download_progress";
    /// One of the user's manual album searches moved.
    pub const SEARCH_JOB_UPDATED: &str = "search_job_updated";
    /// An admin decided the user's approval card.
    pub const REQUESTS_DECIDED: &str = "requests_decided";
    /// The user's library changed by someone else's act.
    pub const LIBRARY_CHANGED: &str = "library_changed";
    /// An app or the web player saved the user's play queue.
    pub const PLAY_QUEUE_CHANGED: &str = "play_queue_changed";
    /// The Jam the user is in changed.
    pub const JAM_CHANGED: &str = "jam_changed";
    /// The user is invited to a Jam, or is no longer in one.
    pub const JAM_NOTICE: &str = "jam_notice";
    /// The download queue changed (a task was added, moved status,
    /// switched source or was removed, or a held file came or went).
    pub const DOWNLOADS_CHANGED: &str = "downloads.changed";
    /// Library image precache progress moved.
    pub const CACHE_SYNC: &str = "cache.sync";
    /// An admin changed the page personalization policy.
    pub const LAYOUT_POLICY_CHANGED: &str = "layout.policy_changed";
    /// An admin changed or reset the shared house layout, or reset users to it.
    pub const LAYOUT_SHARED_CHANGED: &str = "layout.shared_changed";
    /// A user's Discover pool or weekly set finished building.
    pub const DISCOVER_POOL_READY: &str = "discover.pool_ready";
    /// An admin approval queue changed (created, withdrawn, or decided).
    pub const APPROVALS_CHANGED: &str = "approvals.changed";
    /// One of a user's single requests was decided (approved or rejected).
    pub const REQUESTS_CHANGED: &str = "requests.changed";
    /// A user's chosen display name changed.
    pub const PROFILE_DISPLAY_NAME_CHANGED: &str = "profile.display_name_changed";
    /// A user's active Sonos speaker playback state changed.
    pub const SONOS_CHANGED: &str = "sonos_changed";
    /// A user's active Sonos speaker session ended.
    pub const SONOS_END: &str = "sonos_end";

    /// Every event name the stream sends.
    pub const ALL: [&str; 32] = [
        STREAM_HELLO,
        ACTIVITY_CHANGED,
        NOW_PLAYING,
        WANTED_NEW_CANDIDATES,
        WANTED_AUTO_DISPATCHED,
        WANTED_FULFILLED,
        AUTO_DOWNLOAD_ENQUEUED,
        REQUEST_IMPORTED,
        PLAYLIST_IMPORTED,
        PLAYLIST_SYNC_CHANGED,
        SAVED_ALBUMS_IMPORTED,
        FOLLOWED_ARTISTS_IMPORTED,
        DROP_IMPORT_UPDATED,
        PERSONAL_MIX_REFRESHED,
        CONCERTS_NEW,
        DOWNLOAD_PROGRESS,
        SEARCH_JOB_UPDATED,
        REQUESTS_DECIDED,
        LIBRARY_CHANGED,
        PLAY_QUEUE_CHANGED,
        JAM_CHANGED,
        JAM_NOTICE,
        DOWNLOADS_CHANGED,
        CACHE_SYNC,
        LAYOUT_POLICY_CHANGED,
        LAYOUT_SHARED_CHANGED,
        DISCOVER_POOL_READY,
        APPROVALS_CHANGED,
        REQUESTS_CHANGED,
        PROFILE_DISPLAY_NAME_CHANGED,
        SONOS_CHANGED,
        SONOS_END,
    ];
}

/// Where the event stream has got to. Sent as `stream.hello` when a stream
/// opens, so a reconnecting tab can tell whether any events occurred while it
/// was hidden, and as the answer to a now-playing heartbeat, so a tab can
/// tell that its stream has died.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StreamHello {
    /// Random identifier for this server boot (changes on restart).
    pub epoch: String,
    /// Number of the newest event of this boot: of any event in
    /// `stream.hello`, of those meant for the caller in a heartbeat's answer.
    pub seq: u64,
}

/// The events the stream sends, keyed by name, for the API document. On
/// the wire each one is an SSE frame whose `event:` line is `event` here
/// and whose `data:` line is `data` as JSON. The hub encodes frames itself
/// (`Frame::encode`); this type only describes them.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "event", content = "data")]
pub enum StreamEvent {
    /// To the opening stream: server boot epoch and current event sequence.
    #[serde(rename = "stream.hello")]
    StreamHello(StreamHello),
    /// To everyone: library activity revisions moved.
    #[serde(rename = "activity.changed")]
    ActivityChanged(ActivityChanged),
    /// To everyone: live listening sessions.
    #[serde(rename = "snapshot")]
    NowPlaying(NowPlayingSnapshot),
    /// To everyone: the download queue moved.
    #[serde(rename = "downloads.changed")]
    DownloadsChanged(DownloadsChanged),
    /// To everyone: library image precache progress.
    #[serde(rename = "cache.sync")]
    CacheSync(CacheSyncProgress),
    /// To everyone: the page personalization policy changed.
    #[serde(rename = "layout.policy_changed")]
    LayoutPolicyChanged(LayoutPolicyChanged),
    /// To everyone: the shared house layout changed or users were reset to it.
    #[serde(rename = "layout.shared_changed")]
    LayoutSharedChanged(LayoutSharedChanged),
    /// To everyone: a user updated their chosen display name.
    #[serde(rename = "profile.display_name_changed")]
    ProfileDisplayNameChanged(ProfileDisplayNameChanged),
    /// To admins only: an approval queue item was created, withdrawn, or decided.
    #[serde(rename = "approvals.changed")]
    ApprovalsChanged(ApprovalsChanged),
    /// To one user: their Discover pool or weekly set finished building.
    #[serde(rename = "discover.pool_ready")]
    DiscoverPoolReady(DiscoverPoolReady),
    /// To one user: one of their single requests was approved or rejected.
    #[serde(rename = "requests.changed")]
    RequestsChanged(RequestsChanged),
    /// To one user: the wanted watcher found new candidates.
    #[serde(rename = "wanted_new_candidates")]
    WantedNewCandidates(WantedNotice),
    /// To one user: the wanted watcher started a download.
    #[serde(rename = "wanted_auto_dispatched")]
    WantedAutoDispatched(WantedNotice),
    /// To one user: a wanted album reached the library.
    #[serde(rename = "wanted_fulfilled")]
    WantedFulfilled(WantedNotice),
    /// To one user: a followed artist's new release was queued.
    #[serde(rename = "auto_download_enqueued")]
    AutoDownloadEnqueued(AutoDownloadEnqueued),
    /// To one user: someone else imported an album they requested.
    #[serde(rename = "request_imported")]
    RequestImported(RequestImported),
    /// To one user: an imported playlist has its tracks.
    #[serde(rename = "playlist_imported")]
    PlaylistImported(PlaylistImported),
    /// To one user: a synced playlist took new songs or requested some.
    #[serde(rename = "playlist_sync_changed")]
    PlaylistSyncChanged(PlaylistSyncChanged),
    /// To one user: their Spotify saved-albums import finished.
    #[serde(rename = "saved_albums_imported")]
    SavedAlbumsImported(SavedAlbumsImported),
    /// To one user: their Spotify followed-artists import finished.
    #[serde(rename = "followed_artists_imported")]
    FollowedArtistsImported(FollowedArtistsImported),
    /// To one user: their drop-import job moved.
    #[serde(rename = "drop_import_updated")]
    DropImportUpdated(DropImportUpdated),
    /// To one user: their weekly mix was rebuilt, or could not be.
    #[serde(rename = "personal_mix_refreshed")]
    PersonalMixRefreshed(PersonalMixRefreshed),
    /// To one user: new concerts for an artist they follow.
    #[serde(rename = "concerts_new")]
    ConcertsNew(ConcertsNew),
    /// To one user: one of their downloads moved.
    #[serde(rename = "download_progress")]
    DownloadProgress(DownloadProgress),
    /// To one user: one of their manual album searches moved.
    #[serde(rename = "search_job_updated")]
    SearchJobUpdated(SearchJobUpdated),
    /// To one user: an admin decided their approval card.
    #[serde(rename = "requests_decided")]
    RequestsDecided(RequestsDecided),
    /// To one user: an admin decided their asks, added albums to their
    /// library, or changed their library setting.
    #[serde(rename = "library_changed")]
    LibraryChanged(LibraryChanged),
    /// To one user: an app or the web player saved their play queue.
    #[serde(rename = "play_queue_changed")]
    PlayQueueChanged(PlayQueueChanged),
    /// To one user: the Jam they are in changed.
    #[serde(rename = "jam_changed")]
    JamChanged(JamChanged),
    /// To one user: they are invited to a Jam, or no longer in one.
    #[serde(rename = "jam_notice")]
    JamNotice(JamNotice),
    /// To one user: their active Sonos speaker session changed state.
    #[serde(rename = "sonos_changed")]
    SonosChanged(SonosChanged),
    /// To one user: their active Sonos speaker session ended.
    #[serde(rename = "sonos_end")]
    SonosEnd(SonosEnd),
}

/// A fresh id the web UI uses to drop an event it has already shown (a
/// reconnect replays the latest one).
pub fn new_event_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `activity.changed`: the library's activity revisions moved. Sent to
/// everyone; the web UI refetches library activity, or the catalog when
/// `catalog` moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ActivityChanged {
    /// Stable id of this revision set (`activity:` plus 16 hex digits). The
    /// stream also sends it as the SSE `id:` line.
    pub id: String,
    /// Revision per stream: `scan`, `identification`, `operation` and
    /// `catalog`.
    pub revisions: BTreeMap<String, u64>,
}

/// `wanted_new_candidates`, `wanted_auto_dispatched` and `wanted_fulfilled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct WantedNotice {
    /// Id for de-duplication.
    pub event_id: String,
    /// The wanted album's release group.
    pub release_group_mbid: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// New candidates found (`wanted_new_candidates` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_candidates: Option<u32>,
    /// Download task started (`wanted_auto_dispatched` for whole albums).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Tracks started (`wanted_auto_dispatched` for a partial album).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks: Option<u32>,
}

impl WantedNotice {
    /// A notice about one wanted album, with no extras yet.
    pub fn new(release_group_mbid: &str, artist_name: &str, album_title: &str) -> Self {
        Self {
            event_id: new_event_id(),
            release_group_mbid: release_group_mbid.to_owned(),
            artist_name: artist_name.to_owned(),
            album_title: album_title.to_owned(),
            new_candidates: None,
            task_id: None,
            tracks: None,
        }
    }
}

/// `auto_download_enqueued`: a followed artist's new release was queued.
/// The web UI de-duplicates on `task_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AutoDownloadEnqueued {
    /// Followed artist.
    pub artist_mbid: String,
    /// Artist name, empty when the poll did not carry one.
    pub artist_name: String,
    /// The new release group.
    pub release_group_mbid: String,
    /// Release title.
    pub title: String,
    /// Download task started.
    pub task_id: String,
}

/// `request_imported`: another user (a curator) imported an album this
/// user had requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RequestImported {
    /// Id for de-duplication.
    pub event_id: String,
    /// The imported release group.
    pub release_group_mbid: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
}

/// What kind of items a decided approval card held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestBatchKind {
    /// Whole albums.
    Album,
    /// Individual songs.
    Track,
}

/// `requests_decided`: an admin decided one of the user's approval cards,
/// the albums or songs one playlist press asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RequestsDecided {
    /// Id for de-duplication.
    pub event_id: String,
    /// The card's batch.
    pub batch_id: String,
    /// The playlist's name when it was pressed.
    pub name: String,
    /// Whether the card held albums or individual songs.
    pub request_kind: RequestBatchKind,
    /// Items approved.
    pub approved: u32,
    /// Items rejected.
    pub rejected: u32,
}

/// Why a person's library changed by someone else's act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryChangeReason {
    /// An admin approved or declined their asks to add albums.
    AsksDecided,
    /// An admin added albums to their library.
    AdminAdded,
    /// An admin changed which albums their library shows, or whether their
    /// adds wait.
    SettingChanged,
}

/// `library_changed`: someone else changed the user's library. One event
/// per act, never one per album; the web UI refetches the library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryChanged {
    /// Id for de-duplication.
    pub event_id: String,
    /// What happened.
    pub reason: LibraryChangeReason,
    /// Albums now in their library by this act.
    pub added: u32,
    /// Asks an admin declined; those albums are back on the server to ask
    /// for again.
    pub declined: u32,
    /// The album, when the act named exactly one.
    pub album_id: Option<String>,
    /// That album's title.
    pub album_title: Option<String>,
}

/// `play_queue_changed`: an app or the web player saved the user's play
/// queue, the one every player of theirs resumes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlayQueueChanged {
    /// When it was saved, unix milliseconds.
    pub changed_at: i64,
    /// The app that saved it, as it names itself.
    pub changed_by: String,
}

/// `playlist_imported`: an imported playlist has its tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlaylistImported {
    /// The filled playlist.
    pub playlist_id: String,
    /// Id for de-duplication.
    pub event_id: String,
}

/// `saved_albums_imported`: a Spotify saved-albums import finished, with
/// what it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SavedAlbumsImported {
    /// Albums asked for.
    pub requested: u32,
    /// Albums the library has that became favorites now.
    pub favorited: u32,
    /// Albums already in the user's library (or added now).
    pub in_library: u32,
    /// Held albums waiting for an admin to approve adding to a restricted library.
    pub waiting_approval: u32,
    /// Albums already asked for, or rejected before.
    pub skipped: u32,
    /// Albums left un-asked because the user's request quota is full.
    pub over_quota: u32,
    /// Albums left un-asked because storage is full.
    pub storage_full: u32,
    /// Up to three `Artist - Album` names of albums MusicBrainz didn't prove.
    pub not_found: Vec<String>,
    /// Total albums MusicBrainz didn't prove.
    pub not_found_count: u32,
    /// Id for de-duplication.
    pub event_id: String,
}

/// `followed_artists_imported`: a Spotify followed-artists import
/// finished, with what it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FollowedArtistsImported {
    /// Artists followed now.
    pub followed: u32,
    /// Artists followed before.
    pub already_following: u32,
    /// Up to three names of artists MusicBrainz didn't link.
    pub not_found: Vec<String>,
    /// Total artists MusicBrainz didn't link.
    pub not_found_count: u32,
    /// Id for de-duplication.
    pub event_id: String,
}

/// `playlist_sync_changed`: a synced playlist took new songs from its source
/// or requested some.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlaylistSyncChanged {
    /// The synced playlist.
    pub playlist_id: String,
    /// Songs added this pass.
    pub added: u32,
    /// Songs requested this pass, counting each song an album request
    /// carries.
    pub requested: u32,
    /// Id for de-duplication.
    pub event_id: String,
}

/// `drop_import_updated`: one of the user's drop-import jobs moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DropImportUpdated {
    /// Id for de-duplication.
    pub event_id: String,
    /// The job that moved.
    pub job_id: String,
}

/// `personal_mix_refreshed`: the weekly mix build finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PersonalMixRefreshed {
    /// The mix playlist, when one was written.
    pub playlist_id: Option<String>,
    /// Tracks in the mix.
    pub track_count: u32,
    /// Albums requested to fill it.
    pub requested_albums: u32,
    /// True when no mix was built.
    pub skipped: bool,
    /// Why it was skipped (`no_tracks`, ...), empty otherwise.
    pub reason: String,
    /// Id for de-duplication.
    pub event_id: String,
}

/// `concerts_new`: a sweep stored new concerts for a followed artist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ConcertsNew {
    /// Followed artist.
    pub artist_mbid: String,
    /// Artist name.
    pub artist_name: String,
    /// Listings first seen in this sweep.
    pub new_events: usize,
}

/// `download_progress`: the worker polled one of the user's live
/// downloads. Replaces v2's per-task `progress` stream; the web UI routes
/// it to the task's card by `task_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DownloadProgress {
    /// The task that moved.
    pub task_id: String,
    /// Its status now.
    pub status: String,
    /// Bytes downloaded so far.
    pub bytes_downloaded: i64,
    /// Total bytes, 0 when the client does not know yet.
    pub bytes_total: i64,
    /// Files finished.
    pub files_completed: i64,
    /// Files in the transfer.
    pub files_total: i64,
    /// 0 to 100.
    pub progress_percent: i64,
    /// `soulseek`, `usenet` or `plugin:<key>`.
    pub source: String,
    /// Picked candidate position.
    pub candidate_index: Option<i64>,
    /// Picked candidate format.
    pub quality_format: Option<String>,
    /// Rank in the peer's upload queue, when queued.
    pub queue_position_start: Option<i64>,
    /// Newest observed queue rank.
    pub queue_position_end: Option<i64>,
    /// True while the transfer waits in the peer's queue with no bytes.
    pub remote_queued: bool,
    /// Attempts made so far, this one included.
    pub attempt_number: i64,
    /// Attempts the task may make in all.
    pub attempt_total: i64,
    /// Whether another source may still be tried.
    pub has_next_source: bool,
}

/// `search_job_updated`: one of the user's manual album searches started,
/// finished, failed or was picked from. The web UI refetches the job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SearchJobUpdated {
    /// Id for de-duplication.
    pub event_id: String,
    /// The search that moved.
    pub job_id: String,
    /// Its status now: `searching`, `completed`, `failed`, `matched` or
    /// `cancelled`.
    pub status: String,
    /// Candidates found so far.
    pub candidate_count: usize,
}

/// `downloads.changed`: the download queue moved. Sent to everyone with
/// no task details; each tab refetches its own (permission-scoped) queue
/// summary, and the full list when the summary's revision moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DownloadsChanged {
    /// Opaque id of this queue state (`downloads:` plus 16 hex digits).
    /// The stream also sends it as the SSE `id:` line.
    pub id: String,
}

/// `cache.sync`: where the library image precache stands. Sent to
/// everyone and replayed to new tabs, so the progress pill shows the live
/// run (or its last error) without a fetch. The same shape answers
/// `GET /cache/sync/status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, ToSchema)]
pub struct CacheSyncProgress {
    /// Whether a run is going.
    pub is_syncing: bool,
    /// Current phase: `artists`, `discovery`, `albums` or
    /// `audiodb_prewarm`. A phase with zero items was skipped.
    pub phase: Option<String>,
    /// Items in the current phase.
    pub total_items: u64,
    /// Items done in the current phase.
    pub processed_items: u64,
    /// `processed_items` as a whole percentage of `total_items`.
    pub progress_percent: u8,
    /// What the run is working on, in words.
    pub current_item: Option<String>,
    /// When the run started, unix seconds.
    pub started_at: Option<f64>,
    /// Why the last run failed, when it did.
    pub error_message: Option<String>,
    /// Library artists in this run.
    pub total_artists: u64,
    /// Artists done.
    pub processed_artists: u64,
    /// Library albums in this run.
    pub total_albums: u64,
    /// Albums done.
    pub processed_albums: u64,
}

/// `layout.policy_changed`: an admin saved the personalization mode or custom
/// card policy. Sent to everyone so open tabs refresh their effective layout
/// and edit affordances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LayoutPolicyChanged {
    /// The active personalization mode.
    pub mode: PersonalizationMode,
    /// The active code cards policy.
    pub code_cards_policy: CodeCardsPolicy,
}

/// `layout.shared_changed`: an admin saved or reset the shared house layout,
/// or reset everyone to the house layout. Sent to everyone so open tabs
/// refresh their effective layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LayoutSharedChanged {
    /// The page whose shared layout changed.
    pub page: PageKey,
    /// Current revision of the shared layout (`0` after reset to built-in default).
    pub revision: i64,
}

/// `discover.pool_ready`: a user's Discover pool or weekly set finished
/// building. Sent to that user only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscoverPoolReady {
    /// Id for de-duplication.
    pub event_id: String,
}

/// `approvals.changed`: an admin approval queue item was created, withdrawn,
/// or decided. Sent only to admin streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApprovalsChanged {
    /// Id for de-duplication.
    pub event_id: String,
}

/// `requests.changed`: one of a user's single requests was approved or
/// rejected by an admin. Sent to that user only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RequestsChanged {
    /// Id for de-duplication.
    pub event_id: String,
}

/// `profile.display_name_changed`: a user's chosen display name changed.
/// Sent to everyone so open tabs refresh live presence and shared playlist
/// owner labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProfileDisplayNameChanged {
    /// The account whose display name changed.
    pub user_id: String,
    /// The new chosen display name.
    pub display_name: String,
}

/// One event for one user.
#[derive(Debug, Clone, PartialEq)]
pub enum UserNotice {
    /// `wanted_new_candidates`.
    WantedNewCandidates(WantedNotice),
    /// `wanted_auto_dispatched`.
    WantedAutoDispatched(WantedNotice),
    /// `wanted_fulfilled`.
    WantedFulfilled(WantedNotice),
    /// `auto_download_enqueued`.
    AutoDownloadEnqueued(AutoDownloadEnqueued),
    /// `request_imported`.
    RequestImported(RequestImported),
    /// `playlist_imported`.
    PlaylistImported(PlaylistImported),
    /// `playlist_sync_changed`.
    PlaylistSyncChanged(PlaylistSyncChanged),
    /// `saved_albums_imported`.
    SavedAlbumsImported(SavedAlbumsImported),
    /// `followed_artists_imported`.
    FollowedArtistsImported(FollowedArtistsImported),
    /// `drop_import_updated`.
    DropImportUpdated(DropImportUpdated),
    /// `personal_mix_refreshed`.
    PersonalMixRefreshed(PersonalMixRefreshed),
    /// `concerts_new`.
    ConcertsNew(ConcertsNew),
    /// `download_progress`.
    DownloadProgress(DownloadProgress),
    /// `search_job_updated`.
    SearchJobUpdated(SearchJobUpdated),
    /// `requests_decided`.
    RequestsDecided(RequestsDecided),
    /// `library_changed`.
    LibraryChanged(LibraryChanged),
    /// `play_queue_changed`.
    PlayQueueChanged(PlayQueueChanged),
    /// `jam_changed`.
    JamChanged(Box<JamChanged>),
    /// `jam_notice`.
    JamNotice(JamNotice),
    /// `discover.pool_ready`.
    DiscoverPoolReady(DiscoverPoolReady),
    /// `requests.changed`.
    RequestsChanged(RequestsChanged),
    /// `sonos_changed`.
    SonosChanged(SonosChanged),
    /// `sonos_end`.
    SonosEnd(SonosEnd),
}

impl UserNotice {
    /// The event name on the wire.
    pub fn name(&self) -> &'static str {
        match self {
            Self::WantedNewCandidates(_) => names::WANTED_NEW_CANDIDATES,
            Self::WantedAutoDispatched(_) => names::WANTED_AUTO_DISPATCHED,
            Self::WantedFulfilled(_) => names::WANTED_FULFILLED,
            Self::AutoDownloadEnqueued(_) => names::AUTO_DOWNLOAD_ENQUEUED,
            Self::RequestImported(_) => names::REQUEST_IMPORTED,
            Self::PlaylistImported(_) => names::PLAYLIST_IMPORTED,
            Self::PlaylistSyncChanged(_) => names::PLAYLIST_SYNC_CHANGED,
            Self::SavedAlbumsImported(_) => names::SAVED_ALBUMS_IMPORTED,
            Self::FollowedArtistsImported(_) => names::FOLLOWED_ARTISTS_IMPORTED,
            Self::DropImportUpdated(_) => names::DROP_IMPORT_UPDATED,
            Self::PersonalMixRefreshed(_) => names::PERSONAL_MIX_REFRESHED,
            Self::ConcertsNew(_) => names::CONCERTS_NEW,
            Self::DownloadProgress(_) => names::DOWNLOAD_PROGRESS,
            Self::SearchJobUpdated(_) => names::SEARCH_JOB_UPDATED,
            Self::RequestsDecided(_) => names::REQUESTS_DECIDED,
            Self::LibraryChanged(_) => names::LIBRARY_CHANGED,
            Self::PlayQueueChanged(_) => names::PLAY_QUEUE_CHANGED,
            Self::JamChanged(_) => names::JAM_CHANGED,
            Self::JamNotice(_) => names::JAM_NOTICE,
            Self::DiscoverPoolReady(_) => names::DISCOVER_POOL_READY,
            Self::RequestsChanged(_) => names::REQUESTS_CHANGED,
            Self::SonosChanged(_) => names::SONOS_CHANGED,
            Self::SonosEnd(_) => names::SONOS_END,
        }
    }

    fn to_json(&self) -> serde_json::Result<String> {
        match self {
            Self::WantedNewCandidates(payload)
            | Self::WantedAutoDispatched(payload)
            | Self::WantedFulfilled(payload) => serde_json::to_string(payload),
            Self::AutoDownloadEnqueued(payload) => serde_json::to_string(payload),
            Self::RequestImported(payload) => serde_json::to_string(payload),
            Self::PlaylistImported(payload) => serde_json::to_string(payload),
            Self::PlaylistSyncChanged(payload) => serde_json::to_string(payload),
            Self::SavedAlbumsImported(payload) => serde_json::to_string(payload),
            Self::FollowedArtistsImported(payload) => serde_json::to_string(payload),
            Self::DropImportUpdated(payload) => serde_json::to_string(payload),
            Self::PersonalMixRefreshed(payload) => serde_json::to_string(payload),
            Self::ConcertsNew(payload) => serde_json::to_string(payload),
            Self::DownloadProgress(payload) => serde_json::to_string(payload),
            Self::SearchJobUpdated(payload) => serde_json::to_string(payload),
            Self::RequestsDecided(payload) => serde_json::to_string(payload),
            Self::LibraryChanged(payload) => serde_json::to_string(payload),
            Self::PlayQueueChanged(payload) => serde_json::to_string(payload),
            Self::JamChanged(payload) => serde_json::to_string(payload),
            Self::JamNotice(payload) => serde_json::to_string(payload),
            Self::DiscoverPoolReady(payload) => serde_json::to_string(payload),
            Self::RequestsChanged(payload) => serde_json::to_string(payload),
            Self::SonosChanged(payload) => serde_json::to_string(payload),
            Self::SonosEnd(payload) => serde_json::to_string(payload),
        }
    }
}

/// Everything the hub carries.
#[derive(Debug, Clone)]
pub enum Event {
    /// `activity.changed`, for everyone.
    ActivityChanged(ActivityChanged),
    /// `snapshot` of live listening sessions, for everyone. Sessions are
    /// already projected through each owner's privacy setting.
    NowPlaying(NowPlayingSnapshot),
    /// `downloads.changed`, for everyone.
    DownloadsChanged(DownloadsChanged),
    /// `cache.sync`, for everyone.
    CacheSync(CacheSyncProgress),
    /// `layout.policy_changed`, for everyone.
    LayoutPolicyChanged(LayoutPolicyChanged),
    /// `layout.shared_changed`, for everyone.
    LayoutSharedChanged(LayoutSharedChanged),
    /// `profile.display_name_changed`, for everyone.
    ProfileDisplayNameChanged(ProfileDisplayNameChanged),
    /// `approvals.changed`, for admin streams only.
    ApprovalsChanged(ApprovalsChanged),
    /// A notice for one user only.
    User {
        /// Who receives it.
        user_id: String,
        /// What happened.
        notice: UserNotice,
    },
}

/// Who receives an event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Audience {
    /// Every signed-in stream.
    Everyone,
    /// Admin streams only.
    Admins,
    /// Streams of this user only.
    User(String),
}

/// How long a retained event replays to new streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Replay {
    /// Current state: always replays, so a fresh tab starts from it.
    State,
    /// A one-off notice: replays only for a short while, so a tab that
    /// was hidden when it happened still hears about it.
    Notice,
}

/// One event, encoded once for every stream that receives it.
#[derive(Debug)]
pub struct Frame {
    pub(super) audience: Audience,
    pub(super) replay: Replay,
    pub(super) name: &'static str,
    pub(super) seq: u64,
    pub(super) data: String,
    pub(super) at: std::time::Instant,
}

impl Frame {
    /// Encode one event.
    pub(super) fn encode(event: Event) -> serde_json::Result<Self> {
        let (audience, replay, name, data) = match event {
            Event::ActivityChanged(payload) => (
                Audience::Everyone,
                Replay::State,
                names::ACTIVITY_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::NowPlaying(payload) => (
                Audience::Everyone,
                Replay::State,
                names::NOW_PLAYING,
                serde_json::to_string(&payload)?,
            ),
            Event::DownloadsChanged(payload) => (
                Audience::Everyone,
                Replay::State,
                names::DOWNLOADS_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::CacheSync(payload) => (
                Audience::Everyone,
                Replay::State,
                names::CACHE_SYNC,
                serde_json::to_string(&payload)?,
            ),
            Event::LayoutPolicyChanged(payload) => (
                Audience::Everyone,
                Replay::Notice,
                names::LAYOUT_POLICY_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::LayoutSharedChanged(payload) => (
                Audience::Everyone,
                Replay::Notice,
                names::LAYOUT_SHARED_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::ProfileDisplayNameChanged(payload) => (
                Audience::Everyone,
                Replay::Notice,
                names::PROFILE_DISPLAY_NAME_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::ApprovalsChanged(payload) => (
                Audience::Admins,
                Replay::Notice,
                names::APPROVALS_CHANGED,
                serde_json::to_string(&payload)?,
            ),
            Event::User { user_id, notice } => (
                Audience::User(user_id),
                Replay::Notice,
                notice.name(),
                notice.to_json()?,
            ),
        };
        Ok(Self {
            audience,
            replay,
            name,
            seq: 0,
            data,
            at: std::time::Instant::now(),
        })
    }

    /// The SSE event name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Monotonic sequence assigned when this frame was published.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The JSON payload.
    pub fn data(&self) -> &str {
        &self.data
    }

    /// True when `user_id`'s streams (with admin status `is_admin`) receive this frame.
    pub(super) fn visible_to(&self, user_id: &str, is_admin: bool) -> bool {
        match &self.audience {
            Audience::Everyone => true,
            Audience::Admins => is_admin,
            Audience::User(owner) => owner == user_id,
        }
    }
}
