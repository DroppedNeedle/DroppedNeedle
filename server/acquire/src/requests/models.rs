//! Clean-slate wire shapes for request intake.
//!
//! Times are epoch seconds; ids are MusicBrainz ids validated to the UUID
//! shape.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::ledger::RequestStatus;
use droppedneedle_catalog::discover::record::MadeFrom;
use droppedneedle_catalog::local::models::LibraryPlace;

/// What kind of thing a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    /// A whole album by release-group id.
    Album,
    /// One exact recording by recording id.
    Track,
}

droppedneedle_kernel::spelled!(RequestKind {
    Album => "album",
    Track => "track",
});

/// Album intake body. Names may be omitted only when they resolve; intake
/// has no catalog lookup, so blank or literal-"Unknown" names are
/// rejected.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AlbumIntake {
    /// Release-group MBID.
    pub musicbrainz_id: String,
    /// Artist name.
    pub artist: Option<String>,
    /// Album title.
    pub album: Option<String>,
    /// Release year.
    pub year: Option<i32>,
    /// Artist MBID.
    pub artist_mbid: Option<String>,
    /// The edition (release MBID) the page showed. An album the library
    /// holds is always fetched in its chosen edition; this fills in for
    /// one it does not hold.
    #[serde(default)]
    pub release_mbid: Option<String>,
    /// Follow the artist for new releases.
    #[serde(default)]
    pub monitor_artist: bool,
    /// Auto-download the artist's future releases (approval-gated for users).
    #[serde(default)]
    pub auto_download_artist: bool,
    /// Where the request was made, when the caller says. Kept on the
    /// asker's own row; it never changes what the request does.
    #[serde(default)]
    pub made_from: Option<MadeFrom>,
    /// Release date (`YYYY-MM-DD` or `YYYY-MM`) from the catalog page, when known.
    /// A strictly future date holds the request until release day unless
    /// `search_now` is set.
    #[serde(default)]
    pub release_date: Option<String>,
    /// Skip release-day holding and search immediately.
    #[serde(default)]
    pub search_now: bool,
}

/// Who asks for a song. A person's own ask downloads ahead of everything
/// else waiting to start; a synced playlist's asks ride its standing grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackAsk {
    /// A person asking for the song (`POST /api/v3/requests/tracks`).
    Listener,
    /// A playlist's "Request missing".
    Import,
    /// A synced Spotify playlist, under its approved grant.
    GrantedImport,
}

/// Exact-track intake body.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct TrackIntake {
    /// Recording MBID.
    pub recording_mbid: String,
    /// Artist name.
    pub artist_name: String,
    /// Track title.
    pub track_title: String,
    /// Album title, when known.
    pub album_title: Option<String>,
    /// Track length in seconds.
    pub duration_seconds: Option<i64>,
    /// Containing release-group MBID, when known.
    pub release_group_mbid: Option<String>,
    /// Artist MBID.
    pub artist_mbid: Option<String>,
    /// Release MBID.
    pub release_mbid: Option<String>,
}

/// One batch row.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BatchItem {
    /// Release-group MBID.
    pub musicbrainz_id: String,
    /// Artist name.
    pub artist_name: Option<String>,
    /// Album title.
    pub album_title: Option<String>,
    /// Release year.
    pub year: Option<i32>,
    /// Artist MBID.
    pub artist_mbid: Option<String>,
}

/// Batch intake body (at most 500 rows).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BatchIntake {
    /// Rows to request.
    pub items: Vec<BatchItem>,
    /// Follow each artist for new releases.
    #[serde(default)]
    pub monitor_artist: bool,
    /// Auto-download future releases (approval-gated for users).
    #[serde(default)]
    pub auto_download_artist: bool,
}

/// Batch-cancel body. Dedupe is by exact string before lookup.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BatchCancelBody {
    /// MBIDs to cancel.
    pub musicbrainz_ids: Vec<String>,
    /// Request kind; defaults to album.
    #[schema(value_type = Option<RequestKind>)]
    pub kind: Option<String>,
}

/// `kind` query shared by the per-request mutations.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct KindQuery {
    /// `album` (default) or `track`.
    #[param(value_type = Option<RequestKind>)]
    pub kind: Option<String>,
}

/// Active-request list filter query.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ActiveRequestsQuery {
    /// When `true`, return only requests owned or co-requested by the caller,
    /// even if the caller is an admin. Defaults to `false`.
    pub mine_only: Option<bool>,
}

/// The history status filter for failed requests an admin can reimport.
pub const REIMPORTABLE_FILTER: &str = "reimportable";

/// An admin's filter by the primary requester.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRequester {
    Mine,
    Others,
}

pub(crate) enum HistoryScope<'a> {
    All,
    Member(&'a str),
    Owner(&'a str, HistoryRequester),
}

/// History paging and filter query.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    /// 1-based page.
    pub page: Option<u32>,
    /// Rows per page (1..=100).
    pub page_size: Option<u32>,
    /// Status filter: a request status, or `reimportable` (admins only)
    /// for the failed requests whose downloaded files can be imported again.
    pub status: Option<String>,
    /// `newest` (default), `oldest`, or `status`.
    pub sort: Option<String>,
    /// Admin only. Filter by who owns the request. Unset means all requesters.
    #[param(inline)]
    pub requester: Option<HistoryRequester>,
    /// `album` or `track`; unset means both.
    #[param(value_type = Option<RequestKind>)]
    pub kind: Option<String>,
}

/// Intake response. Clients render this decision, never infer from roles.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct IntakeResponse {
    /// Whether the ask was recorded.
    pub success: bool,
    /// Human outcome.
    pub message: String,
    /// Canonical MBID.
    pub musicbrainz_id: String,
    /// Row status after this call: `imported` or `awaiting_approval` when
    /// the server already held the album and it joined the caller's library
    /// instead of downloading.
    pub status: RequestStatus,
    /// Linked download task, when dispatched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Where the album stands in the caller's library when the server
    /// already held it (`yours`, or `waiting` for an admin); absent when
    /// the ask downloads.
    pub place: Option<LibraryPlace>,
    /// Release date (`YYYY-MM-DD`, UTC) when the request is held until release day.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
}

/// Exact-track intake response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TrackIntakeResponse {
    /// `queued` or `awaiting_approval`; `imported` when the server already
    /// held the song and its album joined the caller's library.
    pub status: RequestStatus,
    /// Linked download task, when dispatched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Where the song's album stands in the caller's library when the
    /// server already held the song; absent when the ask downloads.
    pub place: Option<LibraryPlace>,
}

/// Batch intake response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchIntakeResponse {
    /// Whether the batch recorded anything.
    pub success: bool,
    /// Human outcome.
    pub message: String,
    /// Rows recorded (auto roles: rows dispatched).
    pub requested: u32,
    /// Rows skipped (duplicates, in-progress, unresolvable).
    pub skipped: u32,
    /// Albums the server already held: they joined the caller's library
    /// (or wait for an admin) and download nothing.
    pub added: u32,
    /// Rows over the batch cap; always zero (cap rejects the batch instead).
    pub overflow: u32,
    /// Batch decision.
    pub status: BatchIntakeStatus,
}

/// What a batch ask did as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BatchIntakeStatus {
    /// Downloads started.
    Pending,
    /// The rows wait for an admin.
    AwaitingApproval,
    /// Every row was already asked for.
    AlreadyRequested,
    /// The server held every album: they joined the caller's library.
    Added,
    /// Nothing was recorded or started.
    Failed,
}

/// Batch-cancel response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchCancelResponse {
    /// Whether anything was cancelled.
    pub success: bool,
    /// Rows cancelled or detached.
    pub cancelled: u32,
    /// Rows that failed.
    pub failed: u32,
    /// Human outcome.
    pub message: String,
}

/// One request row in list views.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RequestItem {
    /// Album or recording MBID.
    pub musicbrainz_id: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// Artist MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// Custom artwork URL override. None: artwork resolves client-side
    /// from the MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Epoch seconds when asked.
    pub requested_at: u64,
    /// Epoch seconds when terminal, when terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    /// Row status.
    pub status: RequestStatus,
    /// Download progress percent (0-100) from the linked task, when linked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Total transfer bytes from the linked task, once known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// Bytes still to transfer from the linked task, once known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_remaining: Option<f64>,
    /// Why a live request has not started, when it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    /// The linked download's own state while it is in flight or held for
    /// review, whoever started it: a request joined to another person's
    /// download reads it here. None when no download is live.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_state: Option<RequestTaskState>,
    /// Last failure text from the linked task, when failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Picked candidate quality from the linked task, once picked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// Fetch source from the linked task (`soulseek`, `usenet`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Primary owner id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Owner display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_by_name: Option<String>,
    /// Reviewer display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_by_name: Option<String>,
    /// Epoch seconds when reviewed, when reviewed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<u64>,
    /// Whether the album is in the library. None: intake has
    /// no library seam; callers treat unknown as present for imported
    /// rows, which only land after the task completes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_library: Option<bool>,
    /// Linked download task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Whether an admin can reimport the linked task (failed with its
    /// candidate still linked). None when not applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_reimport: Option<bool>,
    /// A failed track request whose download found only the album's
    /// version of the song: it can be taken from the album instead. None
    /// when not applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_version_only: Option<bool>,
    /// Whole album or one track.
    pub request_kind: RequestKind,
    /// What made the request: a person's ask or a followed artist's new
    /// release.
    pub origin: RequestOrigin,
    /// Track title for exact-track rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_title: Option<String>,
    /// Track length for exact-track rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
    /// Containing release group for exact-track rows (album context).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_release_group_mbid: Option<String>,
    /// The edition (release MBID) the request fetches, when one is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    /// Co-requester count beyond the owner.
    pub requester_count: u32,
    /// Release date (`YYYY-MM-DD`, UTC) when held until release day.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
}

/// A live download's state as a request card shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestTaskState {
    /// No search has run for it yet.
    Searching,
    /// A person picks the copy, or decides on held files.
    AwaitingReview,
    /// A copy is picked and waits to start.
    Queued,
    /// The files are transferring.
    Downloading,
    /// The files arrived and are going into the library.
    Importing,
}

impl RequestTaskState {
    /// The state a task's row and held files give, `None` once it has
    /// settled with nothing held.
    pub fn of(task: &crate::dispatch::TaskView) -> Option<Self> {
        use crate::downloads::state::TaskStatus;
        if task.held.is_some() {
            return Some(Self::AwaitingReview);
        }
        match task.status {
            TaskStatus::Queued if task.search_job_id.is_none() => Some(Self::Searching),
            TaskStatus::Queued if task.candidate_index.is_none() => Some(Self::AwaitingReview),
            TaskStatus::Queued => Some(Self::Queued),
            TaskStatus::Downloading => Some(Self::Downloading),
            TaskStatus::Processing => Some(Self::Importing),
            TaskStatus::Completed
            | TaskStatus::Partial
            | TaskStatus::Failed
            | TaskStatus::Cancelled => None,
        }
    }
}

/// Why a live request waits. It starts by itself once the cause clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitingReason {
    /// No download source is set up.
    NoDownloadSource,
    /// Download settings could not be read.
    SettingsUnreadable,
    /// The owner's request count for the window is used up (a followed
    /// artist's new release waits this way).
    RequestQuotaFull,
    /// The owner's storage budget or the library's size cap is reached.
    StorageFull,
    /// Nothing holds it back now: a busy database kept its download from
    /// being queued, and the next pass of waiting requests starts it.
    WaitingToStart,
    /// Held until the album's release date arrives (00:00 UTC).
    ScheduledForRelease,
}

/// What made a request row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestOrigin {
    /// A person's ask.
    User,
    /// A followed artist's new release.
    Follow,
}

impl From<crate::dispatch::DispatchOrigin> for RequestOrigin {
    fn from(origin: crate::dispatch::DispatchOrigin) -> Self {
        use crate::dispatch::DispatchOrigin;
        match origin {
            DispatchOrigin::Follow => Self::Follow,
            DispatchOrigin::User
            | DispatchOrigin::Approval
            | DispatchOrigin::Retry
            | DispatchOrigin::Wanted
            | DispatchOrigin::Upgrade
            | DispatchOrigin::Edition => Self::User,
        }
    }
}

/// Active-requests list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActiveRequestsResponse {
    /// Active rows.
    pub items: Vec<RequestItem>,
    /// Row count.
    pub count: u32,
}

/// Bare count shape for badges.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActiveCountResponse {
    /// Row count.
    pub count: u32,
}

/// Paged history list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HistoryResponse {
    /// Page rows.
    pub items: Vec<RequestItem>,
    /// Total rows.
    pub total: u32,
    /// Current page.
    pub page: u32,
    /// Rows per page.
    pub page_size: u32,
    /// Total pages (at least 1).
    pub total_pages: u32,
}

/// Mutation outcome for approve/reject/cancel/retry/clear.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActionResponse {
    /// Whether the action applied.
    pub success: bool,
    /// Human outcome.
    pub message: String,
}

/// Clear-history outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ClearHistoryResponse {
    /// Whether a row was cleared.
    pub success: bool,
}

/// One wanted watch.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WantedItem {
    /// Release-group MBID.
    pub musicbrainz_id: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// The whole album or the gaps of a short one.
    pub kind: super::ledger::WatchKind,
    /// Watch state.
    pub state: super::ledger::WatchState,
    /// Passed checks so far.
    pub check_count: u32,
    /// Epoch seconds when the next check is due, when scheduled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<u64>,
    /// Unseen candidate count.
    pub new_candidate_count: u32,
    /// What the last check found, once one ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<super::ledger::WatchOutcome>,
    /// Epoch seconds when created.
    pub created_at: u64,
    /// Artist MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// Custom artwork URL override. None: artwork resolves client-side
    /// from the MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Owner id (admins see every row).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Owner display name (admins only; the "watched for" chip).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
}

/// One auto-retry entry behind the wanted view.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WantedRetryingItem {
    /// Release-group MBID.
    pub musicbrainz_id: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_title: String,
    /// Attempts so far.
    pub retry_count: u32,
    /// Attempts allowed.
    pub max_attempts: u32,
    /// Epoch seconds when the next try is due, when scheduled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<u64>,
    /// A held copy of the album waits for a person: no try runs until it
    /// is imported or discarded, so `next_retry_at` is absent.
    pub waiting_on_held: bool,
    /// The open held entry waiting for review, when the viewer may review
    /// it (its owner or an admin). Absent for a co-requester who cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_entry_id: Option<i64>,
    /// Artist MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    /// Custom artwork URL override. None: artwork resolves client-side
    /// from the MBID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Owner id (admins see every row).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// Owner display name (admins only; the "requested by" chip).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
}

/// Wanted list: watches plus the still-retrying set.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WantedResponse {
    /// Watches.
    pub items: Vec<WantedItem>,
    /// Watch count.
    pub count: u32,
    /// Still-scheduled auto-retries.
    pub retrying: Vec<WantedRetryingItem>,
}

/// Wanted mutation outcome.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WantedActionResponse {
    /// Whether the action applied.
    pub success: bool,
    /// Watch state after this call.
    pub state: super::ledger::WatchState,
}

/// How many wanted watches a removal took off the list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WantedRemovalResponse {
    /// Watches removed.
    pub removed: u64,
}

/// One pending personal-mix auto-request approval.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PersonalMixApprovalItem {
    /// Requesting user id.
    pub user_id: String,
    /// Requesting display name.
    pub user_name: String,
    /// Epoch seconds when asked.
    pub requested_at: u64,
}

/// Pending personal-mix approvals.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PersonalMixApprovalsResponse {
    /// Pending rows.
    pub items: Vec<PersonalMixApprovalItem>,
    /// Pending row count.
    pub count: u32,
    /// Approvals already granted, which an admin may revoke.
    pub granted: Vec<PersonalMixApprovalItem>,
}

/// The caller's own ListenBrainz playlists: the ones they made, then the
/// ones they edit.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ListenBrainzPlaylistsResponse {
    pub playlists: Vec<ListenBrainzPlaylist>,
}

/// One ListenBrainz playlist, without its songs.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ListenBrainzPlaylist {
    /// Its ListenBrainz id, an MBID.
    pub id: String,
    /// Its title, empty when it has none.
    pub title: String,
    /// The ListenBrainz user who made it.
    pub creator: String,
    /// The playlist here it was imported to, when it was.
    pub imported_as: Option<String>,
}

/// The playlist a ListenBrainz import created or updated.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ListenBrainzImportResponse {
    pub playlist_id: String,
}

/// Personal-mix refresh outcome. The schema renames to avoid discover's
/// unrelated `RefreshResponse` in the shared document.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[schema(as = RequestsRefreshResponse)]
pub struct RefreshResponse {
    pub status: MixRefreshStatus,
}

/// Whether a personal-mix refresh started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MixRefreshStatus {
    /// A build started.
    Started,
    /// A build for this user is already running.
    AlreadyRunning,
}

/// Edition-acquire outcome.
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct EditionAcquireResponse {
    pub status: EditionAcquireStatus,
    /// Human outcome.
    pub message: String,
    /// Linked download task, when dispatched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The edition fetched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    /// Tracks on the edition (absent when the library's plan could not be
    /// read and the whole album was asked for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tracks: Option<u32>,
    /// Missing tracks asked for: edition tracks no file holds and no file
    /// is another version of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested: Option<u32>,
    /// Owned tracks of the edition below the quality cutoff, asked for in
    /// the same download; each is replaced only by a strictly better file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrades: Option<u32>,
    /// Tracks a file of the copy is another version of, asked for in this
    /// edition's version with `replace_versions`; each replaces that file
    /// when it is as good or better.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<u32>,
}

/// What an edition acquire did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditionAcquireStatus {
    /// A download for the edition's tracks started, or waits for a source.
    #[default]
    Started,
    /// Another download of the album is still working.
    AlreadyInProgress,
    /// The library already holds every track asked for.
    AlreadyComplete,
}

/// Which library copy "get missing tracks" works on.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EditionAcquireQuery {
    /// Local album id of the copy the edition picker planned; the chosen
    /// copy of the release group when absent.
    pub album_id: Option<String>,
    /// Also fetch this edition's version of each track a file of the copy
    /// is another version of, and replace that file with it (the default).
    /// With `false` those files stay and their tracks are not fetched.
    pub replace_versions: Option<bool>,
}

/// The album's current or last edition fetch.
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct EditionFetchResponse {
    /// Absent when the album has no edition fetch on record (none was
    /// started, or its download was cleared from the queue).
    pub latest: Option<EditionFetchView>,
}

/// One edition fetch: the download asking for the edition's tracks.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionFetchView {
    /// The download fetching the tracks: the one started for them, or the
    /// retry the queue started by itself after it.
    pub task_id: String,
    /// The edition fetched.
    pub release_mbid: Option<String>,
    pub state: EditionFetchState,
    /// Each position asked for. Empty when the whole album was asked for
    /// because the edition's plan could not be read.
    pub tracks: Vec<EditionFetchTrack>,
    /// The fetch also replaces tracks the copy holds in another version;
    /// a retry asks the same way.
    pub replace_versions: bool,
    /// A new fetch may be started for what is still missing.
    pub can_retry: bool,
    /// The download can be stopped.
    pub can_stop: bool,
}

/// Where an edition fetch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditionFetchState {
    /// Queued, or waiting for a download source.
    Waiting,
    /// Searching, downloading or landing.
    Fetching,
    /// Finished with every track it asked for.
    Done,
    /// Gave up with tracks still missing.
    Failed,
    /// Stopped by a person.
    Stopped,
}

/// One edition position an edition fetch asked for.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionFetchTrack {
    pub disc: u32,
    pub position: u32,
    pub state: EditionFetchTrackState,
}

/// Where one asked-for track is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditionFetchTrackState {
    /// The download has not started.
    Waiting,
    /// The download is working on it.
    Fetching,
    /// Its file is in the library.
    Landed,
    /// The fetch ended without it.
    Failed,
    /// Its file is held for a person's decision.
    Held,
}
