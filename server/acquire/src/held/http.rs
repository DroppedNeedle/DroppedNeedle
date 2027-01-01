//! Held-list HTTP: the entries and their files, and the actions on them.
//!
//! Every route sits inside the session gate. An entry belongs to the user
//! its download or upload was for: they and admins act on it, and someone
//! else's answers 404. Matching an entry to an album is for curators
//! (admins and trusted users), as importing an upload is.

use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::bulk_job::{BulkEntryResult, BulkJobState, BulkJobStatus};
use super::service::{
    Acted, BULK_ACTION_LIMIT, BULK_SYNC_IMPORT_LIMIT, BulkAction, HeldError, HeldService,
    ResolvedMatchTarget, imports_in_bulk, is_retry, rechecks, retries_by_itself,
};
use super::store::{Entry, EntryOrigin, EntryState, HeldFile, HeldRoot, ListPageQuery};
use super::types::HeldForensicSummary;
use crate::downloads::queue_rows::Viewer;
use crate::reason::{Reason, ReasonKind};
use crate::requests::error::RequestsError;
use droppedneedle_auth::{Curator, Principal, User};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_kernel::beneath::RootLinks;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use droppedneedle_library::http::loudness::SpectrogramQuery;
use droppedneedle_library::tags::forensics::spectrogram::{
    DEFAULT_SPECTROGRAM_HEIGHT, DEFAULT_SPECTROGRAM_WIDTH, SpectrogramView,
};
use droppedneedle_media::stream::engine::content_type_for_extension;
use droppedneedle_media::stream::framing::{DirectSpan, open_file_range, range_header};
use droppedneedle_media::stream::local_files::LocatedFile;

/// What a person can do with one held file, besides listening and
/// discarding, which every file offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldFileAction {
    /// Import it, skipping the check that held it.
    Import,
    /// Our side could not take it: try again as it is. The app also tries
    /// again by itself.
    Retry,
    /// Make this lower-quality version your copy; yours goes to the
    /// recycle bin.
    UseThisVersion,
    /// Replace your copy, which is as good or better or which AcoustID
    /// could not confirm is this song, with this file; yours goes to the
    /// recycle bin.
    UseThisFile,
    /// Ask AcoustID again.
    Recheck,
    /// Take the album's track as this song (a track request).
    GetFromAlbum,
}

/// The actions one held file offers. A file paired with no track offers
/// no import unless its entry retries as a local-only album: picking the
/// album (Match) is the way forward. Bulk Import takes the files offering
/// Import or Retry, and those no better than yours; a paired file AcoustID
/// could not confirm offers "Use this file" for its own press instead.
fn actions_for(entry: &Entry, file: &HeldFile) -> Vec<HeldFileAction> {
    let mut actions = Vec::new();
    match file.reason {
        Reason::AlbumVersionOnly => actions.push(HeldFileAction::GetFromAlbum),
        Reason::VersionLowerQuality => actions.push(HeldFileAction::UseThisVersion),
        // Forensic and DR holds are excluded from bulk Import, while paired
        // files still offer explicit per-file override buttons.
        Reason::LowerDynamicRange if file.is_paired() => {
            actions.push(HeldFileAction::UseThisFile);
        }
        Reason::SuspectTranscode | Reason::Corrupt if file.is_paired() => {
            actions.push(HeldFileAction::Import);
        }
        Reason::FingerprintUnconfirmed if file.is_paired() => {
            actions.push(HeldFileAction::UseThisFile);
        }
        _ if !imports_in_bulk(entry, file) => {}
        Reason::NoBetterThanYours => actions.push(HeldFileAction::UseThisFile),
        reason if is_retry(reason) => actions.push(HeldFileAction::Retry),
        _ => actions.push(HeldFileAction::Import),
    }
    if rechecks(file) {
        actions.push(HeldFileAction::Recheck);
    }
    actions
}

/// The reason a file is held, as one sentence. A file left in the import
/// folder was never copied anywhere: it is still in the import folder.
fn reason_text(file: &HeldFile) -> String {
    let text = file.reason.message();
    match file.root {
        HeldRoot::Import => text.replace(
            "The held file is still here.",
            "The file is still in the import folder.",
        ),
        HeldRoot::Held | HeldRoot::Drop => text.to_owned(),
    }
}

/// One held file.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldFileResponse {
    pub id: i64,
    /// Its name (and folder) as it came.
    pub original_name: String,
    /// Clean name for display (strips top-level upload staging prefixes only).
    pub display_name: String,
    pub release_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub disc_number: Option<i64>,
    pub track_number: Option<i64>,
    pub track_title: Option<String>,
    pub file_format: Option<String>,
    pub duration_seconds: Option<f64>,
    /// Sample rate in Hz, when read from the file's header.
    pub sample_rate: Option<i64>,
    /// Bit depth for lossless containers, when read from the file's header.
    pub bit_depth: Option<i64>,
    /// Audio bitrate in kbps, when read from the file's header.
    pub bit_rate: Option<i64>,
    pub expected_duration_seconds: Option<f64>,
    /// What the check that held it saw: the title and artist AcoustID heard
    /// or the file's tags name, and AcoustID's score.
    pub evidence_title: Option<String>,
    pub evidence_artist: Option<String>,
    pub evidence_score: Option<f64>,
    /// Incoming file dynamic range score (DR14), when captured by the landing guard.
    pub forensic_dr_score: Option<f64>,
    /// Existing library copy dynamic range score (DR14), when captured by the landing guard.
    pub forensic_existing_dr_score: Option<f64>,
    /// Detected spectral cutoff frequency in Hz, when flagged as a suspect transcode.
    pub forensic_cutoff_hz: Option<i64>,
    /// Spectral transcode detector confidence in `[0.0, 1.0]`.
    pub forensic_confidence: Option<f64>,
    /// True when FLAC STREAMINFO MD5 verification failed on this file.
    pub forensic_md5_mismatch: Option<bool>,
    /// Quantized 68-band 85th-percentile measured frequency profile (`-120..=0 dBFS` -> `0..=255`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forensic_spectral_profile: Option<Vec<u8>>,
    /// `soulseek`, `usenet`, `plugin:<key>`, `upload` or `import_folder`.
    pub source: String,
    pub source_task_id: Option<String>,
    pub reason: Reason,
    /// The reason as one plain sentence.
    pub reason_text: String,
    /// What the person can do about it.
    pub reason_action: String,
    /// `library` when our side held it and it is retried as it is; `hold`
    /// when a person decides.
    pub reason_kind: ReasonKind,
    /// Specifics: which file, which marker.
    pub reason_detail: Option<String>,
    pub actions: Vec<HeldFileAction>,
    /// When it was held, in milliseconds.
    pub created_at: i64,
}

impl HeldFileResponse {
    fn from_file(file: HeldFile, actions: Vec<HeldFileAction>) -> Self {
        let reason_text = reason_text(&file);
        let display_name = file.display_name();
        let reason_detail = if file.reason.kind() == ReasonKind::Library
            && !matches!(
                file.reason,
                Reason::TargetOccupied | Reason::TagsUnsupported
            ) {
            None
        } else {
            file.reason_detail
        };
        Self {
            actions,
            id: file.id,
            original_name: file.original_name,
            display_name,
            release_mbid: file.pairing.release_mbid,
            release_track_mbid: file.pairing.release_track_mbid,
            recording_mbid: file.pairing.recording_mbid,
            disc_number: file.pairing.disc_number,
            track_number: file.pairing.track_number,
            track_title: file.pairing.track_title,
            file_format: file.file_format,
            duration_seconds: file.duration_seconds,
            sample_rate: file.sample_rate,
            bit_depth: file.bit_depth,
            bit_rate: file.bit_rate,
            expected_duration_seconds: file.pairing.expected_duration_seconds,
            evidence_title: file.evidence_title,
            evidence_artist: file.evidence_artist,
            evidence_score: file.evidence_score,
            forensic_dr_score: file.forensics.dr_score,
            forensic_existing_dr_score: file.forensics.existing_dr_score,
            forensic_cutoff_hz: file.forensics.cutoff_hz,
            forensic_confidence: file.forensics.confidence,
            forensic_md5_mismatch: file.forensics.md5_mismatch,
            forensic_spectral_profile: file.forensics.spectral_profile,
            source: file.source,
            source_task_id: file.source_task_id,
            reason: file.reason,
            reason_text,
            reason_action: file.reason.action().to_owned(),
            reason_kind: file.reason.kind(),
            reason_detail,
            created_at: file.created_at,
        }
    }
}

/// One entry of the held list: one download or upload, with its files.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldEntryResponse {
    pub id: i64,
    /// The account that owns the held files; `None` for import-folder work.
    pub user_id: Option<String>,
    /// The owner's display name as other users see it; `None` for
    /// import-folder work.
    pub user_name: Option<String>,
    pub origin: EntryOrigin,
    /// `held` while it waits, `placing` while an action runs on it.
    pub state: EntryState,
    pub release_group_mbid: Option<String>,
    /// The song, for a track download.
    pub recording_mbid: Option<String>,
    /// The upload's drop import item.
    pub drop_item_id: Option<i64>,
    pub artist_name: Option<String>,
    pub album_title: Option<String>,
    /// When it was made, in milliseconds.
    pub created_at: i64,
    /// When its held files are removed, in milliseconds. `None` for files
    /// left in the import folder, which stay until a person decides.
    pub expires_at: Option<i64>,
    /// When DroppedNeedle next retries the files offering Retry by itself,
    /// in milliseconds. `None` when no file offers Retry, or when the next
    /// try is at the held loop's next pass (within five minutes).
    pub next_retry_at: Option<i64>,
    /// The library album whose match a person should check before the
    /// better copy held here can go in: its "Check this album" target.
    pub check_album_id: Option<String>,
    /// True when this entry came from a drop upload's loose-tracks unit.
    pub is_loose_unit: bool,
    /// True when at least one file in this entry is eligible for bulk Import
    /// (matches `imports_in_bulk`; forensic/DR holds and files AcoustID could
    /// not confirm require explicit review).
    pub bulk_importable: bool,
    /// Album-level forensic rollup across the entry's files, when any file
    /// carries forensic/DR holds or evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forensic_summary: Option<HeldForensicSummary>,
    pub files: Vec<HeldFileResponse>,
}

impl From<Entry> for HeldEntryResponse {
    fn from(entry: Entry) -> Self {
        let retries = entry
            .files
            .iter()
            .any(|file| retries_by_itself(&entry, file));
        let bulk_importable = entry.files.iter().any(|file| imports_in_bulk(&entry, file));
        let forensic_summary = HeldForensicSummary::from_files(&entry.files);
        let actions: Vec<Vec<HeldFileAction>> = entry
            .files
            .iter()
            .map(|file| actions_for(&entry, file))
            .collect();
        let files = entry
            .files
            .into_iter()
            .zip(actions)
            .map(|(file, actions)| HeldFileResponse::from_file(file, actions))
            .collect();
        Self {
            next_retry_at: entry.retry_at.filter(|_| retries),
            check_album_id: None,
            is_loose_unit: entry.is_loose_unit,
            bulk_importable,
            forensic_summary,
            id: entry.id,
            user_id: entry.user_id,
            user_name: entry.user_name,
            origin: entry.origin,
            state: entry.state,
            release_group_mbid: entry.release_group_mbid,
            recording_mbid: entry.recording_mbid,
            drop_item_id: entry.drop_item_id,
            artist_name: entry.artist_name,
            album_title: entry.album_title,
            created_at: entry.created_at,
            expires_at: entry.expires_at,
            files,
        }
    }
}

/// Held list filter and cursor paging.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HeldListQuery {
    /// Only this album's entries.
    pub release_group_mbid: Option<String>,
    /// Only entries holding files of this download.
    pub task_id: Option<String>,
    /// Only this held entry, when the viewer may see it.
    pub entry_id: Option<i64>,
    /// Admins: every user's entries.
    #[serde(default)]
    pub all: bool,
    /// The previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// Entries per page, 1 to 200 (default 50); more is read as 200.
    pub limit: Option<u32>,
}

const HELD_PAGE_DEFAULT: usize = 50;
const HELD_PAGE_MAX: usize = 200;

/// The files an action takes; every held file of the entry when left out.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct HeldFilesRequest {
    #[serde(default)]
    pub file_ids: Option<Vec<i64>>,
}

/// The album a curator picked, and the files it takes (all when left out).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct HeldMatchRequest {
    pub release_group_mbid: String,
    #[serde(default)]
    pub file_ids: Option<Vec<i64>>,
}

/// Bulk re-check: these entries, in order, or every entry.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct HeldRecheckAllRequest {
    #[serde(default)]
    pub entry_ids: Option<Vec<i64>>,
}

/// What a bulk action does to each entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldBulkAction {
    /// Import the files offering Import or Retry, and those no better than
    /// yours; the rest stay held.
    Import,
    /// Delete every held file.
    Discard,
}

impl From<BulkAction> for HeldBulkAction {
    fn from(action: BulkAction) -> Self {
        match action {
            BulkAction::Import => Self::Import,
            BulkAction::Discard => Self::Discard,
        }
    }
}

/// Bulk import or discard: these entries, at most 25.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct HeldBulkRequest {
    pub entry_ids: Vec<i64>,
    pub action: HeldBulkAction,
}

/// How one entry of a bulk action went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldBulkStatus {
    /// The action ran; `done` says what it did.
    Done,
    /// Nothing was done; `message` says why.
    Failed,
}

/// One entry of a bulk action: what it did, or why it did nothing.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldBulkItem {
    pub entry_id: i64,
    pub status: HeldBulkStatus,
    /// What the action did, when it ran.
    pub done: Option<HeldActionResponse>,
    /// Why it failed.
    pub message: Option<String>,
}

impl HeldBulkItem {
    fn from_outcome(entry_id: i64, outcome: Result<Acted, String>) -> Self {
        match outcome {
            Ok(acted) => Self {
                entry_id,
                status: HeldBulkStatus::Done,
                done: Some(acted.into()),
                message: None,
            },
            Err(message) => Self {
                entry_id,
                status: HeldBulkStatus::Failed,
                done: None,
                message: Some(message),
            },
        }
    }
}

impl From<BulkEntryResult> for HeldBulkItem {
    fn from(item: BulkEntryResult) -> Self {
        Self::from_outcome(item.entry_id, item.outcome)
    }
}

/// A bulk action's results, in the order asked, or queued job details when
/// handled asynchronously on the job queue.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldBulkResponse {
    pub results: Vec<HeldBulkItem>,
    /// Durable job id when queued asynchronously (`202 Accepted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Number of entries queued when handled asynchronously (`202 Accepted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<usize>,
}

/// Lifecycle state of an asynchronous bulk held job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldBulkJobState {
    Queued,
    Running,
    Done,
    Failed,
}

impl From<BulkJobState> for HeldBulkJobState {
    fn from(state: BulkJobState) -> Self {
        match state {
            BulkJobState::Queued => Self::Queued,
            BulkJobState::Running => Self::Running,
            BulkJobState::Done => Self::Done,
            BulkJobState::Failed => Self::Failed,
        }
    }
}

/// Live status and per-entry outcomes for an asynchronous bulk held job.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldBulkJobStatusResponse {
    pub job_id: String,
    pub action: HeldBulkAction,
    pub state: HeldBulkJobState,
    pub processed: usize,
    pub total: usize,
    pub results: Vec<HeldBulkItem>,
    /// Fixed user-safe sentence when `state == failed`.
    pub message: Option<String>,
}

impl From<BulkJobStatus> for HeldBulkJobStatusResponse {
    fn from(status: BulkJobStatus) -> Self {
        Self {
            job_id: status.job_id.to_string(),
            action: status.action.into(),
            state: status.state.into(),
            processed: status.processed,
            total: status.total,
            results: status.results.into_iter().map(HeldBulkItem::from).collect(),
            message: status.message,
        }
    }
}

/// Query parameters for `GET /api/v3/held/resolve-mbid`.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HeldResolveMbidQuery {
    /// A MusicBrainz release/release-group URL or raw UUID.
    pub input: String,
}

/// Resolved MusicBrainz release or release-group target for instant Match picking.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldMatchResolveResponse {
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub year: Option<i32>,
    pub album_type: Option<String>,
    pub disambiguation: Option<String>,
    /// Distinct audio track counts across editions of this release group (sorted ascending).
    pub track_counts: Vec<u32>,
    /// Exact audio track count when resolved from a specific MusicBrainz release.
    pub matched_release_track_count: Option<u32>,
    /// Unique media formats reported across editions.
    pub formats: Vec<String>,
    pub in_library: bool,
}

impl From<ResolvedMatchTarget> for HeldMatchResolveResponse {
    fn from(target: ResolvedMatchTarget) -> Self {
        Self {
            release_group_mbid: target.release_group_mbid,
            release_mbid: target.release_mbid,
            title: target.title,
            artist: target.artist,
            year: target.year,
            album_type: target.album_type,
            disambiguation: target.disambiguation,
            track_counts: target.track_counts,
            matched_release_track_count: target.matched_release_track_count,
            formats: target.formats,
            in_library: target.in_library,
        }
    }
}

/// What an action did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldActionResponse {
    /// Files now in the library.
    pub imported: usize,
    /// Files the library already held, so nothing was added.
    pub already_owned: usize,
    /// Files deleted.
    pub discarded: usize,
    /// Files still held.
    pub still_held: usize,
    /// Why the first file still held stays, when one does.
    pub message: Option<String>,
}

impl From<Acted> for HeldActionResponse {
    fn from(acted: Acted) -> Self {
        Self {
            imported: acted.imported,
            already_owned: acted.owned,
            discarded: acted.discarded,
            still_held: acted.held.len(),
            message: acted.message.or_else(|| {
                acted
                    .held
                    .first()
                    .map(|reason| format!("{} {}", reason.message(), reason.action()))
            }),
        }
    }
}

/// How one file of a bulk re-check went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldRecheckStatus {
    /// AcoustID now agrees; the file was imported.
    Imported,
    /// Still no confident agreement; the file stays held.
    StillHeld,
    /// The check or the import failed.
    Error,
}

/// One file of a bulk re-check.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldRecheckItem {
    pub entry_id: i64,
    pub file_id: i64,
    pub status: HeldRecheckStatus,
    /// Why it failed.
    pub message: Option<String>,
}

/// A bulk re-check's results.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HeldRecheckAllResponse {
    pub results: Vec<HeldRecheckItem>,
}

fn viewer(principal: &Principal) -> Viewer {
    Viewer {
        user_id: principal.user_id().to_owned(),
        admin: principal.is_admin(),
    }
}

impl From<HeldError> for ApiError {
    fn from(error: HeldError) -> Self {
        match error {
            HeldError::ProviderUnavailable(cause) => ApiError::unavailable(
                Unavailable::Provider {
                    provider: "musicbrainz",
                    retry_after: None,
                },
                cause,
            ),
            HeldError::Busy(operation) => ApiError::unavailable(
                Unavailable::ServerBusy,
                format_args!("held operation busy: {operation}"),
            ),
            other => ApiError::from(match other {
                HeldError::NotFound(_) => RequestsError::NotFound,
                HeldError::Refused(message) => RequestsError::Conflict { message },
                error @ HeldError::InUse => RequestsError::Conflict {
                    message: error.to_string(),
                },
                HeldError::Invalid(message) => RequestsError::InvalidInput { message },
                HeldError::Unavailable(cause) => RequestsError::internal(&cause),
                HeldError::ProviderUnavailable(_) | HeldError::Busy(_) => unreachable!(),
            }),
        }
    }
}

/// Runs a held action to its end and waits for it. An action claims its
/// entry and gives it back when done, so it runs detached: a request that
/// goes away mid-way (a closed tab, a proxy timeout) cannot leave the entry
/// claimed, while `held` tracks it so graceful shutdown drains it before
/// SQLite closes.
async fn run_to_end<T: Send + 'static>(
    held: &Arc<HeldService>,
    action: impl Future<Output = Result<T, HeldError>> + Send + 'static,
) -> Result<T, ApiError> {
    let guard = held.begin_action().map_err(ApiError::from)?;
    tokio::spawn(async move {
        let _guard = guard;
        action.await
    })
    .await
    .map_err(|error| HeldError::Unavailable(format!("held action did not finish: {error}")))?
    .map_err(ApiError::from)
}

/// Ids arrive as path text; a non-number is simply not found.
fn id_of(text: &str) -> Result<i64, ApiError> {
    text.parse()
        .map_err(|_| ApiError::from(RequestsError::NotFound))
}

/// Entries waiting for your decision, newest first, with when each
/// expires. `GET /api/v3/held`.
#[utoipa::path(
    get,
    tag = "held",
    path = "/api/v3/held",
    params(HeldListQuery),
    responses((status = 200, body = Page<HeldEntryResponse>))
)]
pub async fn list_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    ValidQuery(query): ValidQuery<HeldListQuery>,
) -> Result<Json<Page<HeldEntryResponse>>, ApiError> {
    let paging = PageRequest::<(i64, i64)>::read(
        query.limit,
        query.cursor.as_deref(),
        HELD_PAGE_DEFAULT,
        HELD_PAGE_MAX,
    )?;
    let (entries, total) = service
        .list_page(
            &viewer(&principal),
            query.all,
            ListPageQuery {
                release_group_mbid: query.release_group_mbid.filter(|mbid| !mbid.is_empty()),
                task_id: query.task_id.filter(|id| !id.is_empty()),
                entry_id: query.entry_id,
                after: paging.after,
                limit: paging.limit.saturating_add(1),
            },
        )
        .await?;
    let page =
        Page::cut(entries, paging.limit, |entry| (entry.created_at, entry.id)).with_total(total);
    let mut check = service.albums_to_check(&page.items).await;
    Ok(Json(page.map(|entry| {
        let album = check.remove(&entry.id);
        HeldEntryResponse {
            check_album_id: album,
            ..entry.into()
        }
    })))
}

/// Import an entry's held files (all, or those named), skipping the check
/// that held each. A file no better than your copy stays held until "Use
/// this file"; a file that would replace a copy needs AcoustID to confirm
/// its recording unless "Use this file" is pressed for it; a lower-quality
/// version replaces yours only by "Use this version", and yours goes to the
/// recycle bin.
/// `POST /api/v3/held/{entry_id}/import`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/{entry_id}/import",
    params(("entry_id" = i64, Path, description = "Held entry id")),
    request_body = HeldFilesRequest,
    responses((status = 200, body = HeldActionResponse))
)]
pub async fn import_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    Path(entry_id): Path<String>,
    ValidJson(body): ValidJson<HeldFilesRequest>,
) -> Result<Json<HeldActionResponse>, ApiError> {
    let entry_id = id_of(&entry_id)?;
    let held = Arc::clone(&service);
    let acted = run_to_end(&held, async move {
        service
            .import(
                &viewer(&principal),
                entry_id,
                body.file_ids,
                principal.user_id(),
            )
            .await
    })
    .await?;
    Ok(Json(acted.into()))
}

/// Import an entry's held files as the album a curator picked: the app
/// pairs them with its tracks. `POST /api/v3/held/{entry_id}/match`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/{entry_id}/match",
    params(("entry_id" = i64, Path, description = "Held entry id")),
    request_body = HeldMatchRequest,
    responses((status = 200, body = HeldActionResponse))
)]
pub async fn match_handler(
    State(service): State<Arc<HeldService>>,
    curator: Curator,
    Path(entry_id): Path<String>,
    ValidJson(body): ValidJson<HeldMatchRequest>,
) -> Result<Json<HeldActionResponse>, ApiError> {
    let viewer = Viewer {
        user_id: curator.user_id().to_owned(),
        admin: curator.is_admin(),
    };
    let entry_id = id_of(&entry_id)?;
    let actor = curator.user_id().to_owned();
    let held = Arc::clone(&service);
    let acted = run_to_end(&held, async move {
        service
            .match_album(
                &viewer,
                entry_id,
                &body.release_group_mbid,
                body.file_ids,
                &actor,
            )
            .await
    })
    .await?;
    Ok(Json(acted.into()))
}

/// Ask AcoustID again about an entry's files it heard as another recording
/// or could not confirm; files it now confirms are imported.
/// `POST /api/v3/held/{entry_id}/recheck`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/{entry_id}/recheck",
    params(("entry_id" = i64, Path, description = "Held entry id")),
    request_body = HeldFilesRequest,
    responses((status = 200, body = HeldActionResponse))
)]
pub async fn recheck_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    Path(entry_id): Path<String>,
    ValidJson(body): ValidJson<HeldFilesRequest>,
) -> Result<Json<HeldActionResponse>, ApiError> {
    let entry_id = id_of(&entry_id)?;
    let held = Arc::clone(&service);
    let acted = run_to_end(&held, async move {
        service
            .recheck(
                &viewer(&principal),
                entry_id,
                body.file_ids,
                principal.user_id(),
            )
            .await
    })
    .await?;
    Ok(Json(acted.into()))
}

/// Re-check AcoustID holds across entries (at most 25 checks a call).
/// `POST /api/v3/held/recheck`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/recheck",
    request_body = HeldRecheckAllRequest,
    responses((status = 200, body = HeldRecheckAllResponse))
)]
pub async fn recheck_all_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    ValidJson(body): ValidJson<HeldRecheckAllRequest>,
) -> Result<Json<HeldRecheckAllResponse>, ApiError> {
    let held = Arc::clone(&service);
    let results = run_to_end(&held, async move {
        service
            .recheck_bulk(&viewer(&principal), body.entry_ids, principal.user_id())
            .await
    })
    .await?;
    Ok(Json(HeldRecheckAllResponse {
        results: results
            .into_iter()
            .map(|item| {
                let (status, message) = match item.outcome {
                    Ok(true) => (HeldRecheckStatus::Imported, None),
                    Ok(false) => (HeldRecheckStatus::StillHeld, None),
                    Err(message) => (HeldRecheckStatus::Error, Some(message)),
                };
                HeldRecheckItem {
                    entry_id: item.entry_id,
                    file_id: item.file_id,
                    status,
                    message,
                }
            })
            .collect(),
    }))
}

/// Import or discard many entries (at most 25 a call). Import takes only
/// the files offering Import or Retry, and those no better than yours.
/// Batches of 6 to 25 imports queue onto the durable job queue and return
/// `202 Accepted`.
/// `POST /api/v3/held/bulk`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/bulk",
    request_body = HeldBulkRequest,
    responses(
        (status = 200, description = "Handled synchronously", body = HeldBulkResponse),
        (status = 202, description = "Queued for background bulk import", body = HeldBulkResponse),
    )
)]
pub async fn bulk_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    ValidJson(body): ValidJson<HeldBulkRequest>,
) -> Result<(StatusCode, Json<HeldBulkResponse>), ApiError> {
    if body.entry_ids.is_empty() || body.entry_ids.len() > BULK_ACTION_LIMIT {
        return Err(ApiError::from(HeldError::Invalid(format!(
            "Pick between 1 and {BULK_ACTION_LIMIT} entries."
        ))));
    }
    let mut seen = std::collections::HashSet::new();
    let deduped: Vec<i64> = body
        .entry_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect();
    let action = match body.action {
        HeldBulkAction::Import => BulkAction::Import,
        HeldBulkAction::Discard => BulkAction::Discard,
    };
    if action == BulkAction::Import && deduped.len() > BULK_SYNC_IMPORT_LIMIT {
        let (job_id, queued) = service
            .enqueue_bulk(&viewer(&principal), deduped, action)
            .await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(HeldBulkResponse {
                results: Vec::new(),
                job_id: Some(job_id.to_string()),
                queued: Some(queued),
            }),
        ));
    }
    let held = Arc::clone(&service);
    let results = run_to_end(&held, async move {
        service
            .bulk(&viewer(&principal), deduped, action, principal.user_id())
            .await
    })
    .await?;
    Ok((
        StatusCode::OK,
        Json(HeldBulkResponse {
            results: results
                .into_iter()
                .map(|(entry_id, done)| HeldBulkItem::from_outcome(entry_id, done))
                .collect(),
            job_id: None,
            queued: None,
        }),
    ))
}

/// Live status and per-entry outcomes for a queued held bulk job.
/// `GET /api/v3/held/bulk/{job_id}`.
#[utoipa::path(
    get,
    tag = "held",
    path = "/api/v3/held/bulk/{job_id}",
    params(("job_id" = i64, Path, description = "Held bulk job id")),
    responses((status = 200, body = HeldBulkJobStatusResponse))
)]
pub async fn bulk_job_status_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    Path(job_id): Path<String>,
) -> Result<Json<HeldBulkJobStatusResponse>, ApiError> {
    let job_id = id_of(&job_id)?;
    let status = service.bulk_job_status(&viewer(&principal), job_id).await?;
    Ok(Json(status.into()))
}

/// Resolve a MusicBrainz release/release-group URL or raw UUID for instant
/// curator Match picking. `GET /api/v3/held/resolve-mbid`.
#[utoipa::path(
    get,
    tag = "held",
    path = "/api/v3/held/resolve-mbid",
    params(HeldResolveMbidQuery),
    responses((status = 200, body = HeldMatchResolveResponse))
)]
pub async fn resolve_mbid_handler(
    State(service): State<Arc<HeldService>>,
    curator: Curator,
    ValidQuery(query): ValidQuery<HeldResolveMbidQuery>,
) -> Result<Json<HeldMatchResolveResponse>, ApiError> {
    let target = service
        .resolve_match_target(&LibraryView::mine(&curator), &query.input)
        .await?;
    Ok(Json(target.into()))
}

/// Delete an entry's held files (all, or those named). For a download, the
/// album's automatic retry resumes. `POST /api/v3/held/{entry_id}/discard`.
#[utoipa::path(
    post,
    tag = "held",
    path = "/api/v3/held/{entry_id}/discard",
    params(("entry_id" = i64, Path, description = "Held entry id")),
    request_body = HeldFilesRequest,
    responses((status = 200, body = HeldActionResponse))
)]
pub async fn discard_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    Path(entry_id): Path<String>,
    ValidJson(body): ValidJson<HeldFilesRequest>,
) -> Result<Json<HeldActionResponse>, ApiError> {
    let entry_id = id_of(&entry_id)?;
    let held = Arc::clone(&service);
    let acted = run_to_end(&held, async move {
        service
            .discard(&viewer(&principal), entry_id, body.file_ids)
            .await
    })
    .await?;
    Ok(Json(acted.into()))
}

/// Play a held file, with byte ranges so the player can seek.
/// `GET /api/v3/held/files/{file_id}/audio`.
#[utoipa::path(
    get,
    tag = "held",
    path = "/api/v3/held/files/{file_id}/audio",
    params(("file_id" = i64, Path, description = "Held file id")),
    responses(
        (status = 200, description = "The held file", content_type = "application/octet-stream"),
        (status = 206, description = "The requested byte range", content_type = "application/octet-stream"),
        (status = 416, description = "The range lies outside the file")
    )
)]
pub async fn audio_handler(
    State(service): State<Arc<HeldService>>,
    User(principal): User,
    Path(file_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (root, path) = service
        .audio_path(&viewer(&principal), id_of(&file_id)?)
        .await?;
    let content_type = path
        .extension()
        .and_then(|ext| content_type_for_extension(&ext.to_string_lossy()))
        .unwrap_or("application/octet-stream");
    // Open once beneath the real base folder (`held`, `drop`, or import
    // folder) without following any link below it; read length from the open
    // fd and stream directly from that handle.
    let located = LocatedFile {
        root,
        path,
        links: RootLinks::Follow,
    };
    let opened = tokio::task::spawn_blocking(move || {
        let opened = located.open()?;
        let total = opened.metadata()?.len();
        Ok::<_, std::io::Error>((opened, total))
    })
    .await
    .map_err(|_| ApiError::from(RequestsError::NotFound))?;
    let (opened, total) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            if droppedneedle_kernel::beneath::met_a_link(&error) {
                tracing::warn!(%error, "held audio read refused on link");
            }
            return Err(ApiError::from(RequestsError::NotFound));
        }
    };
    let Some(span) = DirectSpan::for_request(range_header(&headers), total) else {
        let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        return Ok(response);
    };
    let mut response = Response::new(Body::from_stream(open_file_range(
        opened, span.start, span.len,
    )));
    *response.status_mut() = span.status();
    span.write_headers(response.headers_mut());
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    Ok(response)
}

/// On-demand pure-Rust time-frequency spectrogram for a held audio file.
/// `GET /api/v3/held/files/{file_id}/spectrogram`.
#[utoipa::path(
    get,
    tag = "held",
    path = "/api/v3/held/files/{file_id}/spectrogram",
    params(
        ("file_id" = i64, Path, description = "Held file id"),
        SpectrogramQuery,
    ),
    responses(
        (status = 200, description = "Time-frequency spectrogram matrix", body = SpectrogramView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator or admin required"),
        (status = 404, description = "Unknown held file"),
        (status = 503, description = "Held spectrogram worker pool busy or timed out"),
    )
)]
pub async fn spectrogram_handler(
    State(service): State<Arc<HeldService>>,
    curator: Curator,
    Path(file_id): Path<String>,
    ValidQuery(query): ValidQuery<SpectrogramQuery>,
) -> Result<Json<SpectrogramView>, ApiError> {
    let width = query.width.unwrap_or(DEFAULT_SPECTROGRAM_WIDTH);
    let height = query.height.unwrap_or(DEFAULT_SPECTROGRAM_HEIGHT);
    let view = service
        .spectrogram(
            &viewer(curator.principal()),
            id_of(&file_id)?,
            width,
            height,
        )
        .await?;
    Ok(Json(view))
}

/// The held-list routes. Match is for curators; the rest for the entry's
/// owner and admins, checked by the service.
pub fn routes() -> Routes<Arc<HeldService>> {
    Routes::new()
        .user(routes!(list_handler))
        .user(routes!(recheck_all_handler))
        .user(routes!(bulk_handler))
        .user(routes!(bulk_job_status_handler))
        .curator(routes!(resolve_mbid_handler))
        .user(routes!(import_handler))
        .curator(routes!(match_handler))
        .user(routes!(recheck_handler))
        .user(routes!(discard_handler))
        .user(routes!(audio_handler))
        .curator(routes!(spectrogram_handler))
}
