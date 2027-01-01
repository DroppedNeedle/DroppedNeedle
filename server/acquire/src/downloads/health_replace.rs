//! Targeted Audio Health replacement: one-click and grouped album searches
//! for damaged tracks, a live status overlay for active replacements, and
//! surgical per-track cancellation. All resolution is local SQLite; the
//! download itself rides the existing edition/album/Pinned task pipeline.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::Admin;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_library::audio_health::{
    AudioHealth, AudioHealthError, ReplaceBlockReason, ResolvedReplaceTarget,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::journal::Journal;
use super::plan::{HealthReplacePlan, HealthReplaceTarget, PlannedAlbum, TaskPlan};
use super::queue::SETTINGS_UNREADABLE;
use super::sql;
use super::store::{NarrowHealthReplaceOutcome, StoreError};
use super::worker::DownloadWorker;
use crate::dispatch::{
    DispatchError, DispatchOrigin, DispatchOutcome, DispatchRequest, DispatchTarget,
    DownloadDispatch,
};
use crate::search_jobs::{SearchJobError, SearchJobs};

/// Most unique track ids one replacement request may ask for.
const MAX_REPLACE_TRACKS: usize = 100;

/// Audio Health replacement routes over the live download pipeline.
#[derive(Clone)]
pub struct HealthReplaceService {
    audio_health: AudioHealth,
    journal: Arc<Journal>,
    dispatch: Arc<DownloadDispatch>,
    worker: Arc<DownloadWorker>,
    search_jobs: Arc<SearchJobs>,
}

impl HealthReplaceService {
    /// Build the service over the download journal, dispatch, worker and
    /// manual search jobs.
    pub fn new(
        journal: Arc<Journal>,
        dispatch: Arc<DownloadDispatch>,
        worker: Arc<DownloadWorker>,
        search_jobs: Arc<SearchJobs>,
    ) -> Self {
        let audio_health = AudioHealth::new(journal.db().db().clone());
        Self {
            audio_health,
            journal,
            dispatch,
            worker,
            search_jobs,
        }
    }

    /// Build the service from the wired acquisition bundle.
    pub fn from_setup(setup: &crate::wiring::AcquireSetup) -> Self {
        Self::new(
            setup.journal.clone(),
            setup.dispatch.clone(),
            setup.worker.clone(),
            setup.search_jobs.clone(),
        )
    }
}

/// Request body for starting replacements.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct AudioHealthReplaceRequest {
    pub track_ids: Vec<String>,
}

/// Live stage of an active Audio Health replacement task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioHealthReplaceStage {
    Queued,
    Searching,
    AwaitingReview,
    Downloading,
    Importing,
}

/// One active replacement targeting a track.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActiveHealthReplacement {
    pub task_id: String,
    pub album_id: String,
    pub status: String,
    pub stage: AudioHealthReplaceStage,
    pub search_job_id: Option<String>,
    pub grouped_track_count: usize,
    pub is_health_replace: bool,
}

/// One active album task covering a library album.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ActiveAlbumReplacement {
    pub task_id: String,
    pub status: String,
    pub stage: AudioHealthReplaceStage,
    pub is_health_replace: bool,
    pub target_track_ids: Vec<String>,
}

/// Active replacement overlay for Audio Health.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AudioHealthReplacementsResponse {
    pub download_source_available: bool,
    pub by_track: BTreeMap<String, ActiveHealthReplacement>,
    pub by_album: BTreeMap<String, ActiveAlbumReplacement>,
}

/// One replacement search started by the request.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StartedHealthReplacement {
    pub task_id: String,
    pub album_id: String,
    pub track_ids: Vec<String>,
    pub status: String,
}

/// Tracks the replacement request skipped, by reason.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct SkippedHealthReplacements {
    pub unmatched_album: usize,
    pub missing_edition: usize,
    pub unplaced_track: usize,
    pub already_active: usize,
    pub not_found: usize,
}

/// Result of starting replacements.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AudioHealthReplaceResponse {
    pub started: Vec<StartedHealthReplacement>,
    pub skipped: SkippedHealthReplacements,
    pub active_task_ids_by_track: BTreeMap<String, String>,
}

/// What surgical cancellation did to the replacement task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CancelHealthReplacementAction {
    Narrowed,
    Cancelled,
}

/// Result of cancelling one replacement target.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CancelHealthReplacementResponse {
    pub action: CancelHealthReplacementAction,
    pub task_id: String,
    pub remaining_tracks: usize,
}

fn store_error(error: StoreError) -> ApiError {
    match error {
        StoreError::Db(DbError::Busy { .. } | DbError::LaneClosed) => {
            ApiError::unavailable(Unavailable::ServerBusy, error)
        }
        other => ApiError::internal(other),
    }
}

fn audio_health_error(error: AudioHealthError) -> ApiError {
    match error {
        AudioHealthError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        AudioHealthError::NotFound => ApiError::not_found(),
        AudioHealthError::Failed(cause) => ApiError::internal(cause),
    }
}

fn dispatch_error(error: DispatchError) -> ApiError {
    match error {
        DispatchError::Busy { operation } => ApiError::unavailable(
            Unavailable::ServerBusy,
            format_args!("database busy: {operation}"),
        ),
        DispatchError::Failed(cause) => ApiError::internal(cause),
    }
}

async fn active_task_overlays(
    service: &HealthReplaceService,
) -> Result<Vec<sql::ActiveTaskOverlayRow>, ApiError> {
    service
        .journal
        .read("downloads.audio_health_replacements", |store| {
            let mut stmt = store
                .conn()
                .prepare_cached(sql::ACTIVE_TASKS_OVERLAY.text())?;
            let rows = stmt
                .query_map([], sql::ActiveTaskOverlayRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .map_err(store_error)
}

fn decode_plan(row: &sql::ActiveTaskOverlayRow) -> TaskPlan {
    TaskPlan::decode(&row.plan_json).unwrap_or_else(|error| {
        tracing::warn!(task_id = %row.id, %error, "active task plan does not decode");
        TaskPlan::default()
    })
}

fn stage_for(
    row: &sql::ActiveTaskOverlayRow,
    service: &HealthReplaceService,
) -> AudioHealthReplaceStage {
    match row.status.as_str() {
        "processing" => AudioHealthReplaceStage::Importing,
        "downloading" => AudioHealthReplaceStage::Downloading,
        "queued" if row.search_job_id.is_some() && row.candidate_index.is_none() => {
            AudioHealthReplaceStage::AwaitingReview
        }
        "queued" if service.worker.is_review_running(&row.id) => AudioHealthReplaceStage::Searching,
        _ => AudioHealthReplaceStage::Queued,
    }
}

fn dedupe_track_ids(track_ids: &[String]) -> Vec<String> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for id in track_ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            unique.push(trimmed.to_owned());
        }
    }
    unique
}

/// Active Audio Health replacements and album overlays.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/management/audio-health/replacements",
    responses(
        (status = 200, description = "Active replacement overlay", body = AudioHealthReplacementsResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn get_audio_health_replacements(
    State(service): State<HealthReplaceService>,
    _admin: Admin,
) -> Result<Json<AudioHealthReplacementsResponse>, ApiError> {
    let download_source_available = service.worker.readiness().can_acquire();
    let rows = active_task_overlays(&service).await?;
    let mut groups_to_resolve: Vec<String> = Vec::new();
    let mut plans: HashMap<String, TaskPlan> = HashMap::new();
    for row in &rows {
        let plan = decode_plan(row);
        if row.download_type == "album"
            && plan.planned_album.is_none()
            && !row.release_group_mbid.trim().is_empty()
        {
            let group = row.release_group_mbid.trim().to_ascii_lowercase();
            if !groups_to_resolve.contains(&group) {
                groups_to_resolve.push(group);
            }
        }
        plans.insert(row.id.clone(), plan);
    }
    let group_albums = if groups_to_resolve.is_empty() {
        BTreeMap::new()
    } else {
        service
            .audio_health
            .album_ids_by_groups(&groups_to_resolve)
            .await
            .map_err(audio_health_error)?
    };
    let mut by_track = BTreeMap::new();
    let mut by_album = BTreeMap::new();
    for row in &rows {
        let plan = plans.get(&row.id).cloned().unwrap_or_default();
        let stage = stage_for(row, &service);
        let target_track_ids: Vec<String> = plan
            .health_replace
            .as_ref()
            .map(|health| {
                health
                    .targets
                    .iter()
                    .map(|target| target.local_track_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let is_health_replace = plan.is_health_replace();
        if let Some(health) = plan.health_replace.as_ref() {
            for target in &health.targets {
                by_track.insert(
                    target.local_track_id.clone(),
                    ActiveHealthReplacement {
                        task_id: row.id.clone(),
                        album_id: plan
                            .planned_album
                            .as_ref()
                            .map(|planned| planned.album_id.clone())
                            .unwrap_or_default(),
                        status: row.status.clone(),
                        stage,
                        search_job_id: row.search_job_id.clone(),
                        grouped_track_count: health.targets.len(),
                        is_health_replace: true,
                    },
                );
            }
        }
        if row.download_type == "album" {
            let album_ids: Vec<String> = if let Some(planned) = &plan.planned_album {
                vec![planned.album_id.clone()]
            } else if !row.release_group_mbid.trim().is_empty() {
                group_albums
                    .get(&row.release_group_mbid.trim().to_ascii_lowercase())
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            for album_id in album_ids {
                by_album.insert(
                    album_id,
                    ActiveAlbumReplacement {
                        task_id: row.id.clone(),
                        status: row.status.clone(),
                        stage,
                        is_health_replace,
                        target_track_ids: target_track_ids.clone(),
                    },
                );
            }
        }
    }
    Ok(Json(AudioHealthReplacementsResponse {
        download_source_available,
        by_track,
        by_album,
    }))
}

/// Start targeted replacement searches for one or more Audio Health tracks.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/management/audio-health/replace",
    request_body = AudioHealthReplaceRequest,
    responses(
        (status = 200, description = "Replacement searches started", body = AudioHealthReplaceResponse),
        (status = 400, description = "Invalid track id list"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "Settings unreadable or no download source configured"),
    )
)]
pub async fn replace_audio_health_tracks(
    State(service): State<HealthReplaceService>,
    admin: Admin,
    ValidJson(body): ValidJson<AudioHealthReplaceRequest>,
) -> Result<Json<AudioHealthReplaceResponse>, ApiError> {
    let unique_ids = dedupe_track_ids(&body.track_ids);
    if unique_ids.is_empty() || unique_ids.len() > MAX_REPLACE_TRACKS {
        return Err(ApiError::invalid_input(
            "Provide between 1 and 100 track ids.",
        ));
    }
    if !service.worker.settings_readable() {
        return Err(ApiError::conflict(SETTINGS_UNREADABLE));
    }
    if !service.worker.readiness().can_acquire() {
        return Err(ApiError::conflict(
            "No download source is configured. Turn on Soulseek, Usenet, Deemix, or a plugin source in Settings, Sources.",
        ));
    }
    let resolved = service
        .audio_health
        .resolve_replace_targets(&unique_ids)
        .await
        .map_err(audio_health_error)?;
    let mut resolved_by_id: HashMap<String, ResolvedReplaceTarget> = resolved
        .into_iter()
        .map(|target| (target.track_id.clone(), target))
        .collect();
    let mut skipped = SkippedHealthReplacements::default();
    let mut eligible: Vec<ResolvedReplaceTarget> = Vec::new();
    for track_id in &unique_ids {
        let Some(target) = resolved_by_id.remove(track_id) else {
            skipped.not_found += 1;
            continue;
        };
        if target.availability != "indexed" {
            skipped.not_found += 1;
            continue;
        }
        match target.block_reason {
            Some(ReplaceBlockReason::UnmatchedAlbum) => {
                skipped.unmatched_album += 1;
                continue;
            }
            Some(ReplaceBlockReason::MissingEdition) => {
                skipped.missing_edition += 1;
                continue;
            }
            Some(ReplaceBlockReason::UnplacedTrack) => {
                skipped.unplaced_track += 1;
                continue;
            }
            None => {}
        }
        if target.release_group_mbid.is_none()
            || target.release_mbid.is_none()
            || target.disc.is_none()
            || target.track.is_none()
        {
            skipped.unplaced_track += 1;
            continue;
        }
        eligible.push(target);
    }
    let rows = active_task_overlays(&service).await?;
    let mut active_album_by_group: HashMap<String, String> = HashMap::new();
    let mut active_track_by_recording: HashMap<String, String> = HashMap::new();
    for row in &rows {
        if row.download_type == "album" {
            let group = row.release_group_mbid.trim().to_ascii_lowercase();
            if !group.is_empty() {
                active_album_by_group
                    .entry(group)
                    .or_insert_with(|| row.id.clone());
            }
        } else if row.download_type == "track"
            && let Some(recording) = row
                .recording_mbid
                .as_deref()
                .map(str::trim)
                .filter(|recording| !recording.is_empty())
        {
            active_track_by_recording
                .entry(recording.to_ascii_lowercase())
                .or_insert_with(|| row.id.clone());
        }
    }
    let mut skipped_active_tasks: BTreeMap<String, String> = BTreeMap::new();
    let mut by_album: BTreeMap<String, Vec<ResolvedReplaceTarget>> = BTreeMap::new();
    for target in eligible {
        let group = target
            .release_group_mbid
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let recording = target
            .recording_mbid
            .as_deref()
            .map(str::trim)
            .filter(|recording| !recording.is_empty())
            .map(str::to_ascii_lowercase);
        let active_task_id = active_album_by_group
            .get(&group)
            .or_else(|| {
                recording
                    .as_deref()
                    .and_then(|recording| active_track_by_recording.get(recording))
            })
            .cloned();
        if let Some(task_id) = active_task_id {
            skipped.already_active += 1;
            skipped_active_tasks.insert(target.track_id.clone(), task_id);
        } else {
            by_album
                .entry(target.album_id.clone())
                .or_default()
                .push(target);
        }
    }
    let mut started = Vec::new();
    let mut active_task_ids_by_track = skipped_active_tasks;
    for (album_id, targets) in by_album {
        let Some(first) = targets.first() else {
            continue;
        };
        let Some(release_group_mbid) = first
            .release_group_mbid
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
        else {
            continue;
        };
        let Some(release_mbid) = first
            .release_mbid
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
        else {
            continue;
        };
        let mut wanted: Vec<(u32, u32)> = targets
            .iter()
            .filter_map(|target| Some((target.disc?, target.track?)))
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        let health_targets: Vec<HealthReplaceTarget> = targets
            .iter()
            .filter_map(|target| {
                Some(HealthReplaceTarget {
                    local_track_id: target.track_id.clone(),
                    disc: target.disc?,
                    track: target.track?,
                    release_track_mbid: target.release_track_mbid.clone(),
                    recording_mbid: target.recording_mbid.clone(),
                })
            })
            .collect();
        let track_ids: Vec<String> = targets
            .iter()
            .map(|target| target.track_id.clone())
            .collect();
        let request = DispatchRequest {
            user_id: admin.user_id().to_owned(),
            target: DispatchTarget::Album { release_group_mbid },
            artist_name: first.artist_name.clone(),
            title: first.album_title.clone(),
            origin: DispatchOrigin::Edition,
            release_mbid: Some(release_mbid.clone()),
            wanted,
            planned_album: Some(PlannedAlbum {
                album_id: album_id.clone(),
                release_mbid,
                replace: Vec::new(),
            }),
            idempotency_key: None,
            health_replace: Some(HealthReplacePlan {
                targets: health_targets,
            }),
        };
        match service.dispatch.dispatch(&request).await {
            Ok(DispatchOutcome::Dispatched { task_id }) => {
                started.push(StartedHealthReplacement {
                    task_id,
                    album_id,
                    track_ids,
                    status: "queued".to_owned(),
                });
                service.worker.wake();
            }
            Ok(DispatchOutcome::Active { task_id }) => {
                skipped.already_active += track_ids.len();
                for track_id in track_ids {
                    active_task_ids_by_track.insert(track_id, task_id.clone());
                }
            }
            Err(error) => return Err(dispatch_error(error)),
        }
    }
    Ok(Json(AudioHealthReplaceResponse {
        started,
        skipped,
        active_task_ids_by_track,
    }))
}

/// Surgically cancel one track's Audio Health replacement.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/management/audio-health/replacements/{track_id}",
    params(("track_id" = String, Path, description = "Library track id")),
    responses(
        (status = 200, description = "Replacement target cancelled", body = CancelHealthReplacementResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "No active replacement targets the track"),
        (status = 409, description = "Replacement is already importing"),
    )
)]
pub async fn cancel_audio_health_replacement(
    State(service): State<HealthReplaceService>,
    admin: Admin,
    Path(track_id): Path<String>,
) -> Result<Json<CancelHealthReplacementResponse>, ApiError> {
    let now = service.journal.db().now_unix_f64();
    let outcome = service
        .journal
        .run_foreground("downloads.audio_health_replace_cancel", move |store| {
            store.narrow_health_replace_target(&track_id, now)
        })
        .await
        .map_err(store_error)?;
    match outcome {
        NarrowHealthReplaceOutcome::NotFound => Err(ApiError::not_found()),
        NarrowHealthReplaceOutcome::Importing => Err(ApiError::conflict(
            "Replacement is already importing and can no longer be cancelled.",
        )),
        NarrowHealthReplaceOutcome::TaskCancelled {
            task_id,
            search_job_id,
        } => {
            if let Some(job_id) = search_job_id {
                match service.search_jobs.cancel(admin.principal(), &job_id).await {
                    Ok(_) | Err(SearchJobError::Conflict(_) | SearchJobError::NotFound) => {}
                    Err(error) => {
                        tracing::warn!(
                            task_id = %task_id,
                            job_id = %job_id,
                            error = ?error,
                            "audio health replacement search job cancel failed"
                        );
                    }
                }
            }
            service.worker.wake();
            Ok(Json(CancelHealthReplacementResponse {
                action: CancelHealthReplacementAction::Cancelled,
                task_id,
                remaining_tracks: 0,
            }))
        }
        NarrowHealthReplaceOutcome::Narrowed {
            task_id,
            remaining_tracks,
        } => Ok(Json(CancelHealthReplacementResponse {
            action: CancelHealthReplacementAction::Narrowed,
            task_id,
            remaining_tracks,
        })),
    }
}

/// Admin Audio Health replacement routes.
pub fn health_replace_routes() -> Routes<HealthReplaceService> {
    Routes::new()
        .admin(routes!(get_audio_health_replacements))
        .admin(routes!(replace_audio_health_tracks))
        .admin(routes!(cancel_audio_health_replacement))
}
