//! Manual album searches: a person searches every download source for one
//! album, looks over the candidates, and picks the one to download.
//!
//! Starting a search records a job and runs it in the background. Every
//! source turned on is asked at once; each ranks its own results the way
//! the automatic path does (Soulseek folders against the chosen edition's
//! tracklist), and one source failing only drops its group. The job then
//! holds the ranked list. Picking one queues a download linked to it: the
//! worker fetches exactly that candidate first and falls back to the
//! normal search on failover. A candidate outside the download settings
//! is picked only with a confirm; confirming one outside the quality band
//! keeps the files of that first attempt whatever their quality, never
//! those of a failover. "None of these" puts the album on the
//! wanted watchlist instead; cancel just closes the job. Each change is
//! announced to the owner as `search_job_updated` on the event stream.
//!
//! The automatic downloader uses the same jobs when it looks before it
//! grabs ([`review`]): a download parked on a job waits for a pick, which
//! resumes that download instead of starting another.
//!
//! A job belongs to the person who started it. They and any admin may view,
//! pick, dismiss or cancel it; a pick keeps the download owned by its
//! requester and checks their storage quota.

pub mod candidates;
pub mod review;
pub(crate) mod sql;
pub mod store;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use self::candidates::{Candidate, CandidateNoteCode, CandidateRefusal, Pin};
use self::store::{JobPayload, JobRow, JobStatus, JobStore, NewJob, PickRefusal, PickedTask};
use super::dispatch::DispatchOrigin;
use super::downloads::journal::Journal;
use super::downloads::queue_rows::Viewer;
use super::downloads::source_tag::SourceTag;
use super::downloads::sources::{DownloadSource, SourceError};
use super::downloads::store::{NewTask, TaskDetails, TaskRow};
use super::edition::EditionMode;
use super::reason::Reason;
use super::requests::error::RequestsError;
use super::requests::ledger::{WantedWatch, WatchKind, WatchState};
use super::requests::quota::QuotaLedger;
use super::requests::service::add_held_albums;
use super::requests::sqlite::WantedStore;
use super::target::{SearchTarget, Targets};
use crate::downloads::worker::DownloadWorker;
use droppedneedle_auth::Principal;
use droppedneedle_kernel::events::{EventHub, SearchJobUpdated, UserNotice, new_event_id};
use droppedneedle_providers::RequestPriority;

/// How long one source may take to answer a manual search.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(150);

/// Why a search came back empty or could not run: a stable code, what
/// happened and what to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchReason {
    /// No source is turned on.
    NoSources,
    /// One or more sources failed to answer and no copy was found.
    SourcesFailed,
    /// The server restarted while the search ran.
    Interrupted,
    /// The search ran and no source had the album.
    NothingFound,
    /// The job's candidate list is from an older version and cannot be
    /// picked from.
    Expired,
}

impl SearchReason {
    /// Stable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoSources => "no_sources",
            Self::SourcesFailed => "sources_failed",
            Self::Interrupted => "interrupted",
            Self::NothingFound => "nothing_found",
            Self::Expired => "expired",
        }
    }

    /// The reason for a stored code.
    pub fn from_code(code: &str) -> Option<Self> {
        [
            Self::NoSources,
            Self::SourcesFailed,
            Self::Interrupted,
            Self::NothingFound,
            Self::Expired,
        ]
        .into_iter()
        .find(|reason| reason.code() == code)
    }

    /// What happened, in one sentence.
    pub fn text(self) -> &'static str {
        match self {
            Self::NoSources => "No download source is turned on.",
            Self::SourcesFailed => "No copy found, and not every download source answered.",
            Self::Interrupted => "The search stopped because DroppedNeedle restarted.",
            Self::NothingFound => "No source has this album right now.",
            Self::Expired => "This search is from an older version of DroppedNeedle.",
        }
    }

    /// What the person can do about it.
    pub fn action(self) -> &'static str {
        match self {
            Self::NoSources => {
                "Turn on slskd, SABnzbd, NZBGet, Deemix or a plugin source in Settings, Sources."
            }
            Self::SourcesFailed => {
                "Check that your download clients and indexers are running, then search again."
            }
            Self::Interrupted | Self::Expired => "Search again.",
            Self::NothingFound => {
                "Try again later, or choose \"None of these\" to have DroppedNeedle keep watching for it."
            }
        }
    }
}

/// Why a search action was refused.
#[derive(Debug)]
pub enum SearchJobError {
    /// No such job.
    NotFound,
    /// Someone else's job.
    Forbidden,
    /// The input was wrong; the text says how.
    Invalid(String),
    /// The job or the album is in a state that refuses this; the text
    /// says why and what to do.
    Conflict(String),
    /// The candidate is outside the download settings and the pick did
    /// not confirm that; carries the reason the page shows first.
    PolicyBreak(CandidateRefusal),
    /// A request rule refused it (storage limit).
    Refused(RequestsError),
    /// Our side failed.
    Internal(String),
}

/// What a person asked to search for.
#[derive(Debug, Clone)]
pub struct AlbumSearch {
    pub artist_name: String,
    pub album_title: String,
    pub year: Option<i32>,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
}

/// What starting a search did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    /// The search runs as this job.
    Searching(String),
    /// The server already holds the album; nothing was searched, and it is
    /// in the caller's library (or waits for an admin) now.
    AlreadyInLibrary(droppedneedle_catalog::local::models::LibraryPlace),
}

/// One job as its owner sees it.
#[derive(Debug, Clone)]
pub struct JobView {
    pub row: JobRow,
    /// `None` when the stored list could not be read (an older job).
    pub payload: Option<JobPayload>,
    /// The download a pick started, if any.
    pub task_id: Option<String>,
}

impl JobView {
    /// Whether this search job is explicitly pinned to a release MBID.
    pub fn edition_pinned(&self) -> bool {
        self.payload
            .as_ref()
            .is_some_and(JobPayload::edition_pinned)
    }

    /// Why the job sits where it does, when that needs explaining.
    pub fn reason(&self) -> Option<SearchReason> {
        if let Some(code) = self.row.error_message.as_deref() {
            return SearchReason::from_code(code);
        }
        match (&self.payload, self.row.status) {
            (None, JobStatus::Completed) => Some(SearchReason::Expired),
            (Some(payload), JobStatus::Completed) if payload.candidates.is_empty() => {
                Some(SearchReason::NothingFound)
            }
            _ => None,
        }
    }
}

/// Manual album searches.
pub struct SearchJobs {
    store: JobStore,
    worker: Arc<DownloadWorker>,
    targets: Arc<Targets>,
    quota: Arc<QuotaLedger>,
    wanted: WantedStore,
    events: EventHub,
    /// Searches running in this process, to cancel them and to tell an
    /// interrupted job from a running one.
    running: Mutex<HashMap<String, tokio::task::AbortHandle>>,
}

impl SearchJobs {
    /// Searches over the download worker's live sources.
    pub fn new(
        store: JobStore,
        worker: Arc<DownloadWorker>,
        targets: Arc<Targets>,
        quota: Arc<QuotaLedger>,
        events: EventHub,
    ) -> Self {
        let wanted = WantedStore::new(store.db().clone());
        Self {
            store,
            worker,
            targets,
            quota,
            wanted,
            events,
            running: Mutex::new(HashMap::new()),
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, tokio::task::AbortHandle>> {
        match self.running.lock() {
            Ok(running) => running,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn announce(&self, user_id: &str, job_id: &str, status: JobStatus, candidate_count: usize) {
        self.events.notify(
            user_id,
            UserNotice::SearchJobUpdated(SearchJobUpdated {
                event_id: new_event_id(),
                job_id: job_id.to_owned(),
                status: status.as_str().to_owned(),
                candidate_count,
            }),
        );
    }

    /// Start a search. An album the library already holds is not searched
    /// for (the answer is `already_in_library`).
    pub async fn start(
        self: &Arc<Self>,
        principal: &Principal,
        ask: AlbumSearch,
    ) -> Result<StartOutcome, SearchJobError> {
        let artist_name = ask.artist_name.trim().to_owned();
        let album_title = ask.album_title.trim().to_owned();
        if artist_name.is_empty() || album_title.is_empty() {
            return Err(SearchJobError::Invalid(
                "Give the artist and the album title to search for.".to_owned(),
            ));
        }
        let release_group_mbid = ask
            .release_group_mbid
            .as_deref()
            .and_then(droppedneedle_kernel::text::normalize_mbid);
        // The held door: an album the server holds whole joins the
        // searcher's library and nothing is searched, with or without a
        // source to search.
        if let Some(group) = release_group_mbid.as_deref() {
            let held = add_held_albums(self.store.db(), principal, &[group.to_ascii_lowercase()])
                .await
                .map_err(|error| SearchJobError::Internal(format!("{error:?}")))?;
            if let Some(place) = held.into_values().next() {
                return Ok(StartOutcome::AlreadyInLibrary(place));
            }
        }
        if !self.worker.settings_readable() {
            return Err(SearchJobError::Conflict(
                crate::downloads::queue::SETTINGS_UNREADABLE.to_owned(),
            ));
        }
        if !self.worker.readiness().can_acquire() {
            let reason = SearchReason::NoSources;
            return Err(SearchJobError::Conflict(format!(
                "{} {}",
                reason.text(),
                reason.action()
            )));
        }
        let job = NewJob {
            id: uuid::Uuid::new_v4().simple().to_string(),
            user_id: principal.user_id().to_owned(),
            artist_name,
            album_title,
            year: ask.year,
            release_group_mbid,
            release_mbid: ask
                .release_mbid
                .as_deref()
                .and_then(droppedneedle_kernel::text::normalize_mbid),
        };
        self.store
            .insert(job.clone())
            .await
            .map_err(SearchJobError::Internal)?;
        let job_id = job.id.clone();
        {
            // Registered under the lock, so the run's own removal at the
            // end always finds it.
            let mut running = self.running();
            let handle = tokio::spawn(Arc::clone(self).run(job));
            running.insert(job_id.clone(), handle.abort_handle());
        }
        self.announce(principal.user_id(), &job_id, JobStatus::Searching, 0);
        Ok(StartOutcome::Searching(job_id))
    }

    /// Ask every source, store the ranked candidates, announce.
    async fn run(self: Arc<Self>, job: NewJob) {
        // With no edition asked for, folders are ranked against the album
        // page's edition in AnyOfGroup mode, which a pick then only prefers.
        let (mut release_mbid, edition_mode) = match job.release_mbid.clone() {
            Some(release) => (Some(release), EditionMode::Pinned),
            None => {
                let preferred = match job.release_group_mbid.as_deref() {
                    Some(group) => {
                        // A person is waiting on the search.
                        self.targets
                            .preferred_edition(group, RequestPriority::UserInitiated)
                            .await
                    }
                    None => None,
                };
                (preferred, EditionMode::AnyOfGroup)
            }
        };
        let (tracklist, barcode) = match release_mbid.as_deref() {
            Some(release) => self.targets.edition_tracklist(release).await,
            None => (Vec::new(), None),
        };
        let target = SearchTarget {
            artist: job.artist_name.clone(),
            album_title: job.album_title.clone(),
            release_group_mbid: job.release_group_mbid.clone().unwrap_or_default(),
            year: job.year,
            tracklist,
            barcode,
            wanted: Vec::new(),
            track: None,
            edition_mode,
            tracklist_unread: false,
            is_upgrade: false,
            held_tier: None,
        };
        let policy_revision = self.worker.policy_revision();
        let sources = self.worker.sources_now();
        let (mut candidates, failed, _) = search_sources(&sources, &target, &job.id).await;
        let mut tracks_total = (!target.tracklist.is_empty()).then_some(target.tracklist.len());
        if edition_mode == EditionMode::AnyOfGroup
            && let Some(group) = job.release_group_mbid.as_deref()
            && let Some(fit) = review::fit_other_edition(
                &self.targets,
                group,
                edition_mode,
                |release| {
                    release_mbid
                        .as_deref()
                        .is_some_and(|tried| tried.eq_ignore_ascii_case(release))
                },
                RequestPriority::UserInitiated,
                &mut candidates,
            )
            .await
        {
            release_mbid = Some(fit.release_mbid);
            tracks_total = Some(fit.tracks);
        }
        let count = candidates.len();
        let (status, reason) = if count == 0 && failed > 0 {
            (JobStatus::Failed, Some(SearchReason::SourcesFailed.code()))
        } else {
            (JobStatus::Completed, None)
        };
        let payload = JobPayload {
            release_mbid,
            release_preferred: edition_mode == EditionMode::AnyOfGroup,
            edition_mode: Some(edition_mode),
            tracks_total,
            policy_revision: Some(policy_revision),
            candidates,
        };
        match self.store.finish(&job.id, status, payload, reason).await {
            Ok(true) => self.announce(&job.user_id, &job.id, status, count),
            // Cancelled while it ran: leave it cancelled.
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(job_id = %job.id, %error, "manual search result could not be stored");
            }
        }
        self.running().remove(&job.id);
    }

    /// Load a job the principal may act on: their own, or any as an admin,
    /// who reviews another user's parked download for them.
    async fn owned(&self, principal: &Principal, job_id: &str) -> Result<JobRow, SearchJobError> {
        let row = self
            .store
            .get(job_id)
            .await
            .map_err(SearchJobError::Internal)?
            .ok_or(SearchJobError::NotFound)?;
        if row.user_id != principal.user_id() && !principal.is_admin() {
            return Err(SearchJobError::Forbidden);
        }
        Ok(row)
    }

    /// One job, with its candidates.
    pub async fn get(
        &self,
        principal: &Principal,
        job_id: &str,
    ) -> Result<JobView, SearchJobError> {
        let mut row = self.owned(principal, job_id).await?;
        if row.status == JobStatus::Searching && !self.running().contains_key(job_id) {
            // Nothing runs it any more: the server restarted mid-search.
            let reason = SearchReason::Interrupted.code();
            let moved = self
                .store
                .transition(
                    job_id,
                    JobStatus::Failed,
                    &[JobStatus::Searching],
                    Some(reason),
                )
                .await
                .map_err(SearchJobError::Internal)?;
            if moved {
                row.status = JobStatus::Failed;
                row.error_message = Some(reason.to_owned());
            } else {
                // The run stored its result and left between the read and
                // the check: answer what it stored.
                row = self.owned(principal, job_id).await?;
            }
        }
        let payload = JobPayload::decode(&row.blob);
        let task_id = self
            .store
            .picked_task(job_id)
            .await
            .map_err(SearchJobError::Internal)?;
        Ok(JobView {
            row,
            payload,
            task_id,
        })
    }

    /// Download one candidate. A candidate outside the download settings
    /// needs `confirm_policy_break`; confirming one outside the quality
    /// band keeps that download's files whatever their quality. A confirm
    /// for any other candidate changes nothing. Answers the new download
    /// task's id.
    pub async fn pick(
        &self,
        principal: &Principal,
        job_id: &str,
        candidate_index: usize,
        confirm_policy_break: bool,
    ) -> Result<String, SearchJobError> {
        let row = self.owned(principal, job_id).await?;
        if row.status != JobStatus::Completed {
            return Err(SearchJobError::Conflict(not_open(Some(row.status))));
        }
        let payload = JobPayload::decode(&row.blob).ok_or_else(|| {
            let reason = SearchReason::Expired;
            SearchJobError::Conflict(format!("{} {}", reason.text(), reason.action()))
        })?;
        let candidate = payload
            .candidates
            .get(candidate_index)
            .ok_or_else(|| {
                SearchJobError::Invalid(format!(
                    "This search has no candidate number {candidate_index}."
                ))
            })?
            .clone();
        if let Some(refusal) = candidate.first_refusal()
            && !confirm_policy_break
        {
            return Err(SearchJobError::PolicyBreak(refusal));
        }
        let source = candidate.view.source.clone();
        if !self
            .worker
            .sources_now()
            .iter()
            .any(|live| live.tag() == source)
        {
            return Err(SearchJobError::Conflict(format!(
                "{} is turned off now. Turn it back on in Settings, or pick a candidate from another source.",
                source_label(&source)
            )));
        }
        // The download is the requester's, so their quota applies, whoever picks.
        let role = if row.user_id == principal.user_id() {
            principal.role()
        } else {
            self.quota
                .role_of(&row.user_id)
                .await
                .map_err(SearchJobError::Refused)?
                .ok_or(SearchJobError::NotFound)?
        };
        self.quota
            .check_storage_admission(&row.user_id, role, DispatchOrigin::User)
            .await
            .map_err(SearchJobError::Refused)?;
        if row.user_id != principal.user_id() {
            tracing::info!(
                job_id,
                admin = principal.user_id(),
                requester = %row.user_id,
                "an admin picked a release for another user's search"
            );
        }
        let task_id = uuid::Uuid::new_v4().simple().to_string();
        let picked = PickedTask {
            task: NewTask {
                id: task_id.clone(),
                user_id: row.user_id.clone(),
                artist_name: row.artist_name.clone(),
                album_title: row.album_title.clone(),
                release_group_mbid: row.release_group_mbid.clone().unwrap_or_default(),
                origin: "user".to_owned(),
                retry_count: 0,
            },
            // A preferred edition goes into the plan, so the download still
            // takes another edition of the album; an asked one is a pin.
            details: TaskDetails {
                release_mbid: payload
                    .release_mbid
                    .clone()
                    .filter(|_| payload.edition_mode() == EditionMode::Pinned),
                year: row.year,
                ..TaskDetails::default()
            },
            preferred_release: payload
                .release_mbid
                .clone()
                .filter(|_| payload.edition_mode() == EditionMode::AnyOfGroup),
            username: match &candidate.pin {
                Pin::Soulseek { username, .. } => Some(username.clone()),
                Pin::Release { .. } => None,
            },
            source,
            candidate_index: i64::try_from(candidate_index).unwrap_or(i64::MAX),
            quality_waived: candidate.waives_quality(),
            picker: Viewer {
                user_id: principal.user_id().to_owned(),
                admin: principal.is_admin(),
            },
            searched_at: row.created_at,
        };
        match self
            .store
            .pick(job_id, picked)
            .await
            .map_err(SearchJobError::Internal)?
        {
            Ok(task_id) => {
                self.worker.wake();
                self.announce(&row.user_id, job_id, JobStatus::Matched, payload.candidates.len());
                Ok(task_id)
            }
            Err(PickRefusal::NotOpen(status)) => Err(SearchJobError::Conflict(not_open(status))),
            Err(PickRefusal::AlbumBusy) => Err(SearchJobError::Conflict(
                "This album is already downloading. Cancel that download first if you want this source instead."
                    .to_owned(),
            )),
        }
    }

    /// Close a job without downloading anything. A download parked on it
    /// waiting for a pick is cancelled with it.
    pub async fn cancel(&self, principal: &Principal, job_id: &str) -> Result<(), SearchJobError> {
        let row = self.owned(principal, job_id).await?;
        self.close(&row).await?;
        if row.user_id != principal.user_id() {
            tracing::info!(
                job_id,
                admin = principal.user_id(),
                requester = %row.user_id,
                "an admin cancelled another user's search"
            );
        }
        Ok(())
    }

    async fn close(&self, row: &JobRow) -> Result<(), SearchJobError> {
        match row.status {
            JobStatus::Matched => {
                return Err(SearchJobError::Conflict(
                    "A download already started from this search. Cancel the download instead."
                        .to_owned(),
                ));
            }
            JobStatus::Cancelled => return Ok(()),
            _ => {}
        }
        if let Some(handle) = self.running().remove(&row.id) {
            handle.abort();
        }
        self.store
            .close(&row.id)
            .await
            .map_err(SearchJobError::Internal)?;
        self.announce(&row.user_id, &row.id, JobStatus::Cancelled, 0);
        Ok(())
    }

    /// "None of these, keep watching": close the job, remember every
    /// candidate as turned down, and put the album on the wanted
    /// watchlist (or wake its watch). Answers the watch's state.
    pub async fn dismiss(
        &self,
        principal: &Principal,
        job_id: &str,
    ) -> Result<String, SearchJobError> {
        let row = self.owned(principal, job_id).await?;
        let Some(group) = row.release_group_mbid.clone() else {
            return Err(SearchJobError::Invalid(
                "This search isn't tied to an album, so it can't be watched.".to_owned(),
            ));
        };
        self.close(&row).await?;
        let refused = |error: RequestsError| SearchJobError::Refused(error);
        let now = self.store.db().now_epoch();
        let seen: Vec<(String, String)> = JobPayload::decode(&row.blob)
            .map(|payload| {
                payload
                    .candidates
                    .iter()
                    .map(|candidate| (candidate.view.source.clone(), candidate.seen_identity()))
                    .collect()
            })
            .unwrap_or_default();
        let existing = self.wanted.get(&group).await.map_err(refused)?;
        match existing.as_ref().map(|watch| watch.state) {
            None | Some(WatchState::Fulfilled) => {
                let at = i64::try_from(now).unwrap_or(i64::MAX);
                let stored = existing
                    .as_ref()
                    .and_then(|watch| watch.first_release_date.as_deref());
                let date =
                    crate::flows::loops::watch_date(&self.targets, &group, stored, row.year).await;
                let next = crate::flows::loops::interval_seconds(date.schedule.as_deref(), 0, at);
                self.wanted
                    .enrol(WantedWatch {
                        key: group.clone(),
                        user_id: row.user_id.clone(),
                        user_name: None,
                        artist_name: row.artist_name.clone(),
                        album_title: row.album_title.clone(),
                        artist_mbid: None,
                        year: row.year,
                        cover_url: None,
                        kind: WatchKind::Missing,
                        state: WatchState::Watching,
                        created_at: now,
                        first_release_date: date.found,
                        check_count: 0,
                        quiet_streak: 0,
                        next_check_at: now.saturating_add(u64::try_from(next).unwrap_or(0)),
                        new_candidate_count: 0,
                        last_outcome: None,
                    })
                    .await
                    .map_err(refused)?;
            }
            Some(WatchState::Stopped | WatchState::Watching) => {}
        }
        self.wanted
            .keep_watching(
                &group,
                &row.user_id,
                principal.user_id(),
                row.created_at as u64,
                now,
            )
            .await
            .map_err(refused)?;
        // The watch exists now: its seen candidates hang off it.
        if !seen.is_empty() {
            self.wanted
                .add_seen(&group, seen, now)
                .await
                .map_err(refused)?;
        }
        let state = self
            .wanted
            .get(&group)
            .await
            .map_err(refused)?
            .map_or(WatchState::Watching, |watch| watch.state)
            .as_str()
            .to_owned();
        if row.user_id != principal.user_id() {
            tracing::info!(
                job_id,
                release_group_mbid = %group,
                admin = principal.user_id(),
                requester = %row.user_id,
                "an admin dismissed another user's search; album watched"
            );
        } else {
            tracing::info!(
                job_id,
                release_group_mbid = %group,
                "manual search dismissed; album watched"
            );
        }
        Ok(state)
    }
}

/// Ask every source at once for the target's album. Candidates come back
/// grouped by source in the order given (the configured try order), each
/// source's best first, numbered in that order. Answers the candidates,
/// how many sources failed or timed out, and whether one of them was away:
/// any failure but a source that answered without its indexers or tracklist
/// ([`Reason::SourceUnanswered`]). A failing source only drops its own group.
pub async fn search_sources(
    sources: &[Arc<dyn DownloadSource>],
    target: &SearchTarget,
    job_id: &str,
) -> (Vec<Candidate>, usize, bool) {
    let searches = sources.iter().map(|source| async move {
        let found = tokio::time::timeout(SOURCE_TIMEOUT, source.search(target)).await;
        (source.tag().to_string(), found)
    });
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut failed = 0;
    let mut source_away = false;
    for (source, found) in futures_util::future::join_all(searches).await {
        match found {
            Ok(Ok(found)) => candidates.extend(found),
            Ok(Err(error)) => {
                failed += 1;
                source_away |= !matches!(
                    error,
                    SourceError::Rejected {
                        reason: Reason::SourceUnanswered,
                        ..
                    }
                );
                tracing::warn!(job_id, source, %error, "album search: source failed");
            }
            Err(_) => {
                failed += 1;
                source_away = true;
                tracing::warn!(job_id, source, "album search: source timed out");
            }
        }
    }
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.view.candidate_index = index;
    }
    (candidates, failed, source_away)
}

/// Why a job can no longer be picked from.
fn not_open(status: Option<JobStatus>) -> String {
    match status {
        Some(JobStatus::Searching) => {
            "The search is still running. Wait for it to finish, then pick.".to_owned()
        }
        Some(JobStatus::Matched) => "A download already started from this search.".to_owned(),
        Some(JobStatus::Cancelled) => {
            "This search was closed. Start a new search to pick again.".to_owned()
        }
        _ => "This search did not finish. Start a new search.".to_owned(),
    }
}

/// A stored source tag as people know it.
fn source_label(source: &str) -> String {
    source
        .parse::<SourceTag>()
        .map_or_else(|_| source.to_owned(), |tag| tag.label().to_owned())
}

/// How long a finished search job's ranked candidates stay reusable for
/// failover and cross-source switches (15 minutes).
pub const CANDIDATE_REUSE_TTL_SECONDS: f64 = 15.0 * 60.0;

/// How a download source should use the search job linked to a task.
#[derive(Debug, Clone)]
pub enum JobCandidatePlan {
    /// First attempt of the exact candidate selected for this source.
    /// Carries `tail`: remaining non-refused, non-empty candidates for the
    /// same source (used immediately on offline peer or filtered-out review
    /// pick when `!task.picked_by_person`).
    Pinned { pin: Pin, tail: Vec<Candidate> },
    /// Failover (`source_index > 0`) or cross-source switch (`source_index == 0`
    /// on another source that the same fresh search job already searched).
    /// Contains only non-refused, non-empty candidates for `source` in ranked
    /// order. Never waives quality (`handle.pinned = false`).
    CachedFailover(Vec<Candidate>),
    /// No usable cached plan (no job, expired past the TTL, policy revision
    /// changed, undecodable, or empty for `source`).
    LiveSearch,
}

/// Resolve how `source` should use the search job linked to `task`, if any.
/// Anything unreadable is logged and the source searches live.
pub async fn job_candidates(
    journal: &Journal,
    task: &TaskRow,
    source: &SourceTag,
    source_index: i64,
    current_policy_revision: Option<i64>,
) -> JobCandidatePlan {
    let Some(job_id) = task.search_job_id.as_deref() else {
        return JobCandidatePlan::LiveSearch;
    };
    let job = match JobStore::new(journal.db().clone()).get(job_id).await {
        Ok(job) => job,
        Err(error) => {
            tracing::warn!(task_id = %task.id, %error, "picked candidate unreadable; searching instead");
            return JobCandidatePlan::LiveSearch;
        }
    };
    let Some(job) = job else {
        tracing::warn!(task_id = %task.id, job_id, "picked candidate's search is gone; searching instead");
        return JobCandidatePlan::LiveSearch;
    };
    let Some(payload) = JobPayload::decode(&job.blob) else {
        tracing::warn!(task_id = %task.id, job_id, "picked candidate's search payload unreadable; searching instead");
        return JobCandidatePlan::LiveSearch;
    };
    let job_time = job.completed_at.unwrap_or(job.updated_at);
    let now = journal.db().now_unix_f64();
    let policy_current =
        current_policy_revision.is_none() || payload.policy_revision == current_policy_revision;
    let fresh =
        policy_current && now >= job_time && (now - job_time) <= CANDIDATE_REUSE_TTL_SECONDS;

    let remaining_for_source = |skip_index: Option<usize>| -> Vec<Candidate> {
        payload
            .candidates
            .iter()
            .enumerate()
            .filter(|(i, candidate)| {
                Some(*i) != skip_index
                    && *source == candidate.view.source
                    && candidate.is_copy()
                    && candidate.view.note.code != CandidateNoteCode::TurnedDownBefore
            })
            .map(|(_, candidate)| candidate.clone())
            .collect()
    };

    if source_index == 0 {
        let picked_index = task
            .candidate_index
            .and_then(|idx| usize::try_from(idx).ok());
        if let Some(idx) = picked_index
            && let Some(candidate) = payload.candidates.get(idx)
            && *source == candidate.view.source
        {
            if !task.picked_by_person && !policy_current {
                return JobCandidatePlan::LiveSearch;
            }
            let tail = if fresh {
                remaining_for_source(Some(idx))
            } else {
                Vec::new()
            };
            return JobCandidatePlan::Pinned {
                pin: candidate.pin.clone(),
                tail,
            };
        }
        if fresh {
            let list = remaining_for_source(None);
            if !list.is_empty() {
                return JobCandidatePlan::CachedFailover(list);
            }
        }
        return JobCandidatePlan::LiveSearch;
    }

    if !fresh {
        return JobCandidatePlan::LiveSearch;
    }
    let skip = task
        .candidate_index
        .and_then(|idx| usize::try_from(idx).ok())
        .filter(|&idx| {
            payload
                .candidates
                .get(idx)
                .is_some_and(|candidate| *source == candidate.view.source)
        });
    let list = remaining_for_source(skip);
    if list.is_empty() {
        JobCandidatePlan::LiveSearch
    } else {
        JobCandidatePlan::CachedFailover(list)
    }
}
