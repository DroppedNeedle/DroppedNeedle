//! Production source adapters: slskd and the Usenet client behind the downloads
//! [`DownloadSource`](super::downloads::sources::DownloadSource) seam.
//!
//! Each adapter reads the task row from the shared journal, asks
//! [`Targets`] what the task fetches (its edition's tracklist; for a single
//! track, the album it is on and the wanted position), searches its own
//! side for the album, and enqueues one pick. slskd takes the best folder
//! against the tracklist (see [`super::slskd::folders`]) that is neither
//! blocklisted nor from a peer already tried for this task, and for a
//! single track enqueues only that track's file. Usenet takes the first
//! album release in tracklist order that is neither blocklisted nor
//! already tried by this task, and records its identity on the handle.
//! The worker journals the returned handle and polls it; on failover it
//! blocklists what the handle fetched and re-enqueues the task, which
//! walks to the next folder or release. Local faults are never
//! blocklisted.
//!
//! A task started from a manual search fetches the candidate the person
//! picked on its first attempt (see [`super::search_jobs`]), even one
//! outside the download settings, and marks that attempt's handle
//! `pinned`; failover then searches as usual. Each adapter also answers a
//! manual search with its ranked candidates, those outside the settings
//! last.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use unicode_normalization::UnicodeNormalization as _;

use super::client_error::ClientError;
use super::downloads::TrackPosition;
use super::downloads::journal::Journal;
use super::downloads::plan::ExpectedTrack;
use super::downloads::quarantine::{Blocklist, QUARANTINE_TTL_SECONDS, QuarantineReason};
use super::downloads::source_tag::SourceTag;
use super::downloads::sources::{
    DownloadSource, LeftoverCheck, Materialization, SourceError, SourceHandle, TransferProgress,
};
use super::downloads::store::{TaskOutcome, TaskRow};
use super::landing::ports::LandingLibrary;
use super::landing::specs::EditionMarkerSeverity;
use super::reason::Reason;
use super::search_jobs::candidates::{Candidate, CandidateRefusal, MAX_PER_SOURCE, Pin};
use super::search_jobs::{JobCandidatePlan, job_candidates};
use super::slskd::folders::{RankRequest, rank_listing};
use super::slskd::query::LadderStage;
use super::slskd::{EnqueueFile, ReqwestSlskdHttp, SlskdRepository};
use super::target::reasons::TrackReason;
use super::target::releases::{album_size_bound, order_releases, order_track_releases};
use super::target::soulseek::{self, SoulseekMiss};
use super::target::{SearchTarget, TargetError, Targets};
use super::usenet::indexer::{Indexer, IndexerQuery, IndexerSearch};
use super::usenet::newznab::{IndexerResult, usenet_identity};
use super::usenet::nzbget::NzbgetError;
use super::usenet::policy::{QualityTier, UsenetPolicy};
use super::usenet::queue::{UsenetClients, UsenetError, client_for_id};
use super::usenet::sabnzbd::{NzbGrab, SabnzbdError};
use droppedneedle_providers::RequestPriority;

mod leftovers;

/// How many offline peers one enqueue passes over before it waits like an
/// outage: each costs slskd a lookup on the Soulseek server.
const OFFLINE_PEERS_PER_PASS: usize = 5;

/// Live policy defense-in-depth check on a cached Soulseek candidate before
/// failover or tail enqueueing.
fn cached_soulseek_allowed(
    candidate: &Candidate,
    policy: &super::slskd::DownloadPolicy,
    held_tier: Option<crate::usenet::policy::QualityTier>,
) -> bool {
    use crate::landing::quality::RecipeFit;
    use crate::slskd::policy::search_tier;
    use droppedneedle_library::tags::{AudioFormat, format_for_extension};

    if policy.max_size_mb > 0 {
        let file_bytes: u64 = if !candidate.view.files.is_empty() {
            candidate
                .view
                .files
                .iter()
                .filter_map(|file| u64::try_from(file.size).ok())
                .fold(0_u64, u64::saturating_add)
        } else if let Pin::Soulseek { files, .. } = &candidate.pin {
            files
                .iter()
                .filter_map(|file| u64::try_from(file.size).ok())
                .fold(0_u64, u64::saturating_add)
        } else {
            0
        };
        let size_bytes = file_bytes.max(candidate.view.size_bytes);
        if size_bytes > policy.max_size_mb.saturating_mul(1024 * 1024) {
            return false;
        }
    }

    if !policy.ignored_terms.is_empty() || !policy.required_terms.is_empty() {
        let folder = match &candidate.pin {
            Pin::Soulseek { folder, .. } if !folder.is_empty() => folder.as_str(),
            _ => candidate.view.title.as_str(),
        };
        let haystack = if !candidate.view.files.is_empty() {
            super::slskd::folders::term_haystack(
                folder,
                candidate
                    .view
                    .files
                    .iter()
                    .map(|file| file.filename.as_str()),
            )
        } else if let Pin::Soulseek { files, .. } = &candidate.pin {
            super::slskd::folders::term_haystack(
                folder,
                files.iter().map(|file| file.filename.as_str()),
            )
        } else {
            super::slskd::folders::term_haystack(folder, std::iter::empty())
        };
        if crate::settings::has_ignored_term(&haystack, &policy.ignored_terms)
            || crate::settings::missing_required_term(&haystack, &policy.required_terms)
        {
            return false;
        }
    }

    let check_file = |extension: &str, bitrate: Option<i32>| -> bool {
        let Some(format) =
            format_for_extension(&extension.to_ascii_lowercase()).map(AudioFormat::as_str)
        else {
            return true;
        };
        if let Some(held) = held_tier
            && crate::slskd::folders::max_possible_tier(format, bitrate, None) <= held
        {
            return false;
        }
        if let Some(tier) = search_tier(format, bitrate, None)
            && !policy.in_band(tier)
        {
            return false;
        }
        policy.recipe_fit(format, bitrate, None, None) != RecipeFit::Outside
    };

    if !candidate.view.files.is_empty() {
        return candidate.view.files.iter().all(|file| {
            let ext = if file.extension.is_empty() {
                super::slskd::extension_from_filename(&file.filename)
            } else {
                file.extension.clone()
            };
            check_file(&ext, file.bitrate)
        });
    }
    if let Pin::Soulseek { files, .. } = &candidate.pin {
        return files.iter().all(|file| {
            let ext = super::slskd::extension_from_filename(&file.filename);
            check_file(&ext, None)
        });
    }
    false
}

/// A refused request or an answer of the wrong shape is the client
/// rejecting this request; a refused key, a missing item, a rate limit, an
/// outage or an offline peer leaves the client unavailable for now.
fn client_error(error: ClientError) -> SourceError {
    match &error {
        ClientError::BadRequest { .. } | ClientError::Decode { .. } => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        ClientError::Auth { .. }
        | ClientError::Redirected { .. }
        | ClientError::NotFound { .. }
        | ClientError::RateLimited { .. }
        | ClientError::Unavailable { .. }
        | ClientError::PeerOffline { .. } => SourceError::Unavailable(error.to_string()),
    }
}

fn usenet_error(error: UsenetError) -> SourceError {
    match error {
        UsenetError::Sabnzbd(error) => sab_error(error),
        UsenetError::Nzbget(error) => nzbget_error(error),
        // The person removed the client that took the job: nothing can
        // finish it, so the task moves on and is fetched again through the
        // client in use. Nothing counts against the release.
        UsenetError::ClientGone(_) => SourceError::rejected(Reason::MovedOn, error.to_string()),
    }
}

fn sab_error(error: SabnzbdError) -> SourceError {
    match error {
        SabnzbdError::Client(error) => client_error(error),
        SabnzbdError::RejectedNzb
        | SabnzbdError::RejectedNzbUrl
        | SabnzbdError::MissingNzbUrl
        | SabnzbdError::NzbGone
        | SabnzbdError::NzbTooLarge => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        SabnzbdError::NzbPaced { retry_after } => SourceError::Paced {
            detail: error.to_string(),
            retry_after,
        },
        SabnzbdError::Api(_)
        | SabnzbdError::NzbRefused { .. }
        | SabnzbdError::AmbiguousIdentity
        | SabnzbdError::HostNotWhitelisted => SourceError::Unavailable(error.to_string()),
    }
}

fn nzbget_error(error: NzbgetError) -> SourceError {
    match error {
        NzbgetError::Client(error) => client_error(error),
        NzbgetError::RejectedNzb
        | NzbgetError::RejectedNzbUrl
        | NzbgetError::MissingNzbUrl
        | NzbgetError::NzbGone
        | NzbgetError::NzbTooLarge => {
            SourceError::rejected(Reason::DownloadFailed, error.to_string())
        }
        NzbgetError::NzbPaced { retry_after } => SourceError::Paced {
            detail: error.to_string(),
            retry_after,
        },
        NzbgetError::Api(_) | NzbgetError::NzbRefused { .. } | NzbgetError::AmbiguousIdentity => {
            SourceError::Unavailable(error.to_string())
        }
    }
}

/// One source's live blocklist; a journal that cannot be read is a local
/// fault.
pub(super) async fn blocklist(
    journal: &Journal,
    source: &SourceTag,
) -> Result<Blocklist, SourceError> {
    journal
        .read_blocklist(source, journal.db().now_unix_f64())
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// What an automatic pick for `task` skips on one source: the blocklist
/// plus the copies a landing turned down for its album. A journal that
/// cannot be read is a local fault.
pub(super) async fn automatic_blocklist(
    journal: &Journal,
    task: &TaskRow,
    source: &SourceTag,
) -> Result<Blocklist, SourceError> {
    journal
        .read_automatic_blocklist(task, source, journal.db().now_unix_f64())
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// The releases a task's attempts on one source already fetched.
pub(super) async fn tried_releases(
    journal: &Journal,
    task_id: &str,
    source: &SourceTag,
) -> Result<HashSet<String>, SourceError> {
    journal
        .read_tried_releases(task_id, source)
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))
}

/// Read one task row or fail the fetch as rejected (a fetch for a task
/// that no longer exists must not look like a client outage).
async fn task_row(journal: &Arc<Journal>, task_id: &str) -> Result<TaskRow, SourceError> {
    let owned = task_id.to_owned();
    let lookup = owned.clone();
    journal
        .read_task(&lookup)
        .await
        .map_err(|error| SourceError::LocalFault(error.to_string()))?
        .ok_or_else(|| {
            SourceError::rejected(Reason::NoSource, format!("unknown download task {owned}"))
        })
}

/// A lookup may outlive its task. Check the journal again before adding a client job.
pub(crate) async fn check_before_enqueue(
    journal: &Arc<Journal>,
    task_id: &str,
) -> Result<(), SourceError> {
    if task_row(journal, task_id).await?.status.is_terminal() {
        return Err(SourceError::rejected(
            Reason::Cancelled,
            "task cancelled before enqueue",
        ));
    }
    Ok(())
}

/// The task's search target, or why it cannot be worked out yet.
pub(super) async fn resolve_target(
    targets: &Targets,
    task: &TaskRow,
) -> Result<SearchTarget, SourceError> {
    targets.target(task).await.map_err(|error| match error {
        TargetError::Unavailable(reason) => SourceError::Unavailable(reason.to_string()),
        TargetError::LocalFault(detail) => SourceError::LocalFault(detail),
    })
}

/// slskd behind the fetch seam.
pub struct SlskdSource {
    repo: Arc<SlskdRepository<ReqwestSlskdHttp>>,
    journal: Arc<Journal>,
    /// Each task's edition to rank against; single tracks are fetched as
    /// part of their album.
    targets: Arc<Targets>,
    /// Bytes the leftover sweep may read in one pass to compare copies.
    pub(crate) leftover_read_budget: u64,
}

impl SlskdSource {
    /// Adapter over a configured repository and the shared journal,
    /// ranking against each task's target.
    pub fn new(
        repo: Arc<SlskdRepository<ReqwestSlskdHttp>>,
        journal: Arc<Journal>,
        targets: Arc<Targets>,
    ) -> Self {
        Self {
            repo,
            journal,
            targets,
            leftover_read_budget: leftovers::LEFTOVER_READ_BUDGET,
        }
    }

    /// The handle's files, with the mount they must sit in.
    async fn landed_on_mount(
        &self,
        handle: &SourceHandle,
    ) -> Result<crate::landing::Landed, SourceError> {
        Ok(crate::landing::Landed {
            mounts: vec![self.repo.downloads_folder().clone()],
            files: self.locate_files(handle).await?,
        })
    }

    /// Where the handle's files sit on the downloads mount. Located from
    /// the mount alone (no transfer records needed), so a reimport after
    /// the client forgot the transfers still finds them. Files that cannot
    /// be located are left out; the landing reports them missing. The
    /// paths read are stored on the attempt, so its cleanup removes these
    /// files and never another attempt's numbered copy.
    pub async fn locate_files(
        &self,
        handle: &SourceHandle,
    ) -> Result<Vec<crate::landing::Reported>, SourceError> {
        let repo_handle =
            super::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone());
        let mut paths = Vec::new();
        // One entry per filename, in order; empty for a file not located.
        let mut read = Vec::with_capacity(handle.filenames.len());
        for (index, filename) in handle.filenames.iter().enumerate() {
            let size = handle.sizes.get(index).copied().filter(|size| *size > 0);
            let located = self
                .repo
                .get_file_path(&repo_handle, filename, size)
                .await
                .map_err(client_error)?;
            read.push(located.clone().unwrap_or_default());
            if let Some(path) = located {
                // Each located copy keeps the size advertised for it.
                paths.push(crate::landing::Reported {
                    path,
                    size: size.and_then(|size| u64::try_from(size).ok()),
                });
            }
        }
        // Handles enqueued before job names were given to slskd attempts
        // have none, and their cleanup locates the files as before. These
        // paths only steer cleanup, so a failed write never holds up the
        // landing: cleanup then uses an earlier read, or finds the files by
        // name as for an older attempt.
        if !handle.job_name.is_empty() {
            let job = handle.job_name.clone();
            let now = self.journal.db().now_unix_f64();
            if let Err(error) = self
                .journal
                .run("slskd.store_paths", move |store| {
                    store.store_paths(&SourceTag::Soulseek, &job, &read, now)
                })
                .await
            {
                tracing::warn!(
                    job = %handle.job_name,
                    %error,
                    "could not keep the paths a slskd landing read"
                );
            }
        }
        Ok(paths)
    }

    /// A manual search: the album's folders, ranked against the edition's
    /// tracklist the same way the automatic path ranks them, with folders
    /// outside the band or the recipe last. Blocklisted files are left out.
    async fn search_album(&self, target: &SearchTarget) -> Result<Vec<Candidate>, SourceError> {
        if !self.repo.is_configured() {
            return Ok(Vec::new());
        }
        let blocked = blocklist(&self.journal, &SourceTag::Soulseek).await?;
        let cooled_down_peers = self.repo.active_cooldown_peers();
        let request = RankRequest {
            tracklist: &target.tracklist,
            wanted: &[],
            single_track: false,
            artist_name: &target.artist,
            album_title: &target.album_title,
            edition_mode: target.edition_mode,
            cooled_down_peers: &cooled_down_peers,
            held_tier: target.held_tier,
        };
        let policy = self.repo.policy();
        let hits: Vec<_> = self
            .repo
            .search_album_until(
                &target.artist,
                &target.album_title,
                target.year,
                |accumulated, stage| {
                    let filtered: Vec<_> = accumulated
                        .iter()
                        .filter(|hit| !blocked.blocks_file(&hit.username, &hit.filename))
                        .cloned()
                        .collect();
                    let listed = rank_listing(&filtered, request, policy);
                    match stage {
                        LadderStage::Specific => listed.iter().any(|pick| {
                            !pick.out_of_band
                                && pick.refusals.is_empty()
                                && !pick.not_an_upgrade
                                && !pick.holds_nothing()
                                && !matches!(
                                    pick.edition_marker,
                                    Some(EditionMarkerSeverity::Hard(_))
                                )
                                && (pick.total == 0 || pick.coverage == pick.total)
                        }),
                        LadderStage::ArtistOnly => listed.iter().any(|pick| {
                            !pick.not_an_upgrade
                                && !pick.holds_nothing()
                                && !matches!(
                                    pick.edition_marker,
                                    Some(EditionMarkerSeverity::Hard(_))
                                )
                        }),
                    }
                },
            )
            .await
            .map_err(client_error)?
            .into_iter()
            .filter(|hit| !blocked.blocks_file(&hit.username, &hit.filename))
            .collect();
        Ok(rank_listing(&hits, request, policy)
            .into_iter()
            .filter(|pick| !pick.not_an_upgrade)
            .take(MAX_PER_SOURCE)
            .map(|pick| {
                Candidate::from_listed_folder(
                    pick,
                    policy,
                    &target.artist,
                    &target.album_title,
                    false,
                    target.held_tier,
                )
            })
            .collect())
    }
}

impl SlskdSource {
    async fn enqueue_pick(
        &self,
        task_id: &str,
        candidate_index: i64,
    ) -> Result<SourceHandle, SourceError> {
        if !self.repo.is_configured() {
            return Err(SourceError::Unavailable("slskd not configured".to_owned()));
        }
        let task = task_row(&self.journal, task_id).await?;
        let target = resolve_target(&self.targets, &task).await?;
        // Blocklisted peer/file pairs never re-enqueue, and neither does a
        // peer this task already tried: a failover walks to the best
        // remaining folder, so the list shrinking under quarantine never
        // skips a candidate. Nor does a copy a landing turned down for the
        // album, unless a person picked it.
        let blocked = automatic_blocklist(&self.journal, &task, &SourceTag::Soulseek).await?;
        let pin_blocked = if task.picked_by_person {
            blocklist(&self.journal, &SourceTag::Soulseek).await?
        } else {
            blocked.clone()
        };
        // A folder whose every file (name and size) was in a folder a landing
        // turned down for this album as the wrong album, or one this task's
        // own landing held as a weak match, is that copy again, from another
        // peer: it would end the same way. Only while that copy's files stay
        // blocklisted, so a manual retry clears it too. The wrong-album read
        // is skipped for a single track. A weak match is measured against the
        // editions this task checks, so only the task's own landings count
        // for it, a song's included.
        let mut copies = if target.track.is_none() {
            self.journal
                .read_wrong_album_copies(&task.release_group_mbid)
                .await
                .map_err(|error| SourceError::LocalFault(error.to_string()))?
        } else {
            Vec::new()
        };
        copies.extend(
            self.journal
                .read_weak_match_copies(task_id)
                .await
                .map_err(|error| SourceError::LocalFault(error.to_string()))?,
        );
        let mut turned_down_copies: Vec<HashSet<(String, i64)>> = Vec::new();
        for json in copies {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(handle)
                    if handle
                        .filenames
                        .iter()
                        .any(|file| blocked.blocks_file(&handle.username, file)) =>
                {
                    turned_down_copies.push(file_keys(
                        handle.filenames.iter().zip(handle.sizes.iter().copied()),
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(task_id, %error, "stored slskd handle does not decode");
                }
            }
        }
        let turned_down = |keys: &HashSet<(String, i64)>| {
            !keys.is_empty() && turned_down_copies.iter().any(|copy| keys.is_subset(copy))
        };
        let mut tried = Vec::new();
        for json in self
            .journal
            .read_source_handles(task_id, &SourceTag::Soulseek)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?
        {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(handle) => tried.push(handle.username),
                Err(error) => {
                    tracing::warn!(task_id, %error, "stored slskd handle does not decode");
                }
            }
        }
        // After a short landing, the next peer is asked only for the tracks
        // still missing. With the edition's tracklist
        // the folder ranker pairs files to those positions; without one,
        // files are kept by the position their name gives, or kept when it
        // gives none.
        let missing = self
            .journal
            .read("downloads.missing_positions", {
                let task_id = task_id.to_owned();
                move |store| store.missing_positions(&task_id)
            })
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        let mut target = target;
        let refill = target.track.is_none() && !missing.is_empty();
        let missing = if refill {
            missing
        } else if target.track.is_none() && target.tracklist.is_empty() {
            // "Get missing tracks" while MusicBrainz is down: the wanted
            // positions are matched by file name, as a refill does.
            std::mem::take(&mut target.wanted)
                .into_iter()
                .map(|at| (at.disc, at.track))
                .collect()
        } else {
            missing
        };
        let by_name = target.track.is_none() && target.tracklist.is_empty() && !missing.is_empty();
        if refill && !by_name {
            target.wanted = missing
                .iter()
                .map(|&(disc, track)| TrackPosition { disc, track })
                .collect();
        }
        let can_reuse_failover = !refill
            && !by_name
            && target.wanted.is_empty()
            && target.track.is_none()
            && !(self.repo.policy().policy_revision.is_none()
                && self.repo.policy().has_narrow_flac_recipe());
        let filter_cached = |candidates: Vec<Candidate>| -> Vec<Vec<EnqueueFile>> {
            let mut out = Vec::new();
            for candidate in candidates {
                let Pin::Soulseek {
                    username, files, ..
                } = &candidate.pin
                else {
                    continue;
                };
                if tried.contains(username) {
                    continue;
                }
                if !cached_soulseek_allowed(&candidate, self.repo.policy(), target.held_tier) {
                    continue;
                }
                let kept: Vec<EnqueueFile> = files
                    .iter()
                    .filter(|file| !blocked.blocks_file(username, &file.filename))
                    .map(|file| EnqueueFile {
                        username: username.clone(),
                        filename: file.filename.clone(),
                        size: file.size,
                    })
                    .collect();
                if kept.is_empty()
                    || turned_down(&file_keys(
                        kept.iter().map(|file| (&file.filename, file.size)),
                    ))
                {
                    continue;
                }
                out.push(kept);
            }
            out
        };
        // The folder picked from a manual search goes first, minus any file
        // blocklisted since. A pin the search review took by itself is
        // checked against the turned-down copies too; a person's pick is
        // not. Fresh cached failover candidates (and a review pick's tail)
        // are walked before falling back to a live search.
        let plan = job_candidates(
            &self.journal,
            &task,
            &SourceTag::Soulseek,
            candidate_index,
            self.repo.policy().policy_revision,
        )
        .await;
        let mut cached_queue: Vec<(Vec<EnqueueFile>, bool)> = Vec::new();
        match plan {
            JobCandidatePlan::Pinned { pin, tail } => {
                let picked: Vec<EnqueueFile> = match pin {
                    Pin::Soulseek {
                        username, files, ..
                    } => files
                        .into_iter()
                        .filter(|file| !pin_blocked.blocks_file(&username, &file.filename))
                        .map(|file| EnqueueFile {
                            username: username.clone(),
                            filename: file.filename,
                            size: file.size,
                        })
                        .collect(),
                    Pin::Release { .. } => Vec::new(),
                };
                let picked = if !task.picked_by_person
                    && turned_down(&file_keys(
                        picked.iter().map(|file| (&file.filename, file.size)),
                    )) {
                    Vec::new()
                } else {
                    picked
                };
                if !picked.is_empty() {
                    cached_queue.push((picked, true));
                }
                if !task.picked_by_person && can_reuse_failover {
                    for files in filter_cached(tail) {
                        cached_queue.push((files, false));
                    }
                }
            }
            JobCandidatePlan::CachedFailover(candidates) if can_reuse_failover => {
                for files in filter_cached(candidates) {
                    cached_queue.push((files, false));
                }
            }
            JobCandidatePlan::CachedFailover(_) | JobCandidatePlan::LiveSearch => {}
        }
        let use_cached = !cached_queue.is_empty();
        let choices = if use_cached {
            Vec::new()
        } else {
            let keep = |hit: &super::slskd::SearchResult| {
                !blocked.blocks_file(&hit.username, &hit.filename) && !tried.contains(&hit.username)
            };
            soulseek::choose(self.repo.as_ref(), &target, keep)
                .await
                .map_err(|miss| match miss {
                    SoulseekMiss::Search(error) => client_error(error),
                    SoulseekMiss::Nothing { reason, detail } => {
                        SourceError::rejected(reason, detail)
                    }
                })?
        }
        .into_iter()
        .filter(|choice| {
            !turned_down(&file_keys(
                choice
                    .pick
                    .files
                    .iter()
                    .map(|hit| (&hit.filename, hit.size)),
            ))
        })
        .collect::<Vec<_>>();
        if !use_cached && choices.is_empty() {
            return Err(SourceError::rejected(
                Reason::NoSource,
                "slskd has only copies that were already turned down",
            ));
        }
        let mut cached_queue = cached_queue.into_iter();
        let mut choices = choices.into_iter();
        // A person's pick is asked as it is. Otherwise a peer slskd finds
        // offline passes to the next folder of the same search or cached list.
        let mut offline: Vec<String> = Vec::new();
        let mut lone_reason = None;
        let (payload, handle, pinned_pick) = loop {
            let (payload, attempt_pinned): (Vec<EnqueueFile>, bool) = if use_cached {
                let Some((files, is_pinned)) = cached_queue.find(|(files, is_pinned)| {
                    (task.picked_by_person && *is_pinned)
                        || files
                            .first()
                            .is_some_and(|file| !offline.contains(&file.username))
                }) else {
                    return Err(SourceError::Unavailable(format!(
                        "no online slskd peer with this release is left ({} offline)",
                        offline.len()
                    )));
                };
                (files, is_pinned)
            } else {
                let Some(choice) = choices.find(|choice| !offline.contains(&choice.pick.username))
                else {
                    return Err(SourceError::Unavailable(format!(
                        "no online slskd peer with this release is left ({} offline)",
                        offline.len()
                    )));
                };
                lone_reason = choice.lone_reason;
                let files = choice
                    .pick
                    .files
                    .into_iter()
                    .filter(|hit| {
                        !by_name
                            || crate::landing::matching::position_in_name(&hit.filename)
                                .is_none_or(|position| missing.contains(&position))
                    })
                    .map(|hit| EnqueueFile {
                        username: hit.username,
                        filename: hit.filename,
                        size: hit.size,
                    })
                    .collect();
                (files, false)
            };
            let Some(peer) = payload.first().map(|file| file.username.clone()) else {
                // Past an offline peer that may hold the missing tracks,
                // another folder lacking them says nothing: look on, and
                // wait if none is left, rather than end the task.
                if !offline.is_empty() {
                    continue;
                }
                return Err(SourceError::rejected(
                    Reason::NoSource,
                    "slskd's best remaining peer has none of the missing tracks",
                ));
            };
            check_before_enqueue(&self.journal, task_id).await?;
            let manual_pin = task.picked_by_person && attempt_pinned;
            match self.repo.enqueue(&payload).await {
                Ok(handle) => break (payload, handle, attempt_pinned),
                Err(error @ ClientError::PeerOffline { .. }) => {
                    self.repo.record_peer_cooldown(&peer);
                    if !manual_pin && offline.len() < OFFLINE_PEERS_PER_PASS {
                        tracing::info!(
                            task_id,
                            %peer,
                            "slskd peer is offline; trying the next folder"
                        );
                        offline.push(peer);
                    } else {
                        return Err(client_error(error));
                    }
                }
                Err(error) => return Err(client_error(error)),
            }
        };
        if let Some(reason) = lone_reason {
            self.targets.record_lone_track(&task, reason);
        }
        let advertised: HashMap<&str, i64> = payload
            .iter()
            .map(|file| (file.filename.as_str(), file.size))
            .collect();
        let sizes = handle
            .filenames
            .iter()
            .map(|name| advertised.get(name.as_str()).copied().unwrap_or(0))
            .collect();
        Ok(SourceHandle {
            sizes,
            // Names this attempt alone, so its landing's paths are stored
            // on it and its cleanup reads them back.
            job_name: format!("slskd-{}", uuid::Uuid::new_v4().simple()),
            username: handle.username,
            filenames: handle.filenames,
            pinned: pinned_pick,
            enqueued_at_ms: Some(self.journal.db().clock().now_ms()),
            ..SourceHandle::new(SourceTag::Soulseek)
        })
    }

    async fn progress(&self, handle: &SourceHandle) -> Result<TransferProgress, SourceError> {
        let repo_handle =
            super::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone())
                .with_sizes(handle.sizes.clone())
                .with_enqueued_at_ms(handle.enqueued_at_ms);
        let status = self
            .repo
            .get_status(&repo_handle)
            .await
            .map_err(client_error)?;

        if status.status != "completed"
            && !status.has_active_transfer
            && handle.sizes.len() == handle.filenames.len()
        {
            let is_audio = |filename: &str| {
                droppedneedle_library::tags::format_for_extension(
                    &super::slskd::extension_from_filename(filename),
                )
                .is_some()
            };
            let audio_entries: Vec<(&str, i64)> = handle
                .filenames
                .iter()
                .zip(handle.sizes.iter().copied())
                .filter(|(name, _)| is_audio(name))
                .map(|(name, size)| (name.as_str(), size))
                .collect();
            let missing_records = status.audio_matched < status.files_total
                && status.files_failed == 0
                && status.files_completed == status.audio_matched;
            if status.files_total > 0
                && audio_entries.len() == status.files_total
                && audio_entries.iter().all(|(_, size)| *size > 0)
                && missing_records
            {
                let mut resolved_paths: HashSet<PathBuf> =
                    HashSet::with_capacity(audio_entries.len());
                let mut all_verified = true;
                for &(filename, expected_size) in &audio_entries {
                    match self
                        .repo
                        .get_file_path_exact(&repo_handle, filename, expected_size)
                        .await
                    {
                        Ok(Some(path)) => {
                            if !resolved_paths.insert(path) {
                                all_verified = false;
                                break;
                            }
                        }
                        Ok(None) => {
                            all_verified = false;
                            break;
                        }
                        Err(error) => {
                            tracing::debug!(
                                peer = %handle.username,
                                %error,
                                "slskd disk verification error; failing closed"
                            );
                            all_verified = false;
                            break;
                        }
                    }
                }
                if all_verified && resolved_paths.len() == audio_entries.len() {
                    tracing::info!(
                        peer = %handle.username,
                        files = audio_entries.len(),
                        "slskd transfers cleared; verified all audio files on disk"
                    );
                    let total_bytes: u64 = audio_entries
                        .iter()
                        .map(|(_, size)| *size as u64)
                        .fold(0_u64, u64::saturating_add);
                    let audio_count = u32::try_from(audio_entries.len()).unwrap_or(u32::MAX);
                    return Ok(TransferProgress {
                        all_terminal: true,
                        all_succeeded: true,
                        has_active_transfer: false,
                        downloaded_bytes: total_bytes,
                        succeeded_filenames: audio_entries
                            .into_iter()
                            .map(|(name, _)| name.to_owned())
                            .collect(),
                        queue_position_start: None,
                        queue_position_end: None,
                        total_bytes: Some(total_bytes),
                        files_total: audio_count,
                        files_completed: audio_count,
                        files_failed: 0,
                        queued_at_client: false,
                    });
                }
            }
        }

        let all_terminal = matches!(status.status.as_str(), "completed" | "partial" | "failed");
        Ok(TransferProgress {
            all_terminal,
            all_succeeded: status.status == "completed",
            has_active_transfer: status.has_active_transfer,
            downloaded_bytes: status.bytes_downloaded.max(0) as u64,
            succeeded_filenames: status.succeeded_filenames,
            queue_position_start: status.queue_position_start,
            queue_position_end: status.queue_position_end,
            total_bytes: (status.bytes_total > 0).then_some(status.bytes_total as u64),
            files_total: u32::try_from(status.files_total).unwrap_or(u32::MAX),
            files_completed: u32::try_from(status.files_completed).unwrap_or(u32::MAX),
            files_failed: u32::try_from(status.files_failed).unwrap_or(u32::MAX),
            queued_at_client: false,
        })
    }

    async fn discard_records(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let repo_handle =
            super::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone())
                .with_enqueued_at_ms(handle.enqueued_at_ms);
        if handle.filenames.is_empty() {
            return self
                .repo
                .discard_client_artifacts(&repo_handle)
                .await
                .map_err(client_error);
        }

        let status = self
            .repo
            .get_status(&repo_handle)
            .await
            .map_err(client_error)?;
        if status.has_active_transfer {
            self.repo
                .abort_active(&repo_handle)
                .await
                .map_err(client_error)?;
        }
        if status.matched_transfers > 0 && status.succeeded_filenames.is_empty() {
            return self
                .repo
                .discard_client_artifacts(&repo_handle)
                .await
                .map_err(client_error);
        }

        let downloads_folder = self.repo.downloads_folder().clone();
        let username = handle.username.clone();
        let filter_to_succeeded = status.matched_transfers > 0 && !status.has_active_transfer;
        let files = slskd_cleanup_files(
            handle,
            filter_to_succeeded,
            &status.succeeded_filenames,
            &status.succeeded_endings,
        );
        // The paths this attempt's landing read, by filename. Empty entries
        // (files landing failed to locate) are omitted so discard can still
        // clean up a uniquely attributed numbered copy without guessing plain
        // files.
        let read: Option<HashMap<String, PathBuf>> = if handle.job_name.is_empty() {
            None
        } else {
            self.journal
                .read_stored_paths(&SourceTag::Soulseek, &handle.job_name)
                .await
                .map_err(|error| SourceError::LocalFault(error.to_string()))?
                .map(|paths| {
                    handle
                        .filenames
                        .iter()
                        .cloned()
                        .zip(paths)
                        .filter(|(_, path)| !path.as_os_str().is_empty())
                        .collect()
                })
        };

        // Always protect files referenced by active or preserved sibling
        // Soulseek attempts (exact peer+path, shared `{mount}/{leaf_dir}/{basename}`
        // layout, and any exact materialized path recorded by a sibling), while
        // still allowing this attempt to delete a uniquely attributed slskd
        // numbered copy (`{stem}_{ticks}{ext}`) that no live sibling recorded.
        let mut protected_exact: HashSet<(String, String)> = HashSet::new();
        let mut protected_leaf: HashMap<String, HashSet<String>> = HashMap::new();
        let mut sibling_paths: Vec<PathBuf> = Vec::new();
        let mut sibling_paths_unreadable = false;
        let siblings = self
            .journal
            .read_active_slskd_handles(&handle.job_name)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        for (json, paths_json) in siblings {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(sib) => {
                    let sib_user = sib.username.trim().to_lowercase();
                    for f in &sib.filenames {
                        protected_exact.insert((
                            sib_user.clone(),
                            super::slskd::repository::exact_transfer_path(f),
                        ));
                        if let Some((leaf_dir, basename)) = remote_leaf_key(f) {
                            protected_leaf.entry(basename).or_default().insert(leaf_dir);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "active slskd sibling handle does not decode");
                }
            }
            if !paths_json.is_empty() && paths_json != "[]" {
                match serde_json::from_str::<Vec<PathBuf>>(&paths_json) {
                    Ok(paths) => {
                        sibling_paths.extend(
                            paths
                                .into_iter()
                                .filter(|path| !path.as_os_str().is_empty()),
                        );
                    }
                    Err(error) => {
                        sibling_paths_unreadable = true;
                        tracing::warn!(
                            %error,
                            "active slskd sibling materialized paths do not decode"
                        );
                    }
                }
            }
        }
        let username_lower = username.trim().to_lowercase();

        let removed = tokio::task::spawn_blocking(move || -> Result<(), std::io::Error> {
            let real_mount = match downloads_folder.resolve() {
                Ok(real) => real,
                Err(crate::landing::confine::FolderFault::Unresolved) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "slskd downloads folder could not be resolved",
                    ));
                }
                Err(crate::landing::confine::FolderFault::Link) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "slskd downloads subfolder is a symbolic link",
                    ));
                }
            };
            let locator = super::slskd::Locator::new(downloads_folder.clone(), None);
            let mounts = [downloads_folder];
            let folders = [real_mount.clone()];
            let mut protected_paths: HashSet<PathBuf> = HashSet::with_capacity(sibling_paths.len());
            for path in sibling_paths {
                if let crate::landing::confine::Place::Inside(resolved) =
                    crate::landing::confine::place(&path, &mounts)
                {
                    protected_paths.insert(resolved);
                }
                protected_paths.insert(path);
            }
            let mut parents: HashSet<PathBuf> = HashSet::new();

            for (filename, size, ending) in &files {
                let owned_by_sibling = protected_exact.contains(&(
                    username_lower.clone(),
                    super::slskd::repository::exact_transfer_path(filename),
                )) || remote_leaf_key(filename)
                    .is_some_and(|key| is_leaf_protected(&protected_leaf, &key));
                let located = if let Some(path) = read.as_ref().and_then(|map| map.get(filename)) {
                    if protected_paths.contains(path) {
                        continue;
                    }
                    let is_numbered_copy = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .and_then(super::slskd::locate::without_number_suffix)
                        .is_some();
                    if owned_by_sibling && (sibling_paths_unreadable || !is_numbered_copy) {
                        continue;
                    }
                    Some(path.clone())
                } else {
                    if owned_by_sibling {
                        continue;
                    }
                    match (*ending, *size) {
                        (Some(super::slskd::repository::EndingState::AmbiguousOrStale), _) => None,
                        (
                            Some(super::slskd::repository::EndingState::Unique(ended_at_ms)),
                            Some(bytes),
                        ) => match locator.locate_numbered_copy(
                            &username,
                            filename,
                            bytes,
                            ended_at_ms,
                        )? {
                            super::slskd::locate::NumberedCopyLookup::Hit(path) => Some(path),
                            super::slskd::locate::NumberedCopyLookup::Ambiguous => None,
                            super::slskd::locate::NumberedCopyLookup::NotFound => {
                                if read.is_none() {
                                    locator.locate_for_removal(&username, filename, *size)?
                                } else {
                                    None
                                }
                            }
                        },
                        (Some(super::slskd::repository::EndingState::Unique(_)), None)
                        | (None, _) => {
                            if read.is_none() {
                                locator.locate_for_removal(&username, filename, *size)?
                            } else {
                                None
                            }
                        }
                    }
                };
                let Some(located) = located else {
                    continue;
                };
                let crate::landing::confine::Place::Inside(resolved) =
                    crate::landing::confine::place(&located, &mounts)
                else {
                    continue;
                };
                if protected_paths.contains(&resolved) {
                    continue;
                }
                if disk_leaf_key(&resolved, &real_mount)
                    .is_some_and(|key| is_leaf_protected(&protected_leaf, &key))
                {
                    continue;
                }
                let expected_size = size.and_then(|bytes| u64::try_from(bytes).ok());
                if crate::landing::confine::remove_beneath_if_size(
                    &folders,
                    &resolved,
                    expected_size,
                )? && let Some(parent) = resolved.parent()
                {
                    parents.insert(parent.to_path_buf());
                }
            }

            let mut parent_dirs: Vec<PathBuf> = parents.into_iter().collect();
            parent_dirs.sort_by(|left, right| {
                right
                    .components()
                    .count()
                    .cmp(&left.components().count())
                    .then_with(|| left.cmp(right))
            });
            for parent in parent_dirs {
                let mut current = parent;
                for _ in 0..3 {
                    if current == real_mount || !current.starts_with(&real_mount) {
                        break;
                    }
                    match crate::landing::confine::remove_dir_beneath(&folders, &current) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error)
                            if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                                || matches!(
                                    error.raw_os_error(),
                                    Some(libc::ENOTEMPTY | libc::EEXIST)
                                ) =>
                        {
                            break;
                        }
                        Err(error) => {
                            tracing::debug!(
                                path = %current.display(),
                                %error,
                                "could not remove empty slskd parent folder"
                            );
                            break;
                        }
                    }
                    let Some(next) = current.parent() else {
                        break;
                    };
                    current = next.to_path_buf();
                }
            }
            Ok(())
        })
        .await;

        match removed {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(SourceError::LocalFault(format!(
                    "failed to remove completed slskd files: {error}"
                )));
            }
            Err(error) => {
                return Err(SourceError::LocalFault(format!(
                    "slskd file cleanup task failed: {error}"
                )));
            }
        }

        self.repo
            .discard_client_artifacts(&repo_handle)
            .await
            .map_err(client_error)
    }

    async fn abort_job(&self, handle: &SourceHandle) -> Result<bool, SourceError> {
        let repo_handle =
            super::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone());
        self.repo
            .abort_active(&repo_handle)
            .await
            .map_err(client_error)
    }
}

/// Normalized `(leaf_dir, basename)` key for cross-peer sibling protection
/// under slskd's default `{mount}/{leaf_dir}/{basename}` layout.
fn remote_leaf_key(remote_filename: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = remote_filename
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let basename = *parts.last()?;
    let leaf_dir = if parts.len() >= 2 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    Some((
        leaf_dir.nfc().collect::<String>().to_lowercase(),
        basename.nfc().collect::<String>().to_lowercase(),
    ))
}

/// Normalized `(leaf_dir, basename)` key for a resolved on-disk path beneath
/// `mount`.
fn disk_leaf_key(resolved: &Path, mount: &Path) -> Option<(String, String)> {
    let basename = resolved.file_name()?.to_str()?;
    let leaf_dir = resolved
        .parent()
        .filter(|parent| *parent != mount)
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("");
    Some((
        leaf_dir.nfc().collect::<String>().to_lowercase(),
        basename.nfc().collect::<String>().to_lowercase(),
    ))
}

/// True when `(leaf_dir, basename)` matches any protected sibling under the
/// same basename, including slskd illegal-character folder sanitization.
fn is_leaf_protected(
    protected_leaf: &HashMap<String, HashSet<String>>,
    (leaf_dir, basename): &(String, String),
) -> bool {
    let Some(folders) = protected_leaf.get(basename) else {
        return false;
    };
    folders.contains(leaf_dir)
        || (!leaf_dir.is_empty()
            && folders.iter().any(|sib| {
                !sib.is_empty() && super::slskd::locate::same_folder_name(leaf_dir, sib)
            }))
}

impl DownloadSource for SlskdSource {
    fn tag(&self) -> SourceTag {
        SourceTag::Soulseek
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
        Box::pin(self.landed_on_mount(handle))
    }

    fn discard<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.discard_records(handle))
    }

    fn abort<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.abort_job(handle))
    }

    fn note_attempt_failure(&self, handle: &SourceHandle, reason: Reason) {
        if matches!(
            reason,
            Reason::Stalled
                | Reason::SourceFailed
                | Reason::Deadline
                | Reason::QueueTimeout
                | Reason::NeverStarted
                | Reason::DownloadFailed
                | Reason::QueueGaveWay
                | Reason::MovedOn
        ) && !handle.username.is_empty()
        {
            self.repo.record_peer_cooldown(&handle.username);
        }
    }

    fn sweep_leftovers<'a>(
        &'a self,
        settled: &'a [SourceHandle],
        claimed: &'a [SourceHandle],
        claimed_paths: &'a [PathBuf],
    ) -> BoxFuture<'a, Vec<LeftoverCheck>> {
        Box::pin(self.remove_leftover_copies(settled, claimed, claimed_paths))
    }
}

/// Each file as its name in the folder (after the last `\` or `/`) and its
/// advertised size, leaving out files with no size.
fn file_keys<'a>(files: impl Iterator<Item = (&'a String, i64)>) -> HashSet<(String, i64)> {
    files
        .filter(|(_, size)| *size > 0)
        .map(|(name, size)| {
            let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
            (base.to_owned(), size)
        })
        .collect()
}

/// Build the deduplicated `(filename, positive_size, ending)` list to clean up
/// from disk for a slskd handle. When `filter_to_succeeded` is true (a
/// non-active batch whose transfers are still present in slskd), only files
/// confirmed as succeeded are kept so never-downloaded files in a partial
/// batch are never hunted on disk.
fn slskd_cleanup_files(
    handle: &SourceHandle,
    filter_to_succeeded: bool,
    succeeded_filenames: &[String],
    succeeded_endings: &HashMap<String, super::slskd::repository::EndingState>,
) -> Vec<(
    String,
    Option<i64>,
    Option<super::slskd::repository::EndingState>,
)> {
    use super::slskd::repository::EndingState;
    use unicode_normalization::UnicodeNormalization as _;

    let exact_key = |value: &str| value.replace('\\', "/");
    let nfc_key = |value: &str| exact_key(value).nfc().collect::<String>();

    let mut deduped: Vec<(String, Option<i64>)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for (index, filename) in handle.filenames.iter().enumerate() {
        let size = handle.sizes.get(index).copied().filter(|size| *size > 0);
        if let Some(&existing) = index_by_name.get(filename) {
            if deduped[existing].1.is_none() && size.is_some() {
                deduped[existing].1 = size;
            }
        } else {
            index_by_name.insert(filename.clone(), deduped.len());
            deduped.push((filename.clone(), size));
        }
    }

    let succeeded_exact: HashSet<String> = succeeded_filenames
        .iter()
        .map(|name| exact_key(name))
        .collect();
    let mut succeeded_nfc: HashMap<String, HashSet<String>> = HashMap::new();
    for name in succeeded_filenames {
        let exact = exact_key(name);
        succeeded_nfc
            .entry(nfc_key(name))
            .or_default()
            .insert(exact);
    }
    let mut ending_nfc = succeeded_nfc.clone();
    for exact in succeeded_endings.keys() {
        ending_nfc
            .entry(exact.nfc().collect::<String>())
            .or_default()
            .insert(exact.clone());
    }

    deduped
        .into_iter()
        .filter(|(filename, _)| {
            if !filter_to_succeeded {
                return true;
            }
            let exact = exact_key(filename);
            if succeeded_exact.contains(&exact) {
                return true;
            }
            succeeded_nfc
                .get(&nfc_key(filename))
                .is_some_and(|spellings| spellings.len() == 1)
        })
        .map(|(filename, size)| {
            let exact = exact_key(&filename);
            let nfc = nfc_key(&filename);
            let ending = if ending_nfc.get(&nfc).is_some_and(|s| s.len() > 1) {
                Some(EndingState::AmbiguousOrStale)
            } else if let Some(&state) = succeeded_endings.get(&exact) {
                Some(state)
            } else {
                ending_nfc
                    .get(&nfc)
                    .and_then(|spellings| spellings.iter().next())
                    .and_then(|only| succeeded_endings.get(only).copied())
            };
            (filename, size, ending)
        })
        .collect()
}

/// The queue's correlation handle for one journaled handle.
fn queue_handle(handle: &SourceHandle) -> super::usenet::sabnzbd::TaskHandle {
    super::usenet::sabnzbd::TaskHandle {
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
        return super::downloads::orphans::job_name_parts(dir_name).is_some();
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
        let probe = super::usenet::sabnzbd::TaskHandle {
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
        adds: &super::usenet::queue::UsenetQueue,
        task: &TaskRow,
        job_name: &str,
        hit: &IndexerResult,
        category: Option<&str>,
    ) -> Result<super::usenet::sabnzbd::TaskHandle, UsenetError> {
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

/// Orphan ownership over the download journal, plus the library for the
/// state of the writes that put a task's files in place.
pub struct JournalOwnership {
    journal: Arc<Journal>,
    library: Arc<dyn LandingLibrary>,
}

impl JournalOwnership {
    /// Ownership lookups over the shared journal, asking `library` about
    /// the writes behind a task.
    pub fn new(journal: Arc<Journal>, library: Arc<dyn LandingLibrary>) -> Self {
        Self { journal, library }
    }

    /// True when any attempt journal still references this job.
    pub async fn has_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> Result<bool, SourceError> {
        // SABnzbd renames colliding complete-dir entries `<job>.<N>`; the
        // journal keeps the unsuffixed name, so strip the suffix first.
        let journal_name = job_name
            .rsplit_once('.')
            .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
            .map(|(head, _)| head)
            .unwrap_or(job_name)
            .to_owned();
        let source = source.to_owned();
        let task_id = task_id.to_owned();
        self.journal
            .read_cleanup_debt(&source, &task_id, &journal_name)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))
    }

    /// Owning task status, when the task row still exists.
    pub async fn task_status(&self, task_id: &str) -> Result<Option<String>, SourceError> {
        let task_id = task_id.to_owned();
        self.journal
            .read_task(&task_id)
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))
            .map(|row| row.map(|task| task.status.as_str().to_owned()))
    }

    /// True when every publisher bundle for the task settled (or none exist).
    /// A journal that cannot be asked is not settled: the folder stays.
    pub async fn bundles_settled(&self, task_id: &str) -> Result<bool, SourceError> {
        match self.library.publish_settled(task_id).await {
            Ok(settled) => Ok(settled),
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "publish journal unreadable; the download folder is kept"
                );
                Ok(false)
            }
        }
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

async fn list_usenet_releases(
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

struct UsenetCandidates {
    allowed: Vec<IndexerResult>,
    refused: Vec<IndexerResult>,
    not_upgrade: Vec<IndexerResult>,
    complete: bool,
}

fn partition_candidates(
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
            super::landing::specs::preflight_edition_marker(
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

#[cfg(test)]
async fn usenet_candidates(
    indexers: &[Arc<dyn Indexer>],
    policy: &UsenetPolicy,
    now: f64,
    query: &IndexerQuery<'_>,
    target: &SearchTarget,
) -> UsenetCandidates {
    let search = list_usenet_releases(
        indexers,
        policy,
        now,
        query,
        RequestPriority::BackgroundSync,
    )
    .await;
    partition_candidates(search, policy, query, target)
}

#[cfg(test)]
async fn pick_usenet_releases(
    indexers: &[Arc<dyn Indexer>],
    policy: &UsenetPolicy,
    now: f64,
    target: &SearchTarget,
    blocked: &Blocklist,
    tried: &HashSet<String>,
) -> Result<(Vec<IndexerResult>, Option<TrackReason>), Reason> {
    let usable = |hit: &IndexerResult| {
        let identity = usenet_identity(&hit.usenet.title, hit.usenet.size_bytes);
        !blocked.blocks(&identity) && !tried.contains(&identity)
    };
    let mut album_hits = if target.has_album() {
        usenet_candidates(indexers, policy, now, &IndexerQuery::Album(target), target).await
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
        .filter(usable)
        .collect();
    if !albums.is_empty() {
        return Ok((albums, None));
    }
    let miss = |pool: &UsenetCandidates| {
        if pool.refused.iter().any(usable) {
            Reason::NothingAllowed
        } else if !pool.complete {
            Reason::SourceUnanswered
        } else if pool.not_upgrade.iter().any(usable) {
            Reason::NoBetterCopy
        } else {
            Reason::NoSource
        }
    };
    let Some(track) = target.track.as_ref() else {
        return Err(miss(&album_hits));
    };
    let track_hits = usenet_candidates(
        indexers,
        policy,
        now,
        &IndexerQuery::Track {
            artist: &track.artist,
            title: &track.title,
            duration_seconds: track.duration_seconds,
        },
        target,
    )
    .await;
    album_hits.complete &= track_hits.complete;
    album_hits.refused.extend(track_hits.refused);
    album_hits.not_upgrade.extend(track_hits.not_upgrade);
    let found: Vec<IndexerResult> = track_hits.allowed.into_iter().filter(usable).collect();
    if found.is_empty() {
        return Err(miss(&album_hits));
    }
    let found = order_track_releases(found, track);
    let reason = match (track.no_album, album_count) {
        (Some(reason), _) => reason,
        (None, 0) => TrackReason::NoAlbumRelease,
        (None, _) => TrackReason::AlbumReleasesExhausted,
    };
    Ok((found, Some(reason)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edition::EditionMode;
    use crate::target::TrackWant;
    use crate::usenet::newznab::UsenetRelease;

    struct StaticIndexer {
        album_hits: Vec<IndexerResult>,
        track_hits: Vec<IndexerResult>,
        complete: bool,
    }

    impl Indexer for StaticIndexer {
        fn search<'a>(
            &'a self,
            query: &'a IndexerQuery<'a>,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, IndexerSearch> {
            let hits = match query {
                IndexerQuery::Album(_) => self.album_hits.clone(),
                IndexerQuery::Track { .. } => self.track_hits.clone(),
            };
            let complete = self.complete;
            Box::pin(async move { IndexerSearch { hits, complete } })
        }
    }

    fn hit(title: &str, category_ids: &[i32]) -> IndexerResult {
        IndexerResult {
            source: SourceTag::Usenet,
            usenet: UsenetRelease {
                indexer_id: "idx".to_owned(),
                indexer_name: "Idx".to_owned(),
                guid: title.to_owned(),
                title: title.to_owned(),
                nzb_url: "http://idx.invalid/nzb".to_owned(),
                size_bytes: 300_000_000,
                category_ids: category_ids.to_vec(),
                grabs: None,
                files: None,
                usenet_date: None,
                password: 0,
            },
        }
    }

    fn base_target() -> SearchTarget {
        SearchTarget {
            artist: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            release_group_mbid: String::new(),
            year: Some(1994),
            tracklist: Vec::new(),
            barcode: None,
            wanted: Vec::new(),
            track: None,
            edition_mode: EditionMode::Pinned,
            tracklist_unread: false,
            is_upgrade: false,
            held_tier: None,
        }
    }

    #[tokio::test]
    async fn edition_markers_hard_excluded_before_album_count_and_refusals() {
        let policy = UsenetPolicy::v2_defaults();
        let blocked = Blocklist::default();
        let tried = HashSet::new();

        // Ten four-minute tracks: the album can weigh 5,529,600,000 bytes.
        let sized = |title: &str, bytes: u64| {
            let mut hit = hit(title, &[3040]);
            hit.usenet.size_bytes = bytes;
            hit
        };
        let mut timed = base_target();
        timed.tracklist = (1..=10)
            .map(|number| ExpectedTrack {
                track_number: number,
                disc_number: 1,
                duration_seconds: Some(240.0),
                recording_mbid: None,
                title: None,
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect();

        // Single-track fallback records NoAlbumRelease (not AlbumReleasesExhausted)
        // when only [Discography] / [Karaoke] album releases existed. Of the
        // track's own releases the discography is larger than the album can be
        // and goes; the rest are ordered by size against the track's length.
        let track_indexer: Arc<dyn Indexer> = Arc::new(StaticIndexer {
            album_hits: vec![
                hit("Portishead - Dummy [Discography] [FLAC]", &[3040]),
                hit("Portishead - Dummy [Karaoke] [FLAC]", &[3040]),
            ],
            track_hits: vec![
                sized("Portishead - Discography [FLAC]", 9_000_000_000),
                sized("Portishead - Sour Times EP [FLAC]", 300_000_000),
                sized("Portishead - Sour Times [FLAC]", 40_000_000),
            ],
            complete: true,
        });
        let mut single_track = timed.clone();
        single_track.track = Some(TrackWant {
            artist: "Portishead".to_owned(),
            title: "Sour Times".to_owned(),
            duration_seconds: Some(251.0),
            no_album: None,
        });
        let (picked, lone_reason) = pick_usenet_releases(
            &[track_indexer],
            &policy,
            1_700_000_000.0,
            &single_track,
            &blocked,
            &tried,
        )
        .await
        .expect("falls back to single track");
        let titles: Vec<&str> = picked.iter().map(|hit| hit.usenet.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Portishead - Sour Times [FLAC]",
                "Portishead - Sour Times EP [FLAC]",
            ]
        );
        assert_eq!(lone_reason, Some(TrackReason::NoAlbumRelease));

        // One byte over the album's bound goes and one at it stays; alone, the
        // one over leaves nothing allowed. With one length unknown there is no
        // bound and it is taken.
        let over = sized("Portishead - Dummy [WEB] [FLAC]", 5_529_600_001);
        let at = sized("Portishead - Dummy (1994) [FLAC]", 5_529_600_000);
        let mut gap = timed.clone();
        gap.tracklist[0].duration_seconds = None;
        for (listed, target, expected) in [
            (
                vec![over.clone(), at.clone()],
                &timed,
                Ok(vec![at.usenet.title]),
            ),
            (vec![over.clone()], &timed, Err(Reason::NothingAllowed)),
            (
                vec![over.clone()],
                &gap,
                Ok(vec![over.usenet.title.clone()]),
            ),
        ] {
            let indexer: Arc<dyn Indexer> = Arc::new(StaticIndexer {
                album_hits: listed,
                track_hits: Vec::new(),
                complete: true,
            });
            let picked = pick_usenet_releases(
                &[indexer],
                &policy,
                1_700_000_000.0,
                target,
                &blocked,
                &tried,
            )
            .await
            .map(|(hits, _)| hits.into_iter().map(|hit| hit.usenet.title).collect());
            assert_eq!(picked, expected);
        }

        // [Discography] [OGG] is filtered by Hard marker before refusals,
        // returning Reason::NoSource (never Reason::NothingAllowed).
        let ogg_pack: Arc<dyn Indexer> = Arc::new(StaticIndexer {
            album_hits: vec![hit("Portishead - Dummy [Discography] [OGG]", &[3000])],
            track_hits: Vec::new(),
            complete: true,
        });
        let err = pick_usenet_releases(
            &[ogg_pack],
            &policy,
            1_700_000_000.0,
            &base_target(),
            &blocked,
            &tried,
        )
        .await
        .expect_err("no eligible album release");
        assert_eq!(err, Reason::NoSource);

        // [MP3 128] on upgrade with held_tier = Some(Mp3_320) partitions into
        // not_upgrade before refusals, returning Reason::NoBetterCopy (not NothingAllowed).
        let mp3_128: Arc<dyn Indexer> = Arc::new(StaticIndexer {
            album_hits: vec![hit("Portishead - Dummy [MP3 128]", &[3010])],
            track_hits: Vec::new(),
            complete: true,
        });
        let mut upgrade = base_target();
        upgrade.is_upgrade = true;
        upgrade.held_tier = Some(QualityTier::Mp3_320);
        let err = pick_usenet_releases(
            &[mp3_128],
            &policy,
            1_700_000_000.0,
            &upgrade,
            &blocked,
            &tried,
        )
        .await
        .expect_err("not an upgrade");
        assert_eq!(err, Reason::NoBetterCopy);

        // Completeness precedence table across silent and healthy indexers.
        let mk = |hits: Vec<IndexerResult>, complete: bool| -> Arc<dyn Indexer> {
            Arc::new(StaticIndexer {
                album_hits: hits,
                track_hits: Vec::new(),
                complete,
            })
        };
        let flac = hit("Portishead - Dummy (1994) [FLAC]", &[3040]);
        let mp3_hit = hit("Portishead - Dummy [MP3 128]", &[3010]);
        let cases = [
            (
                "silent + empty",
                vec![mk(vec![], false), mk(vec![], true)],
                &timed,
                Err(Reason::SourceUnanswered),
            ),
            (
                "silent + hit",
                vec![mk(vec![], false), mk(vec![flac], true)],
                &timed,
                Ok(1),
            ),
            (
                "all empty",
                vec![mk(vec![], true)],
                &timed,
                Err(Reason::NoSource),
            ),
            ("none on", vec![], &timed, Err(Reason::NoSource)),
            (
                "silent + refused",
                vec![mk(vec![], false), mk(vec![over], true)],
                &timed,
                Err(Reason::NothingAllowed),
            ),
            (
                "silent + not an upgrade",
                vec![mk(vec![], false), mk(vec![mp3_hit], true)],
                &upgrade,
                Err(Reason::SourceUnanswered),
            ),
        ];
        for (label, indexers, target, expected) in cases {
            let got = pick_usenet_releases(
                &indexers,
                &policy,
                1_700_000_000.0,
                target,
                &blocked,
                &tried,
            )
            .await
            .map(|(hits, _)| hits.len());
            assert_eq!(got, expected, "{label}");
        }
    }
}
