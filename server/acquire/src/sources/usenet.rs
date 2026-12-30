//! Usenet download source adapter: Newznab/Prowlarr release selection, enqueue, and polling.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::{
    automatic_blocklist, blocklist, check_before_enqueue, resolve_target, task_row, tried_releases,
    usenet_error,
};
use crate::downloads::journal::Journal;
use crate::downloads::plan::ExpectedTrack;
use crate::downloads::quarantine::{Blocklist, QUARANTINE_TTL_SECONDS, QuarantineReason};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{
    DownloadSource, Materialization, SourceError, SourceHandle, TransferProgress,
};
use crate::downloads::store::{TaskOutcome, TaskRow};
use crate::landing::specs::EditionMarkerSeverity;
use crate::reason::Reason;
use crate::search_jobs::candidates::{Candidate, CandidateRefusal, MAX_PER_SOURCE, Pin};
use crate::search_jobs::{JobCandidatePlan, job_candidates};
use crate::target::reasons::TrackReason;
use crate::target::releases::{album_size_bound, order_releases, order_track_releases};
use crate::target::{SearchTarget, Targets};
use crate::usenet::indexer::{Indexer, IndexerQuery, IndexerSearch};
use crate::usenet::newznab::{IndexerResult, usenet_identity};
use crate::usenet::nzbget::NzbgetError;
use crate::usenet::policy::{QualityTier, UsenetPolicy};
use crate::usenet::queue::{UsenetClients, UsenetError, client_for_id};
use crate::usenet::sabnzbd::{NzbGrab, SabnzbdError};
use droppedneedle_providers::RequestPriority;

/// The queue's correlation handle for one journaled handle.
fn queue_handle(handle: &SourceHandle) -> crate::usenet::sabnzbd::TaskHandle {
    crate::usenet::sabnzbd::TaskHandle {
        source: SourceTag::Usenet.to_string(),
        job_name: handle.job_name.clone(),
        nzo_id: handle.nzo_id.clone(),
    }
}

/// Whether `dir_name` is a DroppedNeedle job folder matching `job_name`.
///
/// Matches `job_name` exactly or `<job_name>.<positive-digits>` (SABnzbd
/// collision suffix), requiring a `droppedneedle-` prefix. When `job_name`
/// is empty, falls back to the strict `droppedneedle-<32hex>-<n>` shape.
fn matches_job_folder(dir_name: &str, job_name: &str) -> bool {
    if job_name.is_empty() {
        return crate::downloads::orphans::job_name_parts(dir_name).is_some();
    }
    if !job_name.starts_with("droppedneedle-") || job_name == "droppedneedle-" {
        return false;
    }
    if dir_name == job_name {
        return true;
    }
    let Some(suffix) = dir_name
        .strip_prefix(job_name)
        .and_then(|rest| rest.strip_prefix('.'))
    else {
        return false;
    };
    !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
        && suffix.bytes().any(|b| b != b'0')
}

/// The Usenet download clients (SABnzbd and NZBGet) plus the indexers they
/// fetch from, behind the fetch seam. New jobs go to one client; a job
/// already sent is followed on the client that took it.
pub struct UsenetSource {
    clients: UsenetClients,
    indexers: Vec<Arc<dyn Indexer>>,
    policy: UsenetPolicy,
    journal: Arc<Journal>,
    category: Option<String>,
    /// Each task's album (a single track is fetched in its album's
    /// release) and the edition tracklist releases are ordered against.
    targets: Arc<Targets>,
}

impl UsenetSource {
    /// Adapter over the configured clients, the indexers it searches (in
    /// order: the first copy of a release wins), the journal, and each
    /// task's target.
    pub fn new(
        clients: UsenetClients,
        indexers: Vec<Arc<dyn Indexer>>,
        policy: UsenetPolicy,
        journal: Arc<Journal>,
        category: Option<String>,
        targets: Arc<Targets>,
    ) -> Self {
        Self {
            clients,
            indexers,
            policy,
            journal,
            category,
            targets,
        }
    }

    /// Whether a release's highest plausible quality tier cannot strictly beat
    /// the library's `held_tier`.
    fn not_an_upgrade(
        &self,
        hit: &IndexerResult,
        names: &[&str],
        held_tier: Option<QualityTier>,
    ) -> bool {
        usenet_not_an_upgrade(hit, names, held_tier)
    }

    /// Search every indexer and drop what cannot be fetched: an NZB URL is
    /// required, a positive password flag drops (aggregators use negative
    /// for unknown, which never drops), and so does a release past the
    /// provider's retention. Album results are ordered against the
    /// target's tracklist. Blocklisted releases are left to the caller,
    /// which needs the count found before them.
    async fn listed(&self, query: &IndexerQuery<'_>, priority: RequestPriority) -> IndexerSearch {
        list_usenet_releases(
            &self.indexers,
            &self.policy,
            self.journal.db().now_unix_f64(),
            query,
            priority,
        )
        .await
    }

    /// The shortest grab wait any configured indexer asks for right now.
    fn indexer_wait(&self) -> Option<Duration> {
        self.indexers
            .iter()
            .filter_map(|indexer| indexer.grab_wait())
            .min()
    }
}

impl UsenetSource {
    /// The finished job's folder, with the mount it must sit in.
    async fn landed_in_mount(
        &self,
        handle: &SourceHandle,
    ) -> Result<crate::landing::Landed, SourceError> {
        let seen = self.inspect(handle).await?;
        let mounts = self
            .clients
            .downloads_mounts(&queue_handle(handle))
            .map_err(usenet_error)?;
        Ok(crate::landing::Landed {
            mounts: mounts.into_iter().map(Into::into).collect(),
            files: seen
                .paths
                .into_iter()
                .map(crate::landing::Reported::path)
                .collect(),
        })
    }

    /// A manual search: the album's releases from every indexer, ordered
    /// as the automatic path orders them, with the refused ones after the
    /// rest. Blocklisted releases are left out.
    async fn search_album(&self, target: &SearchTarget) -> Result<Vec<Candidate>, SourceError> {
        if !self.clients.adds().is_configured() || !target.has_album() {
            return Ok(Vec::new());
        }
        let blocked = blocklist(&self.journal, &SourceTag::Usenet).await?;
        let names = [target.artist.as_str(), target.album_title.as_str()];
        let search = self
            .unblocked_albums(target, &blocked, RequestPriority::UserInitiated)
            .await;
        let (mut listing, refused): (Vec<Candidate>, Vec<Candidate>) = search
            .hits
            .iter()
            .filter(|hit| !self.not_an_upgrade(hit, &names, target.held_tier))
            .map(|hit| {
                Candidate::from_release(
                    hit,
                    target,
                    &self.policy,
                    usenet_refusals(&self.policy, hit, &names, &target.tracklist),
                )
            })
            .partition(|candidate| !candidate.is_refused());
        listing.extend(refused);
        listing.truncate(MAX_PER_SOURCE);
        if listing.is_empty() && !search.complete {
            return Err(SourceError::rejected(
                Reason::SourceUnanswered,
                "A Usenet indexer did not answer the search.",
            ));
        }
        Ok(listing)
    }

    /// The album's releases minus the blocklisted ones, including the
    /// refused ones (a person may pick one).
    async fn unblocked_albums(
        &self,
        target: &SearchTarget,
        blocked: &Blocklist,
        priority: RequestPriority,
    ) -> IndexerSearch {
        let mut search = self.listed(&IndexerQuery::Album(target), priority).await;
        search.hits.retain(|hit| {
            !blocked.blocks(&usenet_identity(&hit.usenet.title, hit.usenet.size_bytes))
        });
        search
    }

    /// Whether the Usenet client still lists the job in its queue or history (orphan
    /// evidence). A job in neither is gone.
    async fn job_present(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let status = self
            .clients
            .get_status(&queue_handle(handle))
            .await
            .map_err(usenet_error)?;
        Ok(status.matched_transfers > 0
            && status.status != "completed"
            && status.status != "failed")
    }
}

impl UsenetSource {
    async fn enqueue_pick(
        &self,
        task_id: &str,
        candidate_index: i64,
    ) -> Result<SourceHandle, SourceError> {
        if !self.clients.adds().is_configured() {
            return Err(SourceError::Unavailable(
                "no Usenet client configured".to_owned(),
            ));
        }
        let task = task_row(&self.journal, task_id).await?;
        let index = candidate_index.max(0) as usize;
        // The automatic search review's pick of a copy a landing turned
        // down for the album is dropped: the walk below finds another.
        let automatic = automatic_blocklist(&self.journal, &task, &SourceTag::Usenet).await?;
        let pin = match job_candidates(
            &self.journal,
            &task,
            &SourceTag::Usenet,
            candidate_index,
            self.policy.policy_revision,
        )
        .await
        {
            JobCandidatePlan::Pinned { pin, .. } => Some(pin).filter(|pin| match pin {
                Pin::Release { identity } => task.picked_by_person || !automatic.blocks(identity),
                Pin::Soulseek { .. } => true,
            }),
            JobCandidatePlan::CachedFailover(_) | JobCandidatePlan::LiveSearch => None,
        };
        // Crash-retry dedup: the job name is deterministic per
        // (task, index), so a repeat enqueue after a crash between the
        // client add and the journal write re-attaches to the existing
        // job instead of adding a twin. With a pick, that job can only
        // be the picked release: a pick that is not found adds nothing.
        let job_name = format!("droppedneedle-{task_id}-{index}");
        let probe = crate::usenet::sabnzbd::TaskHandle {
            source: SourceTag::Usenet.to_string(),
            job_name: job_name.clone(),
            nzo_id: String::new(),
        };
        // Only the client new jobs go to is asked: the add being repeated
        // went there, and another client may be off or down.
        let adds = self.clients.adds();
        match adds.get_status(&probe).await {
            Ok(status) if status.matched_transfers > 0 => {
                let nzo_id = adds
                    .inspect_materialization(&probe)
                    .await
                    .map(|seen| seen.nzo_id)
                    .unwrap_or_default();
                return Ok(SourceHandle {
                    job_name,
                    nzo_id,
                    pinned: matches!(&pin, Some(Pin::Release { .. })),
                    ..SourceHandle::new(SourceTag::Usenet)
                });
            }
            Ok(_) => {}
            Err(error) if error.is_ambiguous() => {
                return Err(SourceError::rejected(
                    Reason::DownloadFailed,
                    format!("usenet job {job_name} is ambiguous; refusing a duplicate add"),
                ));
            }
            Err(error) => return Err(usenet_error(error)),
        }
        let target = resolve_target(&self.targets, &task).await?;
        let blocked = blocklist(&self.journal, &SourceTag::Usenet).await?;
        let category = self
            .category
            .as_deref()
            .filter(|cat| !cat.is_empty() && *cat != "*");
        // The release a person picked, found again by its identity (even
        // outside the download settings: they judged it): the NZB link is
        // never stored. A paced grab waits for that release; no other Usenet
        // release is fetched in its place.
        let mut tried = tried_releases(&self.journal, task_id, &SourceTag::Usenet).await?;
        let mut gone = false;
        let mut prefetched_albums: Option<IndexerSearch> = None;
        if let Some(Pin::Release { identity }) = &pin {
            let search = self
                .listed(
                    &IndexerQuery::Album(&target),
                    RequestPriority::BackgroundSync,
                )
                .await;
            let found = search.hits.iter().find(|hit| {
                let id = usenet_identity(&hit.usenet.title, hit.usenet.size_bytes);
                !blocked.blocks(&id) && id == *identity
            });
            let Some(pick) = found else {
                // A capped indexer lists nothing, the picked release
                // included: wait for its cap rather than call it gone.
                if let Some(wait) = self.indexer_wait() {
                    return Err(SourceError::Paced {
                        detail: format!(
                            "the picked usenet release waits at its indexer's grab cap for {task_id}"
                        ),
                        retry_after: Some(wait.as_secs()),
                    });
                }
                if !search.complete {
                    return Err(SourceError::rejected(
                        Reason::SourceUnanswered,
                        "A Usenet indexer did not answer when looking up the release you picked.",
                    ));
                }
                return Err(SourceError::rejected(
                    Reason::NoSource,
                    "The Usenet release you picked is no longer listed by your indexers.",
                ));
            };
            check_before_enqueue(&self.journal, task_id).await?;
            match self
                .add_release(adds, &task, &job_name, pick, category)
                .await
            {
                Ok(handle) => {
                    return Ok(SourceHandle {
                        job_name: handle.job_name,
                        nzo_id: handle.nzo_id,
                        release_identity: usenet_identity(
                            &pick.usenet.title,
                            pick.usenet.size_bytes,
                        ),
                        pinned: true,
                        ..SourceHandle::new(SourceTag::Usenet)
                    });
                }
                Err(error) if error.is_gone() => {
                    self.block_gone(&task, pick).await?;
                    // No other Usenet release takes the place of the one a
                    // person picked; the worker still asks the other
                    // download sources.
                    if task.picked_by_person {
                        return Err(SourceError::rejected(
                            Reason::DownloadFailed,
                            "The Usenet release you picked is no longer at its indexer.",
                        ));
                    }
                    // The review's pick is gone: reuse this album search so
                    // the walk below tries another release without searching
                    // indexers again.
                    gone = true;
                    tried.insert(identity.clone());
                    prefetched_albums = Some(search);
                }
                Err(error) => return Err(usenet_error(error)),
            }
        }
        let usable = |hit: &IndexerResult, tried: &HashSet<String>| {
            let identity = usenet_identity(&hit.usenet.title, hit.usenet.size_bytes);
            !automatic.blocks(&identity) && !tried.contains(&identity)
        };
        let mut pacing = Pacing::default();
        let mut album_hits = if let Some(search) = prefetched_albums {
            partition_candidates(search, &self.policy, &IndexerQuery::Album(&target), &target)
        } else if target.has_album() {
            let query = IndexerQuery::Album(&target);
            let search = self.listed(&query, RequestPriority::BackgroundSync).await;
            partition_candidates(search, &self.policy, &query, &target)
        } else {
            UsenetCandidates {
                allowed: Vec::new(),
                refused: Vec::new(),
                not_upgrade: Vec::new(),
                complete: true,
            }
        };
        let album_count = album_hits.allowed.len();
        let albums: Vec<IndexerResult> = std::mem::take(&mut album_hits.allowed)
            .into_iter()
            .filter(|hit| usable(hit, &tried))
            .collect();
        if !albums.is_empty()
            && let Some(handle) = self
                .enqueue_hits(
                    &task,
                    &job_name,
                    category,
                    albums,
                    &mut pacing,
                    &mut tried,
                    &mut gone,
                )
                .await?
        {
            return Ok(handle);
        }
        if pacing.indexers.is_empty()
            && let Some(track) = target.track.as_ref()
        {
            let query = IndexerQuery::Track {
                artist: &track.artist,
                title: &track.title,
                duration_seconds: track.duration_seconds,
            };
            let search = self.listed(&query, RequestPriority::BackgroundSync).await;
            let track_hits = partition_candidates(search, &self.policy, &query, &target);
            album_hits.complete &= track_hits.complete;
            album_hits.refused.extend(track_hits.refused);
            album_hits.not_upgrade.extend(track_hits.not_upgrade);
            let found: Vec<IndexerResult> = track_hits
                .allowed
                .into_iter()
                .filter(|hit| usable(hit, &tried))
                .collect();
            if !found.is_empty() {
                let found = order_track_releases(found, track);
                let reason = match (track.no_album, album_count) {
                    (Some(reason), _) => reason,
                    (None, 0) => TrackReason::NoAlbumRelease,
                    (None, _) => TrackReason::AlbumReleasesExhausted,
                };
                self.targets.record_lone_track(&task, reason);
                if let Some(handle) = self
                    .enqueue_hits(
                        &task,
                        &job_name,
                        category,
                        found,
                        &mut pacing,
                        &mut tried,
                        &mut gone,
                    )
                    .await?
                {
                    return Ok(handle);
                }
            }
        }
        if !pacing.indexers.is_empty() {
            return Err(SourceError::Paced {
                detail: format!("usenet indexers are pacing grabs for {task_id}"),
                retry_after: pacing.shortest,
            });
        }
        // A capped indexer may hold the release; wait it out instead of
        // failing the task as having no source.
        if let Some(wait) = self.indexer_wait() {
            return Err(SourceError::Paced {
                detail: format!("usenet indexers are at their grab caps for {task_id}"),
                retry_after: Some(wait.as_secs()),
            });
        }
        let reason = if album_hits.refused.iter().any(|hit| usable(hit, &tried)) {
            Reason::NothingAllowed
        } else if !album_hits.complete {
            Reason::SourceUnanswered
        } else if album_hits.not_upgrade.iter().any(|hit| usable(hit, &tried)) {
            Reason::NoBetterCopy
        } else if gone {
            Reason::DownloadFailed
        } else {
            Reason::NoSource
        };
        let detail = if reason == Reason::DownloadFailed {
            format!("usenet indexers no longer have the releases for {task_id}")
        } else {
            format!("usenet has no candidate {candidate_index} for {task_id}")
        };
        Err(SourceError::rejected(reason, detail))
    }

    /// Blocklist a release its indexer no longer has, as a failed download
    /// is: this identity, the task's album, the usual 7 days. A journal that
    /// cannot be written is a local fault, so the task backs off and asks
    /// the indexer again, never loops on the release unrecorded.
    async fn block_gone(&self, task: &TaskRow, hit: &IndexerResult) -> Result<(), SourceError> {
        const DETAIL: &str = "the indexer no longer has this release";
        let source = SourceTag::Usenet.to_string();
        let recorded = source.clone();
        let identity = usenet_identity(&hit.usenet.title, hit.usenet.size_bytes);
        let scope = Some(task.release_group_mbid.clone()).filter(|group| !group.is_empty());
        let now = self.journal.db().now_unix_f64();
        self.journal
            .run("downloads.quarantine", move |store| {
                store.record_quarantine(
                    &recorded,
                    &identity,
                    QuarantineReason::DownloadFailed.as_str(),
                    Some(TaskOutcome::new(Reason::DownloadFailed, DETAIL)),
                    scope.as_deref(),
                    now,
                    QUARANTINE_TTL_SECONDS,
                )
            })
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        // The line the worker writes for every block, with the indexer.
        tracing::info!(
            task_id = %task.id,
            source = %source,
            blocklist = QuarantineReason::DownloadFailed.as_str(),
            code = Reason::DownloadFailed.code(),
            detail = DETAIL,
            indexer = %hit.usenet.indexer_id,
            "download source blocklisted"
        );
        Ok(())
    }

    /// Add one release through the client new jobs go to.
    async fn add_release(
        &self,
        adds: &crate::usenet::queue::UsenetQueue,
        task: &TaskRow,
        job_name: &str,
        hit: &IndexerResult,
        category: Option<&str>,
    ) -> Result<crate::usenet::sabnzbd::TaskHandle, UsenetError> {
        let indexer_client = self
            .indexers
            .iter()
            .find_map(|indexer| indexer.grab_client(&hit.usenet.indexer_id));
        let grab = match &indexer_client {
            Some(client) => NzbGrab::Indexer(client),
            None => NzbGrab::Direct,
        };
        if task.download_type == "track" {
            adds.enqueue_track(
                task.id.as_str(),
                job_name,
                Some(hit.usenet.nzb_url.as_str()),
                grab,
                category,
                None,
                None,
            )
            .await
        } else {
            adds.enqueue_album_as(
                task.id.as_str(),
                job_name,
                Some(hit.usenet.nzb_url.as_str()),
                grab,
                category,
                None,
                None,
            )
            .await
        }
    }

    /// Enqueue the first release that can be grabbed now. A release whose
    /// indexer is at its cap or resting is left for another indexer's; a
    /// grab the indexer paces moves on the same way, and one its indexer no
    /// longer has is blocklisted, added to `tried`, and noted in `gone`.
    /// `None` when none was taken, with `pacing` naming the indexers that
    /// paced and the shortest wait.
    #[allow(clippy::too_many_arguments)]
    async fn enqueue_hits(
        &self,
        task: &TaskRow,
        job_name: &str,
        category: Option<&str>,
        hits: Vec<IndexerResult>,
        pacing: &mut Pacing,
        tried: &mut HashSet<String>,
        gone: &mut bool,
    ) -> Result<Option<SourceHandle>, SourceError> {
        let adds = self.clients.adds();
        for hit in hits {
            let indexer_id = hit.usenet.indexer_id.clone();
            if pacing.indexers.contains(&indexer_id) {
                continue;
            }
            if let Some(client) = self
                .indexers
                .iter()
                .find_map(|indexer| indexer.grab_client(&indexer_id))
                && let Some(wait) = client.grab_wait()
            {
                pacing.note(&indexer_id, Some(wait.as_secs()));
                continue;
            }
            check_before_enqueue(&self.journal, &task.id).await?;
            match self.add_release(adds, task, job_name, &hit, category).await {
                Ok(handle) => {
                    return Ok(Some(SourceHandle {
                        job_name: handle.job_name,
                        nzo_id: handle.nzo_id,
                        release_identity: usenet_identity(&hit.usenet.title, hit.usenet.size_bytes),
                        ..SourceHandle::new(SourceTag::Usenet)
                    }));
                }
                Err(UsenetError::Sabnzbd(SabnzbdError::NzbPaced { retry_after })) => {
                    pacing.note(&indexer_id, retry_after);
                }
                Err(UsenetError::Nzbget(NzbgetError::NzbPaced { retry_after })) => {
                    pacing.note(&indexer_id, retry_after);
                }
                Err(error) if error.is_gone() => {
                    self.block_gone(task, &hit).await?;
                    tried.insert(usenet_identity(&hit.usenet.title, hit.usenet.size_bytes));
                    *gone = true;
                }
                Err(error) => return Err(usenet_error(error)),
            }
        }
        Ok(None)
    }

    async fn progress(&self, handle: &SourceHandle) -> Result<TransferProgress, SourceError> {
        let queue_handle = queue_handle(handle);
        let status = self
            .clients
            .get_status(&queue_handle)
            .await
            .map_err(usenet_error)?;
        let all_terminal = matches!(status.status.as_str(), "completed" | "failed");
        Ok(TransferProgress {
            all_terminal,
            all_succeeded: status.status == "completed",
            has_active_transfer: status.has_active_transfer,
            downloaded_bytes: status.bytes_downloaded,
            succeeded_filenames: if status.status == "completed" {
                vec![handle.job_name.clone()]
            } else {
                Vec::new()
            },
            queue_position_start: None,
            queue_position_end: None,
            total_bytes: (status.bytes_total > 0).then_some(status.bytes_total),
            files_total: status.files_total,
            files_completed: status.files_completed,
            files_failed: u32::from(status.status == "failed"),
            queued_at_client: status.matched_transfers > 0 && status.status == "queued",
        })
    }

    async fn inspect(&self, handle: &SourceHandle) -> Result<Materialization, SourceError> {
        let queue_handle = queue_handle(handle);
        let seen = self
            .clients
            .inspect_materialization(&queue_handle)
            .await
            .map_err(usenet_error)?;
        let paths = if seen.workspace_path.is_empty() {
            Vec::new()
        } else {
            vec![PathBuf::from(seen.workspace_path)]
        };
        Ok(Materialization {
            mount_healthy: seen.mount_healthy,
            state: seen.state,
            paths,
        })
    }

    async fn discard_records(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let queue_handle = queue_handle(handle);
        let seen = match self.clients.inspect_materialization(&queue_handle).await {
            Ok(seen) => seen,
            Err(UsenetError::ClientGone(name)) => {
                tracing::info!(
                    client = name,
                    job = %handle.job_name,
                    "client gone; nothing to discard"
                );
                return Ok(true);
            }
            Err(error) => return Err(usenet_error(error)),
        };
        if seen.state == "completed" {
            if !seen.mount_healthy {
                return Err(SourceError::LocalFault(format!(
                    "downloads mount is unavailable for completed job {}",
                    handle.job_name
                )));
            }
            if seen.workspace_path.is_empty() {
                tracing::warn!(
                    job = %handle.job_name,
                    remote_storage = %seen.remote_storage,
                    "completed job has no resolved local folder; skipping local removal"
                );
            } else {
                let workspace = PathBuf::from(&seen.workspace_path);
                let basename = workspace.file_name().and_then(|name| name.to_str());
                if basename.is_some_and(|name| matches_job_folder(name, &handle.job_name)) {
                    let mounts: Vec<crate::landing::confine::DownloadsFolder> = self
                        .clients
                        .downloads_mounts(&queue_handle)
                        .map_err(usenet_error)?
                        .into_iter()
                        .map(crate::landing::confine::DownloadsFolder::from)
                        .collect();
                    let job_name = handle.job_name.clone();
                    let removed = tokio::task::spawn_blocking(move || {
                        let folders: Vec<PathBuf> = mounts
                            .iter()
                            .filter_map(|mount| mount.resolve().ok())
                            .collect();
                        let resolved = match crate::landing::confine::place(&workspace, &mounts) {
                            crate::landing::confine::Place::Inside(resolved) => resolved,
                            crate::landing::confine::Place::Outside => {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidInput,
                                    "completed job folder is outside the downloads mount or through a link",
                                ));
                            }
                            crate::landing::confine::Place::Unknown => {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    "downloads mount could not be resolved",
                                ));
                            }
                        };
                        if !resolved
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| matches_job_folder(name, &job_name))
                        {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "resolved job folder name does not match",
                            ));
                        }
                        crate::landing::confine::remove_tree_beneath(&folders, &resolved)
                    })
                    .await;
                    match removed {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            return Err(SourceError::LocalFault(format!(
                                "failed to remove completed job folder {}: {error}",
                                seen.workspace_path
                            )));
                        }
                        Err(error) => {
                            return Err(SourceError::LocalFault(format!(
                                "completed job folder removal task failed: {error}"
                            )));
                        }
                    }
                } else {
                    tracing::warn!(
                        job = %handle.job_name,
                        path = %seen.workspace_path,
                        "completed job folder name does not match; skipping local removal"
                    );
                }
            }
        }
        self.clients
            .discard_client_artifacts(&queue_handle)
            .await
            .map_err(usenet_error)
    }

    async fn abort_job(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let queue_handle = queue_handle(handle);
        self.clients
            .abort(&queue_handle)
            .await
            .map_err(usenet_error)
    }
}

/// What one enqueue walk found: the indexers pacing grabs and the shortest
/// wait any of them named.
#[derive(Default)]
struct Pacing {
    indexers: HashSet<String>,
    shortest: Option<u64>,
}

impl Pacing {
    /// Record that `indexer_id` is pacing, for `wait` when it said.
    fn note(&mut self, indexer_id: &str, wait: Option<u64>) {
        if let Some(wait) = wait {
            self.shortest = Some(self.shortest.map_or(wait, |current| current.min(wait)));
        }
        self.indexers.insert(indexer_id.to_owned());
    }
}

impl DownloadSource for UsenetSource {
    fn tag(&self) -> SourceTag {
        SourceTag::Usenet
    }

    fn search<'a>(
        &'a self,
        target: &'a SearchTarget,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, SourceError>> {
        Box::pin(self.search_album(target))
    }

    fn enqueue<'a>(
        &'a self,
        task_id: &'a str,
        candidate_index: i64,
    ) -> BoxFuture<'a, Result<SourceHandle, SourceError>> {
        Box::pin(self.enqueue_pick(task_id, candidate_index))
    }

    fn poll<'a>(
        &'a self,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<TransferProgress, SourceError>> {
        Box::pin(self.progress(handle))
    }

    fn landed<'a>(
        &'a self,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<crate::landing::Landed, SourceError>> {
        Box::pin(self.landed_in_mount(handle))
    }

    fn discard<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.discard_records(handle))
    }

    fn abort<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.abort_job(handle))
    }

    fn client_of(&self, handle: &SourceHandle) -> &'static str {
        client_for_id(&handle.nzo_id).unwrap_or_default()
    }

    fn job_active<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async move { self.job_present(handle).await.ok() })
    }

    fn mount_healthy<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async move {
            self.inspect(handle)
                .await
                .map(|seen| seen.mount_healthy)
                .ok()
        })
    }
}

fn usenet_not_an_upgrade(
    hit: &IndexerResult,
    names: &[&str],
    held_tier: Option<QualityTier>,
) -> bool {
    held_tier.is_some_and(|held| {
        crate::usenet::policy::max_possible_tier(&hit.usenet.category_ids, &hit.usenet.title, names)
            .is_some_and(|max_tier| max_tier <= held)
    })
}

/// Why an automatic pick never takes a release: it is outside the download
/// settings, or larger than the album of `tracklist` can be. `names` is what
/// was asked for, which the title's words never count against for quality
/// checks.
fn usenet_refusals(
    policy: &UsenetPolicy,
    hit: &IndexerResult,
    names: &[&str],
    tracklist: &[ExpectedTrack],
) -> Vec<CandidateRefusal> {
    let mut refusal = Vec::new();
    if !policy.accepts_release(&hit.usenet.category_ids, &hit.usenet.title, names) {
        refusal.push(CandidateRefusal::QualityOutsideRange);
    }
    if !policy.within_size_cap(hit.usenet.size_bytes) {
        refusal.push(CandidateRefusal::OverSizeCap);
    }
    if album_size_bound(tracklist).is_some_and(|bound| hit.usenet.size_bytes > bound) {
        refusal.push(CandidateRefusal::TooLargeForAlbum);
    }
    if policy.has_ignored_term(&hit.usenet.title) {
        refusal.push(CandidateRefusal::IgnoredTerm);
    }
    if policy.missing_required_term(&hit.usenet.title) {
        refusal.push(CandidateRefusal::RequiredTermMissing);
    }
    refusal
}

pub(super) async fn list_usenet_releases(
    indexers: &[Arc<dyn Indexer>],
    policy: &UsenetPolicy,
    now: f64,
    query: &IndexerQuery<'_>,
    priority: RequestPriority,
) -> IndexerSearch {
    let found = futures_util::future::join_all(
        indexers
            .iter()
            .map(|indexer| indexer.search(query, priority)),
    )
    .await;
    let complete = found.iter().all(|search| search.complete);
    // The first copy of a release wins.
    let mut seen = std::collections::HashSet::new();
    let hits = found
        .into_iter()
        .flat_map(|search| search.hits)
        .filter(|hit| seen.insert(usenet_identity(&hit.usenet.title, hit.usenet.size_bytes)))
        .filter(|hit| !hit.usenet.nzb_url.is_empty())
        .filter(|hit| hit.usenet.password <= 0)
        .filter(|hit| policy.within_retention(hit.usenet.usenet_date, now))
        .collect();
    let hits = match query {
        IndexerQuery::Album(target) => order_releases(hits, target, policy),
        IndexerQuery::Track { .. } => hits,
    };
    IndexerSearch { hits, complete }
}

pub(super) struct UsenetCandidates {
    pub(super) allowed: Vec<IndexerResult>,
    pub(super) refused: Vec<IndexerResult>,
    pub(super) not_upgrade: Vec<IndexerResult>,
    pub(super) complete: bool,
}

pub(super) fn partition_candidates(
    search: IndexerSearch,
    policy: &UsenetPolicy,
    query: &IndexerQuery<'_>,
    target: &SearchTarget,
) -> UsenetCandidates {
    let names: Vec<&str> = match query {
        IndexerQuery::Album(target) => {
            let mut names = vec![target.artist.as_str(), target.album_title.as_str()];
            if let Some(track) = &target.track {
                names.extend([track.artist.as_str(), track.title.as_str()]);
            }
            names
        }
        IndexerQuery::Track { artist, title, .. } => vec![*artist, *title],
    };
    let listed = search.hits.into_iter().filter(|hit| match query {
        IndexerQuery::Album(target) => !matches!(
            crate::landing::specs::preflight_edition_marker(
                &hit.usenet.title,
                &target.artist,
                &target.album_title,
            ),
            Some(EditionMarkerSeverity::Hard(_))
        ),
        IndexerQuery::Track { .. } => true,
    });
    let (upgrade_eligible, not_upgrade): (Vec<_>, Vec<_>) =
        listed.partition(|hit| !usenet_not_an_upgrade(hit, &names, target.held_tier));
    let (allowed, refused): (Vec<_>, Vec<_>) = upgrade_eligible
        .into_iter()
        .partition(|hit| usenet_refusals(policy, hit, &names, &target.tracklist).is_empty());
    UsenetCandidates {
        allowed,
        refused,
        not_upgrade,
        complete: search.complete,
    }
}
