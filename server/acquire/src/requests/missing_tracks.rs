//! "Get missing tracks" for many albums at once, from the Albums list's
//! Missing tracks filter (curators). Each album gets the download its own
//! button starts, asking only for its missing tracks: no upgrades of owned
//! tracks below the cutoff and no other versions. The albums run one at a
//! time on the durable job queue, since each reads its edition plan (a
//! MusicBrainz release on a cold cache), with live progress for the page
//! that pressed it. An album already downloading is skipped, and a refusal
//! for one album (no room, a plan that cannot be read) is its outcome while
//! the rest still go.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use droppedneedle_auth::Curator;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::events::{DownloadsChanged, Event};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, JobKind, JobQueue, KindSpec, Outcome, PAYLOAD_INVALID,
    State as JobState,
};
use droppedneedle_kernel::mount::{Routes, routes};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::error::RequestsError;
use super::ledger::validate_mbid;
use super::models::{EditionAcquireResponse, EditionAcquireStatus};
use super::service::RequestsService;
use super::state::RequestsState;

/// Durable job kind asking for many albums' missing tracks.
pub const KIND: JobKind = JobKind::new("requests.missing_tracks");

/// One run per press, never retried: an album asked for once is not asked
/// again by a retry. A 120 s lease, renewed after each album.
pub const SPEC: KindSpec = KindSpec::new(KIND)
    .max_attempts(1)
    .lease(Duration::from_secs(120))
    .run_timeout(Duration::from_secs(3600))
    .stop_grace(Duration::from_secs(15))
    .keep_done(Duration::from_secs(24 * 3600))
    .keep_failed(Duration::from_secs(7 * 24 * 3600));

/// Most albums one press asks for.
pub const MOST_ALBUMS: usize = 500;

/// Recent presses whose per-album outcomes stay in memory.
const TRACKED: usize = 32;

/// The run stopped: the presser is no longer a curator.
const NOT_CURATOR: &str = "NOT_CURATOR";
/// The run stopped on shutdown.
const CANCELLED: &str = "CANCELLED";
/// The run lost its lease.
const LEASE_LOST: &str = "LEASE_LOST";
/// What a stopped run says.
const STOPPED: &str = "Getting missing tracks stopped before every album was asked for. \
                       Press it again for the rest.";

/// One album to ask for: the library copy and its release group, as the
/// album list shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MissingTracksAlbum {
    /// The library copy's id.
    pub album_id: String,
    /// Its release group.
    pub release_group_mbid: String,
}

/// The albums one press asks for, 1 to 500.
#[derive(Debug, Deserialize, ToSchema)]
pub struct MissingTracksRequest {
    pub albums: Vec<MissingTracksAlbum>,
}

/// A press queued.
#[derive(Debug, Serialize, ToSchema)]
pub struct MissingTracksQueued {
    /// Read its progress at `GET /api/v3/requests/missing-tracks/{job_id}`.
    pub job_id: String,
    /// Albums it asks for, once each.
    pub albums: usize,
}

/// What one album's ask came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissingTracksStatus {
    /// A download for its missing tracks started, or waits for a source.
    Started,
    /// Another download of the album is still working.
    AlreadyInProgress,
    /// The library holds every track of its edition now.
    AlreadyComplete,
    /// It could not be asked for; `message` says why.
    Failed,
}

/// One album's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MissingTracksResult {
    pub album_id: String,
    pub status: MissingTracksStatus,
    /// Missing tracks asked for, when its plan was read.
    pub requested: Option<u32>,
    /// Why it could not be asked for, or what its ask said.
    pub message: Option<String>,
}

impl MissingTracksResult {
    fn of(
        album: &MissingTracksAlbum,
        answer: Result<EditionAcquireResponse, RequestsError>,
    ) -> Self {
        let album_id = album.album_id.clone();
        match answer {
            Ok(response) => Self {
                album_id,
                status: match response.status {
                    EditionAcquireStatus::Started => MissingTracksStatus::Started,
                    EditionAcquireStatus::AlreadyInProgress => {
                        MissingTracksStatus::AlreadyInProgress
                    }
                    EditionAcquireStatus::AlreadyComplete => MissingTracksStatus::AlreadyComplete,
                },
                requested: response.requested,
                message: None,
            },
            Err(error) => {
                tracing::warn!(album_id, ?error, "missing tracks not asked for");
                Self {
                    album_id,
                    status: MissingTracksStatus::Failed,
                    requested: None,
                    message: Some(said(&error)),
                }
            }
        }
    }
}

/// What a person may read of a refusal: its own words where it has them.
fn said(error: &RequestsError) -> String {
    match error {
        RequestsError::Forbidden { message }
        | RequestsError::InvalidInput { message }
        | RequestsError::Conflict { message }
        | RequestsError::QuotaExceeded { message, .. }
        | RequestsError::StorageFull { message, .. } => message.clone(),
        RequestsError::AlreadyInLibrary => "Already in your library.".to_owned(),
        RequestsError::NotFound => "This album is not in your library any more.".to_owned(),
        _ => "Couldn't ask for this album just now.".to_owned(),
    }
}

/// Where a press is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MissingTracksJobState {
    Queued,
    Running,
    Done,
    Failed,
}

impl From<JobState> for MissingTracksJobState {
    fn from(state: JobState) -> Self {
        match state {
            JobState::Queued => Self::Queued,
            JobState::Running => Self::Running,
            JobState::Done => Self::Done,
            JobState::Failed => Self::Failed,
        }
    }
}

/// A press's progress and each album's outcome so far.
#[derive(Debug, Serialize, ToSchema)]
pub struct MissingTracksProgress {
    pub job_id: String,
    pub state: MissingTracksJobState,
    /// Albums it asks for.
    pub total: usize,
    /// Albums asked for so far.
    pub processed: usize,
    /// Each album asked for so far, in order. Empty after a restart.
    pub results: Vec<MissingTracksResult>,
    /// Why it stopped, when it did.
    pub message: Option<String>,
}

/// The durable payload of one press.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingTracksPayload {
    /// Who pressed it.
    pub user_id: String,
    pub albums: Vec<MissingTracksAlbum>,
}

/// Each kept press's id and its albums' outcomes so far, oldest first.
type Kept = VecDeque<(i64, Vec<MissingTracksResult>)>;

/// The outcomes of recent presses, bounded, for the page that pressed.
#[derive(Clone, Default)]
pub struct MissingTracksTracker {
    jobs: Arc<Mutex<Kept>>,
}

impl MissingTracksTracker {
    fn with<T>(&self, read: impl FnOnce(&mut Kept) -> T) -> T {
        read(
            &mut self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Start keeping a press's outcomes; one kept already stays as it is.
    fn seed(&self, job_id: i64) {
        self.with(|jobs| {
            if jobs.iter().any(|(id, _)| *id == job_id) {
                return;
            }
            while jobs.len() >= TRACKED {
                jobs.pop_front();
            }
            jobs.push_back((job_id, Vec::new()));
        });
    }

    /// Keep one album's outcome; answers how many the press has now.
    fn record(&self, job_id: i64, result: MissingTracksResult) -> usize {
        self.with(|jobs| {
            jobs.iter_mut()
                .find(|(id, _)| *id == job_id)
                .map_or(0, |(_, results)| {
                    results.push(result);
                    results.len()
                })
        })
    }

    fn get(&self, job_id: i64) -> Option<Vec<MissingTracksResult>> {
        self.with(|jobs| {
            jobs.iter()
                .find(|(id, _)| *id == job_id)
                .map(|(_, results)| results.clone())
        })
    }
}

impl RequestsService {
    /// Ask for one album's missing tracks alone, as its own "Get missing
    /// tracks" would without upgrades or other versions.
    pub async fn fetch_missing_tracks(
        &self,
        curator: &Curator,
        album: &MissingTracksAlbum,
    ) -> MissingTracksResult {
        let answer = self
            .acquire_edition(
                curator,
                &album.release_group_mbid,
                Some(&album.album_id),
                false,
                false,
            )
            .await;
        MissingTracksResult::of(album, answer)
    }
}

/// The presser as a curator now, or none when they no longer are one.
async fn curator_now(requests: &RequestsState, user_id: &str) -> Option<Curator> {
    let user_id = user_id.to_owned();
    let principal: Result<_, DbError> = requests
        .library
        .db()
        .read("requests.missing_tracks.presser", move |conn| {
            Ok(droppedneedle_library::holdings::account(conn, &user_id)?)
        })
        .await;
    match principal {
        Ok(principal) => principal.and_then(|principal| Curator::try_from(principal).ok()),
        Err(error) => {
            tracing::warn!(?error, "missing tracks presser unreadable");
            None
        }
    }
}

/// The job queue's runner for presses.
#[derive(Clone)]
pub struct MissingTracksJobs {
    requests: RequestsState,
    tracker: MissingTracksTracker,
}

impl MissingTracksJobs {
    pub fn new(requests: RequestsState, tracker: MissingTracksTracker) -> Self {
        Self { requests, tracker }
    }
}

impl JobHandler for MissingTracksJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let (requests, tracker) = (self.requests.clone(), self.tracker.clone());
        Box::pin(async move {
            let Ok(payload) = job.payload::<MissingTracksPayload>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            let job_id = job.id();
            tracker.seed(job_id);
            let Some(curator) = curator_now(&requests, &payload.user_id).await else {
                return Outcome::Fail { code: NOT_CURATOR };
            };
            let (events, service) = (requests.events.clone(), RequestsService::new(&requests));
            for album in &payload.albums {
                let result = service.fetch_missing_tracks(&curator, album).await;
                let processed = tracker.record(job_id, result);
                events.publish(Event::DownloadsChanged(DownloadsChanged {
                    id: format!("missing-tracks:{job_id}:{processed}"),
                }));
                if job.token().is_cancelled() {
                    return Outcome::Fail { code: CANCELLED };
                }
                match job.heartbeat().await {
                    Ok(()) => {}
                    Err(JobError::LeaseLost) => return Outcome::Fail { code: LEASE_LOST },
                    Err(error) => {
                        tracing::warn!(job_id, %error, "missing tracks heartbeat failed");
                    }
                }
            }
            Outcome::Done
        })
    }
}

/// What the many-album routes read.
#[derive(Clone)]
pub struct MissingTracksRoutes {
    pub requests: RequestsState,
    pub queue: JobQueue,
    pub tracker: MissingTracksTracker,
}

impl MissingTracksRoutes {
    /// The job queue's runner for these presses.
    pub fn jobs(&self) -> MissingTracksJobs {
        MissingTracksJobs::new(self.requests.clone(), self.tracker.clone())
    }
}

/// The many-album "Get missing tracks" routes (curators).
pub fn routes() -> Routes<MissingTracksRoutes> {
    Routes::new()
        .curator(routes!(fetch_missing_tracks_handler))
        .curator(routes!(missing_tracks_progress_handler))
}

/// Ask for the missing tracks of up to 500 albums, each in a download of
/// its own that takes only its missing tracks, and answer `202 Accepted`
/// with the press to follow. An album named twice is asked for once.
/// `POST /api/v3/requests/missing-tracks`. Curator only.
#[utoipa::path(
    post,
    tag = "requests",
    path = "/api/v3/requests/missing-tracks",
    request_body = MissingTracksRequest,
    responses(
        (status = 202, body = MissingTracksQueued),
        (status = 400, description = "No albums, more than 500, or one not a MusicBrainz id"),
    )
)]
pub async fn fetch_missing_tracks_handler(
    State(state): State<MissingTracksRoutes>,
    curator: Curator,
    ValidJson(body): ValidJson<MissingTracksRequest>,
) -> Result<(StatusCode, Json<MissingTracksQueued>), ApiError> {
    let invalid = |message: String| ApiError::from(RequestsError::InvalidInput { message });
    if body.albums.is_empty() || body.albums.len() > MOST_ALBUMS {
        return Err(invalid(format!("Pick between 1 and {MOST_ALBUMS} albums.")));
    }
    let mut seen = HashSet::new();
    let mut albums = Vec::with_capacity(body.albums.len());
    for album in body.albums {
        if !seen.insert(album.album_id.clone()) {
            continue;
        }
        albums.push(MissingTracksAlbum {
            release_group_mbid: validate_mbid(&album.release_group_mbid)?,
            album_id: album.album_id,
        });
    }
    let count = albums.len();
    let payload = MissingTracksPayload {
        user_id: curator.user_id().to_owned(),
        albums,
    };
    let key = format!(
        "missing_tracks:{}:{}",
        payload.user_id,
        uuid::Uuid::new_v4().simple()
    );
    let queue = state.queue.clone();
    let job_id = state
        .requests
        .library
        .db()
        .write(
            Lane::Foreground,
            "requests.missing_tracks.enqueue",
            move |tx| {
                Ok(match queue.enqueue(tx, KIND, &key, &payload) {
                    Ok(enqueued) => Ok(enqueued.id),
                    Err(JobError::Db(error)) => return Err(error),
                    Err(other) => Err(other.to_string()),
                })
            },
        )
        .await
        .map_err(|error: DbError| RequestsError::internal(&error))?
        .map_err(|cause| RequestsError::internal(&cause))?;
    state.tracker.seed(job_id);
    state.queue.wake();
    Ok((
        StatusCode::ACCEPTED,
        Json(MissingTracksQueued {
            job_id: job_id.to_string(),
            albums: count,
        }),
    ))
}

/// A press's progress, for whoever pressed it or an admin.
/// `GET /api/v3/requests/missing-tracks/{job_id}`. Curator only.
#[utoipa::path(
    get,
    tag = "requests",
    path = "/api/v3/requests/missing-tracks/{job_id}",
    params(("job_id" = String, Path, description = "The press, from its POST")),
    responses(
        (status = 200, body = MissingTracksProgress),
        (status = 404, description = "No such press of yours"),
    )
)]
pub async fn missing_tracks_progress_handler(
    State(state): State<MissingTracksRoutes>,
    curator: Curator,
    Path(job_id): Path<String>,
) -> Result<Json<MissingTracksProgress>, ApiError> {
    let gone = || ApiError::from(RequestsError::NotFound);
    let id: i64 = job_id.parse().map_err(|_| gone())?;
    let Some((status, payload)) = state
        .queue
        .get_of_kind(KIND, id)
        .await
        .map_err(|error| ApiError::from(RequestsError::internal(&error)))?
    else {
        return Err(gone());
    };
    let payload: MissingTracksPayload = serde_json::from_str(&payload).map_err(|_| gone())?;
    if !curator.is_admin() && payload.user_id != curator.user_id() {
        return Err(gone());
    }
    let state_now = MissingTracksJobState::from(status.state);
    let results = state.tracker.get(id).unwrap_or_default();
    let total = payload.albums.len();
    let processed = if state_now == MissingTracksJobState::Done {
        total
    } else {
        results.len()
    };
    Ok(Json(MissingTracksProgress {
        job_id,
        state: state_now,
        total,
        processed,
        results,
        message: (state_now == MissingTracksJobState::Failed).then(|| STOPPED.to_owned()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(album_id: &str) -> MissingTracksResult {
        MissingTracksResult {
            album_id: album_id.to_owned(),
            status: MissingTracksStatus::Started,
            requested: Some(1),
            message: None,
        }
    }

    #[test]
    fn the_tracker_keeps_recent_presses_and_a_late_seed_keeps_outcomes() {
        let tracker = MissingTracksTracker::default();
        tracker.seed(7);
        assert_eq!(tracker.record(7, result("al1")), 1);
        tracker.seed(7);
        assert_eq!(tracker.get(7), Some(vec![result("al1")]));
        for id in 100..100 + TRACKED as i64 {
            tracker.seed(id);
        }
        assert_eq!(tracker.get(7), None, "the oldest press goes first");
        assert_eq!(tracker.record(7, result("al2")), 0);
    }
}
