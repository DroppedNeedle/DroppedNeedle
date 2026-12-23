//! Bulk song requesting for playlists: fast-path inline filing when every
//! eligible song already carries a `recording_mbid` (0 MusicBrainz calls),
//! and a background [`REQUEST_TRACKS`] durable job when recordings still need
//! to be resolved from ISRCs or album tracklists.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_auth::Principal;
use droppedneedle_catalog::collections::models::PlaylistTrack;
use droppedneedle_catalog::collections::store::entry_recordings;
use droppedneedle_catalog::collections::store::playlists::PlaylistRow;
use droppedneedle_catalog::metadata::error::CatalogError;
use droppedneedle_catalog::metadata::models::AlbumTrack;
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{
    EnqueueIfInactive, JobCtx, JobError, JobHandler, JobKind, KindSpec, Outcome, PAYLOAD_INVALID,
    State,
};
use droppedneedle_kernel::runtime_config::{Live, sections::MusicBrainzSettings};
use droppedneedle_kernel::text::first_artist;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::{ProviderError, RequestPriority};
use serde::{Deserialize, Serialize};

use super::models::{
    PlaylistTrackJobState, PlaylistTrackRequestBody, PlaylistTrackRequestResult,
    TrackRequestFailureReason,
};
use super::{PlaylistRequestError, PlaylistRequests, count, missing_album};
use crate::dispatch::DispatchOrigin;
use crate::imports::spotify_albums::same_title;
use crate::requests::auth::auto_approves;
use crate::requests::batches::BatchFiling;
use crate::requests::batches::models::{BatchOutcome, BatchSource};
use crate::requests::batches::store::{BatchHead, BatchItem, BatchStore, NewBatch};
use crate::requests::error::RequestsError;
use crate::requests::ledger::{QuotaRefusal, RequestStatus};
use crate::requests::models::RequestKind;
use crate::requests::quota::QuotaLedger;
use crate::requests::service::{Held, RequestsService, add_held_tracks, held_for};
use crate::requests::sqlite::row_key;

/// Most individual songs one press files.
pub const PRESS_MAX_SONGS: usize = 200;
/// Most ticked playlist entry ids accepted in one request.
pub const MAX_SELECTED_ENTRIES: usize = 300;

/// Durable job kind resolving and filing playlist bulk song requests.
pub const REQUEST_TRACKS: JobKind = JobKind::new("playlist.request_tracks");

/// Durable job specification: 5 attempts, 30s..600s backoff, 30 min run timeout.
pub const SPEC: KindSpec = KindSpec::new(REQUEST_TRACKS)
    .max_attempts(5)
    .backoff(Duration::from_secs(30), Duration::from_secs(600))
    .run_timeout(Duration::from_secs(1800));

/// MusicBrainz did not answer; the job retries with backoff.
pub const MUSICBRAINZ_UNAVAILABLE: &str = "MUSICBRAINZ_UNAVAILABLE";
/// Storage quota or disk budget refused the job's asks.
pub const STORAGE_FULL: &str = "STORAGE_FULL";
/// Request quota was spent before the job filed.
pub const QUOTA_EXCEEDED: &str = "QUOTA_EXCEEDED";
/// Unrecoverable failure while running the bulk song job.
pub const TRACK_REQUEST_FAILED: &str = "TRACK_REQUEST_FAILED";

/// Longest wait for MusicBrainz settings to be saved before rechecking.
const SETTINGS_RECHECK: Duration = Duration::from_secs(300);
/// Flush newly resolved `recording_mbid`s every N entries so progress survives
/// cancellation or transient MusicBrainz outages.
const WRITEBACK_FLUSH_EVERY: usize = 20;
/// Batch size for checking newly resolved recordings against request and
/// library state so the resolution loop avoids per-track SQLite reads.
const ELIGIBILITY_FLUSH_EVERY: usize = 50;

/// Stable durable-job idempotency key for one playlist's bulk song job.
pub fn job_key(playlist_id: &str) -> String {
    format!("playlist_request_tracks:{playlist_id}")
}

/// Live in-memory progress for a running bulk song-request job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackJobProgress {
    /// Songs checked so far.
    pub resolved: u32,
    /// Total eligible songs to check.
    pub total: u32,
}

/// Shared live progress map keyed by `playlist_id`. Authoritative
/// `idempotency_key` and `user_id` live in the durable job payload.
pub type TrackProgressMap = Arc<Mutex<HashMap<String, TrackJobProgress>>>;

/// Durable payload stored on `playlist.request_tracks` jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TrackRequestJobPayload {
    pub(crate) playlist_id: String,
    pub(crate) user_id: String,
    pub(crate) idempotency_key: String,
    pub(crate) entry_ids: Option<Vec<String>>,
    pub(crate) total: u32,
}

/// Pre-loaded eligibility state for pre-resolved entries of a playlist.
struct PreResolvedEligibility {
    track_states: HashMap<String, (RequestStatus, Option<String>)>,
    held_tracks: HashMap<String, Held>,
    checked_recordings: HashSet<String>,
    pending_total: u32,
}
/// One resolved song ready for batch filing.
struct TrackCandidate {
    recording_mbid: String,
    release_group_mbid: String,
    track_title: String,
    album_name: String,
    artist_name: String,
    duration_seconds: Option<i64>,
}

/// Extract a valid lowercased `recording_mbid` from a playlist entry.
pub(super) fn valid_recording(track: &PlaylistTrack) -> Option<String> {
    track
        .recording_mbid
        .as_deref()
        .map(str::to_ascii_lowercase)
        .filter(|id| is_valid_mbid(id))
}

/// Unique recording matching `title` on a cached album tracklist.
pub(super) fn unique_recording_on_tracks(tracks: &[AlbumTrack], title: &str) -> Option<String> {
    let found: HashSet<String> = tracks
        .iter()
        .filter(|track| same_title(&track.title, title))
        .filter_map(|track| track.recording_id.as_deref())
        .map(str::to_ascii_lowercase)
        .filter(|id| is_valid_mbid(id))
        .collect();
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(recording), None) => Some(recording),
        _ => None,
    }
}

/// Drop guard removing `playlist_id` from the live progress map on any exit.
struct ProgressGuard {
    progress: TrackProgressMap,
    playlist_id: String,
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        let mut map = self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(&self.playlist_id);
    }
}

impl PlaylistRequests {
    /// Ask for a playlist's missing songs individually (or only `entry_ids`
    /// when supplied). Files inline with zero MusicBrainz calls when every
    /// eligible song already knows its `recording_mbid`; otherwise queues a
    /// background [`REQUEST_TRACKS`] job.
    pub async fn request_tracks(
        &self,
        caller: &Principal,
        playlist_id: &str,
        body: &PlaylistTrackRequestBody,
    ) -> Result<PlaylistTrackRequestResult, PlaylistRequestError> {
        let key = body.idempotency_key.trim().to_ascii_lowercase();
        if uuid::Uuid::parse_str(&key).is_err() {
            return Err(RequestsError::InvalidInput {
                message: "idempotency_key must be a UUID".to_owned(),
            }
            .into());
        }
        let selected_ids: Option<Vec<String>> = match &body.entry_ids {
            None => None,
            Some(ids) => {
                if ids.is_empty() || ids.len() > MAX_SELECTED_ENTRIES {
                    return Err(RequestsError::InvalidInput {
                        message: format!(
                            "entry_ids must contain between 1 and {MAX_SELECTED_ENTRIES} entries"
                        ),
                    }
                    .into());
                }
                let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
                let deduped: Vec<String> = ids
                    .iter()
                    .filter(|id| seen.insert(id.as_str()))
                    .cloned()
                    .collect();
                Some(deduped)
            }
        };

        let (row, mut tracks) = self.editable(caller, playlist_id).await?;

        // 1. Idempotency replay check FIRST (requires matching owner, source, and track kind).
        let batches = BatchStore::new(self.requests.library.clone());
        if let Some(head) = batches.head(&key).await? {
            return self.track_filed_before(caller, &head).await;
        }

        // 2. Mutual exclusion against any active (`queued` or `running`) job on this playlist,
        // guarding BOTH fast-path and slow-path against concurrent quota/approval races and
        // collaborative user leakage.
        let key_for_job = job_key(playlist_id);
        if let Some(active) = self
            .queue
            .active_for_key(REQUEST_TRACKS, &key_for_job)
            .await
            .map_err(|error| RequestsError::internal(&error))?
        {
            if let Ok(payload) = active.payload::<TrackRequestJobPayload>()
                && payload.idempotency_key == key
                && payload.user_id == caller.user_id()
            {
                return Ok(PlaylistTrackRequestResult::Queued {
                    total: payload.total,
                });
            }
            return Err(PlaylistRequestError::TrackRequestRunning);
        }

        // 3. Filter eligible entries.
        if let Some(wanted_ids) = &selected_ids {
            let wanted: HashSet<&str> = wanted_ids.iter().map(String::as_str).collect();
            if !tracks
                .iter()
                .any(|track| wanted.contains(track.id.as_str()))
            {
                return Err(PlaylistRequestError::NotFound);
            }
            tracks.retain(|track| {
                wanted.contains(track.id.as_str()) && missing_album(track).is_some()
            });
        } else {
            let queued = self.sync_queue(&row).await?;
            tracks.retain(|track| !queued.contains(&track.id) && missing_album(track).is_some());
        }

        // Check active/cancelling whole-album requests so songs already covered by a
        // live album ask are never looked up on MusicBrainz or double-requested.
        let active_albums = self.active_album_groups(&tracks).await?;

        // 4. Fast-path when every track not already covered by an active album request
        // already has a valid `recording_mbid`.
        let needs_lookup = tracks.iter().any(|track| {
            missing_album(track).is_some_and(|group| !active_albums.contains(&group))
                && valid_recording(track).is_none()
        });
        if !needs_lookup {
            let mut album_already_requested = 0_u32;
            let mut candidates = Vec::new();
            for track in &tracks {
                let Some(group) = missing_album(track) else {
                    continue;
                };
                if let Some(recording) = valid_recording(track) {
                    candidates.push(TrackCandidate {
                        recording_mbid: recording,
                        release_group_mbid: group,
                        track_title: track.track_name.trim().to_owned(),
                        album_name: track.album_name.trim().to_owned(),
                        artist_name: first_artist(&track.artist_name),
                        duration_seconds: track.duration.map(|seconds| seconds.round() as i64),
                    });
                } else if active_albums.contains(&group) {
                    album_already_requested = album_already_requested.saturating_add(1);
                }
            }
            return self
                .file_track_candidates(caller, &row, &key, candidates, 0, album_already_requested)
                .await;
        }

        // 5. Slow-path: pre-check storage admission and quota room before queueing MB work.
        self.requests
            .quota
            .check_storage_admission(caller.user_id(), caller.role(), DispatchOrigin::User)
            .await?;
        if self.room(caller).await? == Some(0)
            && let Some(gate) =
                self.requests
                    .quota
                    .request_gate(caller.user_id(), caller.role(), 1)?
        {
            return Err(QuotaLedger::refusal(&QuotaRefusal {
                used: gate.limit,
                limit: gate.limit,
                window_days: gate.window_days,
            })
            .into());
        }

        let total = self
            .load_pre_resolved_eligibility(&tracks, &active_albums)
            .await?
            .pending_total;
        let payload_entry_ids = selected_ids
            .as_ref()
            .map(|_| tracks.iter().map(|track| track.id.clone()).collect());
        let payload = TrackRequestJobPayload {
            playlist_id: playlist_id.to_owned(),
            user_id: caller.user_id().to_owned(),
            idempotency_key: key.clone(),
            entry_ids: payload_entry_ids,
            total,
        };
        let queue = self.queue.clone();
        let job_key_tx = key_for_job.clone();
        let payload_tx = payload.clone();
        let enqueued = self
            .requests
            .library
            .db()
            .write(
                Lane::Foreground,
                "playlist.request_tracks.enqueue",
                move |tx| queue.enqueue_if_inactive(tx, REQUEST_TRACKS, &job_key_tx, &payload_tx),
            )
            .await
            .map_err(|error| match error {
                JobError::Db(droppedneedle_kernel::db::DbError::Busy { operation }) => {
                    RequestsError::Busy { operation }
                }
                other => RequestsError::internal(&other),
            })?;

        match enqueued {
            EnqueueIfInactive::Enqueued(_) => Ok(PlaylistTrackRequestResult::Queued { total }),
            EnqueueIfInactive::Active(active) => {
                if let Ok(existing) = active.payload::<TrackRequestJobPayload>()
                    && existing.idempotency_key == key
                    && existing.user_id == caller.user_id()
                {
                    return Ok(PlaylistTrackRequestResult::Queued {
                        total: existing.total,
                    });
                }
                Err(PlaylistRequestError::TrackRequestRunning)
            }
        }
    }

    /// Replay answer for a previously persisted bulk song batch.
    async fn track_filed_before(
        &self,
        caller: &Principal,
        head: &BatchHead,
    ) -> Result<PlaylistTrackRequestResult, PlaylistRequestError> {
        if head.user_id != caller.user_id()
            || head.source != BatchSource::Playlist
            || head.request_kind != RequestKind::Track
        {
            return Err(RequestsError::InvalidInput {
                message: "This idempotency key is already in use.".to_owned(),
            }
            .into());
        }
        let items = BatchStore::new(self.requests.library.clone())
            .items(&head.id)
            .await?;
        let requested = items
            .iter()
            .filter(|item| item.outcome == BatchOutcome::Requested)
            .count();
        let in_library = items
            .iter()
            .filter(|item| item.outcome == BatchOutcome::SkippedInLibrary)
            .count();
        let already_requested = items
            .iter()
            .filter(|item| item.outcome == BatchOutcome::SkippedDuplicate)
            .count();
        Ok(PlaylistTrackRequestResult::Completed {
            batch_id: Some(head.id.clone()),
            requested: count(requested),
            in_library: count(in_library),
            already_requested: count(already_requested),
            rejected_before: 0,
            over_cap: 0,
            over_quota: 0,
            unresolved: 0,
            needs_approval: !auto_approves(caller.role()),
        })
    }

    /// Release groups among `tracks` that already have an active or cancelling
    /// whole-album request.
    async fn active_album_groups(
        &self,
        tracks: &[PlaylistTrack],
    ) -> Result<HashSet<String>, RequestsError> {
        let groups: Vec<String> = tracks
            .iter()
            .filter_map(missing_album)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        self.active_album_groups_for(&groups).await
    }

    async fn active_album_groups_for(
        &self,
        groups: &[String],
    ) -> Result<HashSet<String>, RequestsError> {
        if groups.is_empty() {
            return Ok(HashSet::new());
        }
        let states = self
            .requests
            .store
            .states_of(RequestKind::Album, groups)
            .await?;
        Ok(states
            .into_iter()
            .filter(|(_, (status, _))| is_active_or_cancelling(*status))
            .map(|(group, _)| group)
            .collect())
    }

    /// Pre-load track request states and held status for pre-resolved entries
    /// not covered by an active album request, and count genuinely pending items.
    async fn load_pre_resolved_eligibility(
        &self,
        tracks: &[PlaylistTrack],
        active_albums: &HashSet<String>,
    ) -> Result<PreResolvedEligibility, RequestsError> {
        let pre_recordings: Vec<String> = tracks
            .iter()
            .filter(|track| {
                missing_album(track).is_some_and(|group| !active_albums.contains(&group))
            })
            .filter_map(valid_recording)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let track_states = if pre_recordings.is_empty() {
            HashMap::new()
        } else {
            self.requests
                .store
                .states_of(RequestKind::Track, &pre_recordings)
                .await?
        };
        let held_tracks = if pre_recordings.is_empty() {
            HashMap::new()
        } else {
            held_for(&self.requests.library, RequestKind::Track, &pre_recordings).await?
        };
        let pending = tracks
            .iter()
            .filter(|track| {
                let Some(group) = missing_album(track) else {
                    return false;
                };
                if active_albums.contains(&group) {
                    return false;
                }
                match valid_recording(track) {
                    None => true,
                    Some(rec) => is_recording_eligible(&rec, &held_tracks, &track_states),
                }
            })
            .count();
        Ok(PreResolvedEligibility {
            track_states,
            held_tracks,
            checked_recordings: pre_recordings.into_iter().collect(),
            pending_total: count(pending),
        })
    }

    /// Deduplicate, classify through the held door and live request ledger,
    /// apply per-press cap and 1:1 request quota, and persist the grouped
    /// track batch (even when `requested == 0` for idempotent replay).
    async fn file_track_candidates(
        &self,
        caller: &Principal,
        row: &PlaylistRow,
        key: &str,
        candidates: Vec<TrackCandidate>,
        unresolved: u32,
        album_already_requested: u32,
    ) -> Result<PlaylistTrackRequestResult, PlaylistRequestError> {
        let mut seen = HashSet::with_capacity(candidates.len());
        let unique: Vec<TrackCandidate> = candidates
            .into_iter()
            .filter(|cand| seen.insert(cand.recording_mbid.clone()))
            .collect();
        let recordings: Vec<String> = unique
            .iter()
            .map(|cand| cand.recording_mbid.clone())
            .collect();
        let groups: Vec<String> = unique
            .iter()
            .map(|cand| cand.release_group_mbid.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let held = add_held_tracks(&self.requests.library, caller, &recordings).await?;
        let statuses = self
            .requests
            .store
            .states_of(RequestKind::Track, &recordings)
            .await?;
        let active_albums = self.active_album_groups_for(&groups).await?;

        let mut in_library = 0_u32;
        let mut already_requested = album_already_requested;
        let mut rejected_before = 0_u32;
        let mut over_cap = 0_u32;
        let mut over_quota = 0_u32;

        let mut skipped_items: Vec<BatchItem> = Vec::new();
        let mut asks: Vec<TrackCandidate> = Vec::new();

        for cand in unique {
            let status = statuses.get(&cand.recording_mbid).map(|state| state.0);
            let outcome = if held.contains_key(&cand.recording_mbid) {
                in_library += 1;
                Some(BatchOutcome::SkippedInLibrary)
            } else if status.is_some_and(is_active_or_cancelling)
                || active_albums.contains(&cand.release_group_mbid)
            {
                already_requested += 1;
                Some(BatchOutcome::SkippedDuplicate)
            } else if status == Some(RequestStatus::Rejected) {
                rejected_before += 1;
                Some(BatchOutcome::NotRequested)
            } else {
                None
            };
            if let Some(outcome) = outcome {
                skipped_items.push(track_batch_item(&cand, outcome));
            } else {
                asks.push(cand);
            }
        }

        if asks.len() > PRESS_MAX_SONGS {
            over_cap = count(asks.len() - PRESS_MAX_SONGS);
            asks.truncate(PRESS_MAX_SONGS);
        }
        if let Some(room) = self.room(caller).await? {
            let room = usize::try_from(room).unwrap_or(usize::MAX);
            if asks.len() > room {
                over_quota = count(asks.len() - room);
                asks.truncate(room);
            }
        }

        let mut track_durations: HashMap<String, i64> = HashMap::with_capacity(asks.len());
        let mut items: Vec<BatchItem> = Vec::with_capacity(asks.len() + skipped_items.len());
        for cand in &asks {
            if let Some(secs) = cand.duration_seconds
                && secs > 0
            {
                track_durations.insert(cand.recording_mbid.clone(), secs);
            }
            items.push(track_batch_item(cand, BatchOutcome::Requested));
        }
        items.extend(skipped_items);

        let head = BatchHead {
            id: key.to_owned(),
            user_id: caller.user_id().to_owned(),
            name: row.name.clone(),
            source_section: String::new(),
            created_at: self.requests.library.clock().now_ms(),
            source: BatchSource::Playlist,
            request_kind: RequestKind::Track,
        };
        let batch = NewBatch {
            head: head.clone(),
            items,
            made_from: None,
        };
        let service = RequestsService::new(&self.requests);
        let batches = BatchStore::new(self.requests.library.clone());
        match service
            .file_request_batch(caller, batch, &track_durations, true)
            .await?
        {
            BatchFiling::Filed => {}
            BatchFiling::Taken { .. } => {
                let existing = batches
                    .head(&head.id)
                    .await?
                    .ok_or(PlaylistRequestError::NotFound)?;
                return self.track_filed_before(caller, &existing).await;
            }
        }
        let filed = batches.items(&head.id).await?;
        let requested = count(
            filed
                .iter()
                .filter(|item| item.outcome == BatchOutcome::Requested)
                .count(),
        );
        Ok(PlaylistTrackRequestResult::Completed {
            batch_id: Some(head.id),
            requested,
            in_library,
            already_requested,
            rejected_before,
            over_cap,
            over_quota,
            unresolved,
            needs_approval: !auto_approves(caller.role()),
        })
    }

    /// Current state of the playlist's background bulk song-request job, if
    /// running or recently failed.
    pub(super) async fn track_job_state(
        &self,
        playlist_id: &str,
    ) -> Result<Option<PlaylistTrackJobState>, PlaylistRequestError> {
        let key = job_key(playlist_id);
        let Some(latest) = self
            .queue
            .latest(REQUEST_TRACKS, &key)
            .await
            .map_err(|error| RequestsError::internal(&error))?
        else {
            return Ok(None);
        };
        match latest.state {
            State::Queued | State::Running => {
                let live = {
                    let map = self
                        .progress
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    map.get(playlist_id).copied()
                };
                let (resolved, total) = match live {
                    Some(progress) => (progress.resolved, progress.total),
                    None => {
                        let total = self
                            .queue
                            .active_for_key(REQUEST_TRACKS, &key)
                            .await
                            .map_err(|error| RequestsError::internal(&error))?
                            .and_then(|active| active.payload::<TrackRequestJobPayload>().ok())
                            .map_or(0, |payload| payload.total);
                        (0, total)
                    }
                };
                Ok(Some(PlaylistTrackJobState::Running { resolved, total }))
            }
            State::Failed => {
                let reason = match latest.last_error.as_deref() {
                    Some(MUSICBRAINZ_UNAVAILABLE) => TrackRequestFailureReason::Unavailable,
                    Some(STORAGE_FULL) => TrackRequestFailureReason::StorageFull,
                    Some(QUOTA_EXCEEDED) => TrackRequestFailureReason::QuotaExceeded,
                    _ => TrackRequestFailureReason::Other,
                };
                Ok(Some(PlaylistTrackJobState::Failed { reason }))
            }
            State::Done => Ok(None),
        }
    }
}

fn track_batch_item(cand: &TrackCandidate, outcome: BatchOutcome) -> BatchItem {
    BatchItem {
        item_key: row_key(RequestKind::Track, &cand.recording_mbid),
        release_group_mbid: cand.release_group_mbid.clone(),
        recording_mbid: Some(cand.recording_mbid.clone()),
        artist_mbid: String::new(),
        album_name: cand.album_name.clone(),
        artist_name: cand.artist_name.clone(),
        track_title: Some(cand.track_title.clone()),
        outcome,
        request_status: None,
        song_count: None,
        request_generation: None,
    }
}

/// Durable job runner for [`REQUEST_TRACKS`].
pub struct PlaylistRequestTracksJobs {
    playlist_requests: Arc<PlaylistRequests>,
    settings: Live<MusicBrainzSettings>,
}

impl PlaylistRequestTracksJobs {
    /// Jobs running bulk song resolution over `playlist_requests`, waiting on
    /// MusicBrainz `settings` changes when MusicBrainz is unconfigured.
    pub fn new(
        playlist_requests: Arc<PlaylistRequests>,
        settings: Live<MusicBrainzSettings>,
    ) -> Self {
        Self {
            playlist_requests,
            settings,
        }
    }
}

/// Flush accumulated resolved `recording_mbid`s back onto `catalog_playlist_tracks`.
async fn flush_writeback(
    pr: &PlaylistRequests,
    playlist_id: &str,
    pending: &mut Vec<(String, String, String)>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending);
    if let Err(error) =
        entry_recordings::set_entries_recordings(&pr.collections_db, playlist_id, batch).await
    {
        tracing::warn!(
            playlist_id,
            %error,
            "playlist bulk song job: recording_mbid write-back failed"
        );
    }
}

impl JobHandler for PlaylistRequestTracksJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let pr = self.playlist_requests.clone();
        let mut changes = self.settings.subscribe();
        Box::pin(async move {
            let Ok(payload) = job.payload::<TrackRequestJobPayload>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            let _guard = ProgressGuard {
                progress: pr.progress.clone(),
                playlist_id: payload.playlist_id.clone(),
            };

            // If this press already filed before a crash, finish cleanly.
            let batches = BatchStore::new(pr.requests.library.clone());
            match batches.head(&payload.idempotency_key).await {
                Ok(Some(_)) => return Outcome::Done,
                Ok(None) => {}
                Err(error) => {
                    return requests_outcome(&payload.playlist_id, error, "batch head read failed");
                }
            }

            let caller = match pr.requests.store.account_of(&payload.user_id).await {
                Ok(Some(principal)) => principal,
                Ok(None) => return Outcome::Done,
                Err(error) => {
                    return requests_outcome(&payload.playlist_id, error, "caller lookup failed");
                }
            };

            let (row, mut tracks) = match pr.editable(&caller, &payload.playlist_id).await {
                Ok(found) => found,
                Err(PlaylistRequestError::NotFound) => return Outcome::Done,
                Err(PlaylistRequestError::Requests(RequestsError::Busy { .. })) => {
                    return Outcome::Busy;
                }
                Err(error) => {
                    tracing::warn!(
                        playlist_id = %payload.playlist_id,
                        ?error,
                        "playlist bulk song job: playlist read failed"
                    );
                    return Outcome::Fail {
                        code: TRACK_REQUEST_FAILED,
                    };
                }
            };

            if let Some(entry_ids) = &payload.entry_ids {
                let wanted: HashSet<&str> = entry_ids.iter().map(String::as_str).collect();
                tracks.retain(|track| {
                    wanted.contains(track.id.as_str()) && missing_album(track).is_some()
                });
            } else {
                let queued = match pr.sync_queue(&row).await {
                    Ok(queued) => queued,
                    Err(PlaylistRequestError::Requests(RequestsError::Busy { .. })) => {
                        return Outcome::Busy;
                    }
                    Err(error) => {
                        tracing::warn!(
                            playlist_id = %payload.playlist_id,
                            ?error,
                            "playlist bulk song job: sync queue read failed"
                        );
                        return Outcome::Fail {
                            code: TRACK_REQUEST_FAILED,
                        };
                    }
                };
                tracks
                    .retain(|track| !queued.contains(&track.id) && missing_album(track).is_some());
            }

            let active_albums = match pr.active_album_groups(&tracks).await {
                Ok(active) => active,
                Err(error) => {
                    return requests_outcome(
                        &payload.playlist_id,
                        error,
                        "album states read failed",
                    );
                }
            };

            let pre = match pr
                .load_pre_resolved_eligibility(&tracks, &active_albums)
                .await
            {
                Ok(pre) => pre,
                Err(error) => {
                    return requests_outcome(
                        &payload.playlist_id,
                        error,
                        "eligibility read failed",
                    );
                }
            };
            let total = pre.pending_total;
            let mut eligibility = EligibilityTracker::from_pre(pre);
            update_progress(&pr.progress, &payload.playlist_id, 0, total);

            let max_actionable = match pr.room(&caller).await {
                Ok(Some(room)) => PRESS_MAX_SONGS.min(usize::try_from(room).unwrap_or(usize::MAX)),
                Ok(None) => PRESS_MAX_SONGS,
                Err(error) => {
                    return requests_outcome(&payload.playlist_id, error, "room read failed");
                }
            };

            let isrcs =
                match entry_recordings::entry_isrcs(&pr.collections_db, &payload.playlist_id).await
                {
                    Ok(isrcs) => isrcs,
                    Err(droppedneedle_catalog::collections::db::StoreError::Busy(_)) => {
                        return Outcome::Busy;
                    }
                    Err(error) => {
                        tracing::warn!(
                            playlist_id = %payload.playlist_id,
                            %error,
                            "playlist bulk song job: ISRC read failed"
                        );
                        HashMap::new()
                    }
                };

            let mut album_cache: HashMap<String, Option<Vec<AlbumTrack>>> = HashMap::new();
            let mut pending_writeback: Vec<(String, String, String)> = Vec::new();
            let mut candidates: Vec<TrackCandidate> = Vec::new();
            let mut unresolved = 0_u32;
            let mut album_already_requested = 0_u32;
            let mut checked = 0_u32;

            for track in &tracks {
                if job.token().is_cancelled() {
                    flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback).await;
                    return Outcome::Busy;
                }
                let Some(group) = missing_album(track) else {
                    continue;
                };
                if active_albums.contains(&group) {
                    if let Some(recording) = valid_recording(track) {
                        candidates.push(track_candidate(track, group, recording));
                    } else {
                        album_already_requested = album_already_requested.saturating_add(1);
                    }
                    continue;
                }
                if let Some(recording) = valid_recording(track) {
                    if eligibility.note_pre_resolved(&recording) {
                        checked = checked.saturating_add(1);
                        update_progress(&pr.progress, &payload.playlist_id, checked, total);
                    }
                    candidates.push(track_candidate(track, group, recording));
                    continue;
                }

                // Flush buffered checks if they could reach cap/room before dialing MusicBrainz.
                if eligibility.should_flush(max_actionable, true)
                    && let Err(outcome) = eligibility
                        .flush(&pr, &payload.playlist_id, &mut pending_writeback)
                        .await
                {
                    return outcome;
                }
                if eligibility.actionable >= max_actionable {
                    break;
                }

                // 1. Try cached ISRC lookup on this release group first.
                let mut resolved_recording = None;
                if let Some(isrc) = isrcs.get(&track.id) {
                    match pr
                        .resolver
                        .recording_on_group(isrc, &group, RequestPriority::BackgroundSync)
                        .await
                    {
                        Ok(Some(rec)) => resolved_recording = Some(rec),
                        Ok(None) => {}
                        Err(ProviderError::NotConfigured { .. }) => {
                            flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback)
                                .await;
                            wait_for_settings(&mut changes, &job).await;
                            return Outcome::Busy;
                        }
                        Err(error) => {
                            tracing::warn!(
                                playlist_id = %payload.playlist_id,
                                %error,
                                "playlist bulk song job: ISRC lookup failed; retrying later"
                            );
                            flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback)
                                .await;
                            return Outcome::Retry {
                                code: MUSICBRAINZ_UNAVAILABLE,
                                at: None,
                            };
                        }
                    }
                }

                // 2. Otherwise fall back to per-job-cached album tracklist + unique title match.
                if resolved_recording.is_none() {
                    if !album_cache.contains_key(&group) {
                        match pr
                            .catalog
                            .album_tracks_at(&group, RequestPriority::BackgroundSync)
                            .await
                        {
                            Ok(tracklist) => {
                                album_cache.insert(group.clone(), Some(tracklist.tracks));
                            }
                            Err(
                                CatalogError::NotFound
                                | CatalogError::Missing(_)
                                | CatalogError::Invalid(_),
                            ) => {
                                album_cache.insert(group.clone(), None);
                            }
                            Err(CatalogError::Unavailable(ProviderError::NotConfigured {
                                ..
                            })) => {
                                flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback)
                                    .await;
                                wait_for_settings(&mut changes, &job).await;
                                return Outcome::Busy;
                            }
                            Err(
                                error @ (CatalogError::Unavailable(_) | CatalogError::Internal(_)),
                            ) => {
                                tracing::warn!(
                                    playlist_id = %payload.playlist_id,
                                    %error,
                                    "playlist bulk song job: album tracklist lookup failed; retrying later"
                                );
                                flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback)
                                    .await;
                                return Outcome::Retry {
                                    code: MUSICBRAINZ_UNAVAILABLE,
                                    at: None,
                                };
                            }
                        }
                    }
                    if let Some(Some(album_tracks)) = album_cache.get(&group) {
                        resolved_recording =
                            unique_recording_on_tracks(album_tracks, &track.track_name);
                    }
                }

                if let Some(recording) = resolved_recording {
                    pending_writeback.push((track.id.clone(), group.clone(), recording.clone()));
                    if pending_writeback.len() >= WRITEBACK_FLUSH_EVERY {
                        flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback).await;
                    }
                    eligibility.queue_resolved(&recording);
                    if eligibility.should_flush(max_actionable, false)
                        && let Err(outcome) = eligibility
                            .flush(&pr, &payload.playlist_id, &mut pending_writeback)
                            .await
                    {
                        return outcome;
                    }
                    candidates.push(track_candidate(track, group, recording));
                } else {
                    unresolved = unresolved.saturating_add(1);
                }

                checked = checked.saturating_add(1);
                update_progress(&pr.progress, &payload.playlist_id, checked, total);
            }

            flush_writeback(&pr, &payload.playlist_id, &mut pending_writeback).await;

            match pr
                .file_track_candidates(
                    &caller,
                    &row,
                    &payload.idempotency_key,
                    candidates,
                    unresolved,
                    album_already_requested,
                )
                .await
            {
                Ok(_) => Outcome::Done,
                Err(PlaylistRequestError::Requests(RequestsError::Busy { .. })) => Outcome::Busy,
                Err(PlaylistRequestError::Requests(RequestsError::StorageFull { .. })) => {
                    Outcome::Fail { code: STORAGE_FULL }
                }
                Err(PlaylistRequestError::Requests(RequestsError::QuotaExceeded { .. })) => {
                    Outcome::Fail {
                        code: QUOTA_EXCEEDED,
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        playlist_id = %payload.playlist_id,
                        ?error,
                        "playlist bulk song job: filing failed"
                    );
                    Outcome::Fail {
                        code: TRACK_REQUEST_FAILED,
                    }
                }
            }
        })
    }
}

struct EligibilityTracker {
    states: HashMap<String, (RequestStatus, Option<String>)>,
    held: HashMap<String, Held>,
    checked: HashSet<String>,
    seen_eligible: HashSet<String>,
    pending: Vec<String>,
    actionable: usize,
}

impl EligibilityTracker {
    fn from_pre(pre: PreResolvedEligibility) -> Self {
        Self {
            states: pre.track_states,
            held: pre.held_tracks,
            checked: pre.checked_recordings,
            seen_eligible: HashSet::new(),
            pending: Vec::new(),
            actionable: 0,
        }
    }

    fn note_pre_resolved(&mut self, recording: &str) -> bool {
        let eligible = is_recording_eligible(recording, &self.held, &self.states);
        if eligible && self.seen_eligible.insert(recording.to_owned()) {
            self.actionable = self.actionable.saturating_add(1);
        }
        eligible
    }

    fn queue_resolved(&mut self, recording: &str) {
        if self.checked.insert(recording.to_owned()) {
            self.pending.push(recording.to_owned());
        } else if !self.pending.iter().any(|p| p == recording)
            && is_recording_eligible(recording, &self.held, &self.states)
            && self.seen_eligible.insert(recording.to_owned())
        {
            self.actionable = self.actionable.saturating_add(1);
        }
    }

    fn should_flush(&self, max_actionable: usize, only_at_cap: bool) -> bool {
        !self.pending.is_empty()
            && (self.actionable.saturating_add(self.pending.len()) >= max_actionable
                || (!only_at_cap && self.pending.len() >= ELIGIBILITY_FLUSH_EVERY))
    }

    async fn flush(
        &mut self,
        pr: &PlaylistRequests,
        playlist_id: &str,
        pending_writeback: &mut Vec<(String, String, String)>,
    ) -> Result<(), Outcome> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending);
        let result = match pr
            .requests
            .store
            .states_of(RequestKind::Track, &batch)
            .await
        {
            Ok(states) => held_for(&pr.requests.library, RequestKind::Track, &batch)
                .await
                .map(|held| (states, held))
                .map_err(|err| (err, "resolved held check failed")),
            Err(err) => Err((err, "resolved track state read failed")),
        };
        let (states, held) = match result {
            Ok(pair) => pair,
            Err((error, context)) => {
                flush_writeback(pr, playlist_id, pending_writeback).await;
                return Err(requests_outcome(playlist_id, error, context));
            }
        };
        self.states.extend(states);
        self.held.extend(held);
        for recording in batch {
            if is_recording_eligible(&recording, &self.held, &self.states)
                && self.seen_eligible.insert(recording)
            {
                self.actionable = self.actionable.saturating_add(1);
            }
        }
        Ok(())
    }
}

fn requests_outcome(playlist_id: &str, error: RequestsError, context: &str) -> Outcome {
    if matches!(error, RequestsError::Busy { .. }) {
        return Outcome::Busy;
    }
    tracing::warn!(playlist_id, ?error, "playlist bulk song job: {context}");
    Outcome::Fail {
        code: TRACK_REQUEST_FAILED,
    }
}

fn track_candidate(
    track: &PlaylistTrack,
    release_group_mbid: String,
    recording_mbid: String,
) -> TrackCandidate {
    TrackCandidate {
        recording_mbid,
        release_group_mbid,
        track_title: track.track_name.trim().to_owned(),
        album_name: track.album_name.trim().to_owned(),
        artist_name: first_artist(&track.artist_name),
        duration_seconds: track.duration.map(|seconds| seconds.round() as i64),
    }
}

fn is_active_or_cancelling(status: RequestStatus) -> bool {
    status.is_active() || status == RequestStatus::Cancelling
}

fn is_recording_eligible(
    recording: &str,
    held_tracks: &HashMap<String, Held>,
    track_states: &HashMap<String, (RequestStatus, Option<String>)>,
) -> bool {
    if held_tracks.get(recording).is_some_and(Held::complete) {
        return false;
    }
    !track_states.get(recording).is_some_and(|(status, _)| {
        is_active_or_cancelling(*status) || *status == RequestStatus::Rejected
    })
}

fn update_progress(progress: &TrackProgressMap, playlist_id: &str, resolved: u32, total: u32) {
    let mut map = progress
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.insert(playlist_id.to_owned(), TrackJobProgress { resolved, total });
}

async fn wait_for_settings(changes: &mut tokio::sync::watch::Receiver<i64>, job: &JobCtx) {
    tokio::select! {
        _ = changes.changed() => {}
        () = job.token().cancelled() => {}
        () = tokio::time::sleep(SETTINGS_RECHECK) => {}
    }
}
