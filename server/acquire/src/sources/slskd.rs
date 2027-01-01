//! slskd download source adapter: search, candidate ranking, enqueue, and polling.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::slskd_cleanup::file_keys;
use super::{
    automatic_blocklist, blocklist, check_before_enqueue, client_error, resolve_target, task_row,
};
use crate::client_error::ClientError;
use crate::downloads::TrackPosition;
use crate::downloads::journal::Journal;
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{
    DownloadSource, LeftoverCheck, SourceError, SourceHandle, TransferProgress,
};
use crate::landing::specs::EditionMarkerSeverity;
use crate::reason::Reason;
use crate::search_jobs::candidates::{Candidate, MAX_PER_SOURCE, Pin};
use crate::search_jobs::{JobCandidatePlan, job_candidates};
use crate::slskd::folders::{RankRequest, rank_listing};
use crate::slskd::query::LadderStage;
use crate::slskd::{EnqueueFile, ReqwestSlskdHttp, SlskdRepository};
use crate::target::soulseek::{self, SoulseekMiss};
use crate::target::{SearchTarget, Targets};

/// How many offline peers one enqueue passes over before it waits like an
/// outage: each costs slskd a lookup on the Soulseek server.
const OFFLINE_PEERS_PER_PASS: usize = 5;

/// Live policy defense-in-depth check on a cached Soulseek candidate before
/// failover or tail enqueueing.
fn cached_soulseek_allowed(
    candidate: &Candidate,
    policy: &crate::slskd::DownloadPolicy,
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
            crate::slskd::folders::term_haystack(
                folder,
                candidate
                    .view
                    .files
                    .iter()
                    .map(|file| file.filename.as_str()),
            )
        } else if let Pin::Soulseek { files, .. } = &candidate.pin {
            crate::slskd::folders::term_haystack(
                folder,
                files.iter().map(|file| file.filename.as_str()),
            )
        } else {
            crate::slskd::folders::term_haystack(folder, std::iter::empty())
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
                crate::slskd::extension_from_filename(&file.filename)
            } else {
                file.extension.clone()
            };
            check_file(&ext, file.bitrate)
        });
    }
    if let Pin::Soulseek { files, .. } = &candidate.pin {
        return files.iter().all(|file| {
            let ext = crate::slskd::extension_from_filename(&file.filename);
            check_file(&ext, None)
        });
    }
    false
}

/// slskd behind the fetch seam.
pub struct SlskdSource {
    pub(super) repo: Arc<SlskdRepository<ReqwestSlskdHttp>>,
    pub(super) journal: Arc<Journal>,
    /// Each task's edition to rank against; single tracks are fetched as
    /// part of their album.
    pub(super) targets: Arc<Targets>,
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
            leftover_read_budget: super::leftovers::LEFTOVER_READ_BUDGET,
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
            crate::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone());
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
            wanted: if target.tracklist.is_empty() {
                &[]
            } else {
                &target.wanted
            },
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
                                && ((pick.wanted_total > 0
                                    && pick.wanted_matched == pick.wanted_total)
                                    || (pick.wanted_total == 0
                                        && (pick.total == 0 || pick.coverage == pick.total)))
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
        let (decision_missing, is_health_replace) = self
            .journal
            .read("downloads.missing_positions", {
                let task_id = task_id.to_owned();
                move |store| {
                    // One WAL snapshot so the missing positions and the plan
                    // read the task's same live state.
                    Ok((
                        store.missing_positions(&task_id)?,
                        store.task_plan(&task_id)?.is_health_replace(),
                    ))
                }
            })
            .await
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        let mut target = target;
        // A health-replace plan keeps `album_wanted` as the single source of
        // truth (settlement and surgical cancel prune it), so a stale landing
        // decision never widens or narrows the live target back. Without a
        // tracklist the wanted positions are matched by file name instead.
        let refill = !is_health_replace && target.track.is_none() && !decision_missing.is_empty();
        let missing: Vec<(u32, u32)> = if is_health_replace && !target.tracklist.is_empty() {
            target.wanted.iter().map(|at| (at.disc, at.track)).collect()
        } else if refill {
            decision_missing
        } else if target.track.is_none() && target.tracklist.is_empty() {
            // "Get missing tracks" while MusicBrainz is down: the wanted
            // positions are matched by file name, as a refill does.
            std::mem::take(&mut target.wanted)
                .into_iter()
                .map(|at| (at.disc, at.track))
                .collect()
        } else {
            decision_missing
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
                        .filter(|file| {
                            target.wanted.is_empty()
                                || file
                                    .position
                                    .is_none_or(|position| target.wanted.contains(&position))
                        })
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
            let keep = |hit: &crate::slskd::SearchResult| {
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
            crate::slskd::repository::TaskHandle::new(&handle.username, handle.filenames.clone())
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
                    &crate::slskd::extension_from_filename(filename),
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
