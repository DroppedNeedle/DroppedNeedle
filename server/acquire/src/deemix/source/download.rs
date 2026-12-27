//! Deemix download lifecycle: bitrate selection, enqueueing, polling, retries, and landing.

use std::path::PathBuf;

use futures_util::future::BoxFuture;

use super::{
    DEEMIX_FAULT, DeemixSource, EMPTY_ADDS_WAITED, Ending, HELD, LOST, NOT_SIGNED_IN, Once,
    PLACED_MS, STRANDED_MS, Signed, Stranded, bad_job, bytes_on_disk, ending, finished, flags,
    identity, item_of, job_name, local, not_now, parse_job, queue_target, said, tier_name,
    unavailable, unfinished, waiting,
};
use crate::deemix::client::{Bitrate, DeemixError, QueueTarget, QueueUuid};
use crate::deemix::local_path;
use crate::deemix::models::{AddOutcome, CurrentItem, ItemStatus, Queue, QueueItem, Tracklist};
use crate::deemix::pick::{self, AccountFlags, AddFor, Misfit, Score};
use crate::deemix::session::NotNow;
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{DownloadSource, SourceError, SourceHandle, TransferProgress};
use crate::downloads::state::AttemptState;
use crate::landing::{Landed, Reported};
use crate::reason::Reason;
use crate::search_jobs::candidates::{Candidate, MAX_PER_SOURCE, Pin};
use crate::search_jobs::{JobCandidatePlan, job_candidates};
use crate::sources::{blocklist, resolve_target};
use crate::target::SearchTarget;
use crate::usenet::policy::UsenetPolicy;

impl DeemixSource {
    /// The bitrate to add at, or why there is none.
    fn bitrate(
        account: AccountFlags,
        policy: &UsenetPolicy,
        add: AddFor,
    ) -> Result<Bitrate, SourceError> {
        if let Some(bitrate) = pick::choose_bitrate(account, policy, add) {
            return Ok(bitrate);
        }
        let plain = AddFor {
            upgrade: false,
            held_tier: None,
            ..add
        };
        if add.upgrade
            && (pick::choose_bitrate(
                account,
                policy,
                AddFor {
                    waived: true,
                    ..add
                },
            )
            .is_none()
                || pick::choose_bitrate(account, policy, plain).is_some())
        {
            return Err(SourceError::rejected(
                Reason::NoBetterCopy,
                "Deezer has nothing better than the library copy or above your quality cutoff for this account.",
            ));
        }
        let best = pick::choose_bitrate(
            account,
            policy,
            AddFor {
                waived: true,
                upgrade: false,
                held_tier: None,
            },
        )
        .unwrap_or(Bitrate::Mp3At128);
        Err(unavailable(&format!(
            "Your Deezer account gives {}; your quality settings don't allow it.",
            tier_name(best)
        )))
    }

    /// Whether an attempt of `task_id` names `uuid`.
    async fn named_by_task(&self, task_id: &str, uuid: &QueueUuid) -> Result<bool, SourceError> {
        let attempts = self
            .parts
            .journal
            .read_attempts(task_id)
            .await
            .map_err(local)?;
        let prefix = format!("{}:", uuid.as_str());
        Ok(attempts
            .iter()
            .any(|attempt| attempt.job_name.starts_with(&prefix)))
    }

    /// Put `item` at `bitrate` in Deemix's queue for `task_id`: attach to
    /// it while it is there unfinished (adopted when no attempt of the task
    /// names it), else remove a finished one and add it fresh. The uuid is
    /// the one Deemix answers with.
    async fn place(
        &self,
        task_id: &str,
        item: QueueTarget,
        bitrate: Bitrate,
        queue: &Queue,
    ) -> Result<(QueueUuid, bool), SourceError> {
        if let Some(there) = queue.item(&item.uuid(bitrate)) {
            if there.status == ItemStatus::Unknown {
                return Err(self.unknown_state());
            }
            if unfinished(there.status) {
                let adopted = !self.named_by_task(task_id, &there.uuid).await?;
                return Ok((there.uuid.clone(), adopted));
            }
            self.remove(&there.uuid).await?;
        }
        Ok((self.add(task_id, item, bitrate).await?, false))
    }

    async fn remove(&self, uuid: &QueueUuid) -> Result<(), SourceError> {
        let removed = self.parts.client.remove_from_queue(uuid.as_str()).await;
        self.queue.clear();
        removed.map_err(|error| self.failed(&error))
    }

    /// One add. A session Deemix says is signed out is signed in and the
    /// add sent once more. An add that queues nothing is tried again on
    /// later passes, twice, then the item is given up for the task.
    async fn add(
        &self,
        task_id: &str,
        item: QueueTarget,
        bitrate: Bitrate,
    ) -> Result<QueueUuid, SourceError> {
        let client = &self.parts.client;
        let mut outcome = client.add_to_queue(item, bitrate).await;
        if outcome == Err(DeemixError::NotSignedIn) {
            self.forget_session();
            self.sign_in()
                .await
                .map_err(|_| unavailable(NOT_SIGNED_IN))?;
            outcome = client.add_to_queue(item, bitrate).await;
        }
        self.queue.clear();
        let key = (task_id.to_owned(), item);
        match outcome {
            Ok(AddOutcome::Queued(uuid)) => {
                self.memory().empty_adds.remove(&key);
                Ok(uuid)
            }
            Ok(AddOutcome::NothingAdded) => {
                let mut memory = self.memory();
                let count = memory.empty_adds.entry(key).or_default();
                *count += 1;
                tracing::warn!(task_id, item = %identity(item), empty_adds = *count, "Deemix queued nothing for an add");
                if *count > EMPTY_ADDS_WAITED {
                    Err(SourceError::rejected(
                        Reason::ClientDropped,
                        "Deemix queued nothing for this item three times.",
                    ))
                } else {
                    Err(unavailable("Deemix queued nothing; trying again later."))
                }
            }
            Err(DeemixError::CantStream) => {
                self.forget_session();
                Err(unavailable(said(&DeemixError::CantStream)))
            }
            Err(error) => Err(self.failed(&error)),
        }
    }

    async fn enqueue_pick(
        &self,
        task_id: &str,
        candidate_index: i64,
    ) -> Result<SourceHandle, SourceError> {
        let task = self.task(task_id).await?;
        let target = resolve_target(&self.parts.targets, &task).await?;
        if target.tracklist.is_empty() || !target.has_album() {
            let (reason, detail) = if target.tracklist_unread && target.has_album() {
                (
                    Reason::SourceUnanswered,
                    "MusicBrainz could not be reached for this edition's tracklist, so Deezer could not be searched.",
                )
            } else {
                (
                    Reason::NoSource,
                    "Deezer is searched only for an edition with a known tracklist.",
                )
            };
            return Err(SourceError::rejected(reason, detail));
        }
        self.mount().await.map_err(SourceError::Unavailable)?;
        let account = self.account().await?;
        let policy = self.quality()?;
        let plan = job_candidates(
            &self.parts.journal,
            &task,
            &SourceTag::Deezer,
            candidate_index,
            Some(self.parts.policy.revision()),
        )
        .await;
        let person = task.picked_by_person
            && matches!(
                plan,
                JobCandidatePlan::Pinned {
                    pin: Pin::Release { .. },
                    ..
                }
            );
        let add = self.add_for(&task, person).await?;
        let bitrate = Self::bitrate(account, &policy, add)?;
        let (album, pinned_pick) = self.choose(&task, &target, plan, person).await?;
        let item = queue_target(&target, &album).ok_or_else(|| {
            SourceError::rejected(Reason::NoSource, "The Deezer album lacks the wanted track.")
        })?;
        let mut placing = self.placing.lock().await;
        let now = self.now();
        placing.retain(|_, (_, _, at)| now - *at < PLACED_MS);
        if let Some((holder, uuid, _)) = placing.get(&item).cloned()
            && holder != task_id
        {
            // Another task's add whose attempt is not journaled yet is
            // still that task's; once it is, the journal says who holds it.
            if !self.named_by_task(&holder, &uuid).await? {
                return Err(unavailable(HELD));
            }
            placing.remove(&item);
        }
        if self.held(task_id, item).await? {
            return Err(unavailable(HELD));
        }
        let queue = self.queue_now().await.map_err(|e| self.failed(&e))?;
        crate::sources::check_before_enqueue(&self.parts.journal, task_id).await?;
        let (uuid, adopted) = self.place(task_id, item, bitrate, &queue).await?;
        placing.insert(item, (task_id.to_owned(), uuid.clone(), now));
        Ok(SourceHandle {
            job_name: job_name(&uuid, task_id, &candidate_index.to_string()),
            release_identity: identity(item),
            pinned: pinned_pick,
            adopted,
            ..SourceHandle::new(SourceTag::Deezer)
        })
    }

    async fn progress(&self, handle: &SourceHandle) -> Result<TransferProgress, SourceError> {
        let (uuid, task_id, _) = parse_job(&handle.job_name).ok_or_else(bad_job)?;
        let queue = match self.queue_now().await {
            Ok(queue) => queue,
            // Too large to read: it waits, and the watchdog judges it
            // without blame.
            Err(DeemixError::TooLarge { .. }) => {
                return Ok(TransferProgress {
                    queued_at_client: true,
                    ..TransferProgress::default()
                });
            }
            Err(error) => return Err(self.failed(&error)),
        };
        let job = handle.job_name.as_str();
        let Some(item) = queue.item(&uuid) else {
            // A re-add that removed the item and could not add it back
            // yet sends the add again.
            let pending = self.memory().pending.get(job).copied();
            if let Some((target, bitrate)) = pending {
                self.add_back(handle, task_id, &uuid, target, bitrate)
                    .await?;
                return Ok(TransferProgress {
                    queued_at_client: true,
                    ..TransferProgress::default()
                });
            }
            self.forget_job(job);
            return Err(SourceError::rejected(
                Reason::ClientDropped,
                "Deemix no longer holds this download.",
            ));
        };
        match item.status {
            ItemStatus::Unknown => Err(self.unknown_state()),
            ItemStatus::InQueue | ItemStatus::Downloading => match queue.current() {
                Some(current) if current.uuid == uuid.as_str() => {
                    self.memory().stranded.remove(job);
                    Ok(self.active(item, current).await)
                }
                Some(_) => {
                    self.memory().stranded.remove(job);
                    Ok(waiting(item))
                }
                None => self.stranded(handle, task_id, &uuid, item).await,
            },
            ItemStatus::Completed if item.files.as_ref().is_some_and(|f| !f.is_empty()) => {
                Ok(finished(item, true))
            }
            ItemStatus::Completed => Err(SourceError::rejected(
                Reason::DownloadFailed,
                "Deemix finished this download with no files.",
            )),
            ItemStatus::WithErrors | ItemStatus::Failed => match ending(item) {
                Ending::AccountErrors => self.account_retry(handle, task_id, &uuid, item).await,
                Ending::WrongBitrate if item.status == ItemStatus::Failed => {
                    self.step_down(handle, task_id, &uuid, item, &queue).await
                }
                Ending::DeemixFault => self.deemix_fault(handle, task_id, &uuid, item).await,
                // What arrived lands; a refill fetches the rest.
                _ if item.status == ItemStatus::WithErrors => Ok(finished(item, true)),
                _ => Ok(finished(item, false)),
            },
        }
    }

    fn forget_job(&self, job: &str) {
        let mut memory = self.memory();
        memory.stranded.remove(job);
        memory.once.remove(job);
        memory.pending.remove(job);
    }

    /// The current item's progress: the bytes of its finished tracks on
    /// disk.
    async fn active(&self, item: &QueueItem, current: &CurrentItem) -> TransferProgress {
        let files = current
            .progress
            .as_ref()
            .map(|progress| progress.files.as_slice())
            .unwrap_or_default();
        let bytes = match self.connect_now().await {
            Ok(connect) => {
                let mount = self.parts.downloads_mount.clone();
                let location = &connect.settings().download_location;
                let paths: Vec<PathBuf> = files
                    .iter()
                    .filter_map(|file| local_path(&file.path, location, &mount))
                    .collect();
                tokio::task::spawn_blocking(move || bytes_on_disk(&mount, &paths))
                    .await
                    .unwrap_or_default()
            }
            Err(error) => {
                tracing::debug!(%error, "Deemix's folder unknown; progress in bytes skipped");
                0
            }
        };
        let progress = current.progress.as_ref();
        TransferProgress {
            has_active_transfer: true,
            downloaded_bytes: bytes,
            files_total: item.size,
            files_completed: progress.map_or(0, |progress| progress.downloaded),
            files_failed: progress.map_or(0, |progress| progress.failed),
            ..TransferProgress::default()
        }
    }

    /// Ours waits and nothing is downloading. Two polls a minute apart
    /// see it so: the session is signed in, and a poll after that which
    /// still sees it so removes and adds it again. Nothing is removed
    /// before a sign-in works.
    async fn stranded(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        item: &QueueItem,
    ) -> Result<TransferProgress, SourceError> {
        let job = handle.job_name.as_str();
        let now = self.now();
        let seen = *self
            .memory()
            .stranded
            .entry(job.to_owned())
            .or_insert(Stranded {
                since_ms: now,
                signed_in: false,
            });
        if now - seen.since_ms < STRANDED_MS {
            return Ok(waiting(item));
        }
        if !seen.signed_in {
            self.sign_in().await?;
            if let Some(stranded) = self.memory().stranded.get_mut(job) {
                stranded.signed_in = true;
            }
            return Ok(waiting(item));
        }
        self.memory().stranded.remove(job);
        tracing::info!(
            task_id,
            uuid = uuid.as_str(),
            "Deemix left the download waiting; adding it again"
        );
        self.readd(handle, task_id, uuid, item, false).await
    }

    /// Remove the item and add it again at the same bitrate. The re-add is
    /// remembered as pending before the remove, so an add that queues
    /// nothing is sent again on later polls; with `once`, the item gets no
    /// second re-add for the same ending.
    async fn readd(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        item: &QueueItem,
        once: bool,
    ) -> Result<TransferProgress, SourceError> {
        let (target, bitrate) = item_of(uuid).ok_or_else(bad_job)?;
        let job = handle.job_name.clone();
        self.memory().pending.insert(job.clone(), (target, bitrate));
        if let Err(error) = self.remove(uuid).await {
            self.memory().pending.remove(&job);
            return Err(error);
        }
        if once {
            self.memory().once.insert(job, Once::ReAdded);
        }
        self.add_back(handle, task_id, uuid, target, bitrate)
            .await?;
        Ok(waiting(item))
    }

    /// Add a removed item back, pointing the attempt at the uuid Deemix
    /// answers. An add that queues nothing leaves the re-add pending until
    /// the empty-add count gives the item up.
    async fn add_back(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        target: QueueTarget,
        bitrate: Bitrate,
    ) -> Result<(), SourceError> {
        let job = handle.job_name.as_str();
        let added = match self.add(task_id, target, bitrate).await {
            Ok(added) => added,
            Err(error) => {
                if matches!(error, SourceError::Rejected { .. }) {
                    self.memory().pending.remove(job);
                }
                return Err(error);
            }
        };
        self.memory().pending.remove(job);
        if added != *uuid {
            let renamed = self
                .rewrite(handle, task_id, &added, handle.adopted)
                .await?;
            let mut memory = self.memory();
            if let Some(once) = memory.once.remove(job) {
                memory.once.insert(renamed, once);
            }
        }
        Ok(())
    }

    /// Every failed track was refused for the account: a fresh session,
    /// a sign-in, and the item added again, once. While the sign-in waits
    /// on its limits the item waits too.
    async fn account_retry(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        item: &QueueItem,
    ) -> Result<TransferProgress, SourceError> {
        let job = handle.job_name.clone();
        let refused = || {
            SourceError::rejected(
                Reason::AccountRefused,
                "Deezer refused this download for the account.",
            )
        };
        let state = self.memory().once.get(&job).copied();
        match state {
            Some(Once::ReAdded) => {
                self.memory().once.remove(&job);
                return Err(refused());
            }
            Some(Once::SignedIn) => {}
            Some(Once::SigningIn) | None => {
                if state.is_none() {
                    self.forget_session();
                    self.memory().once.insert(job.clone(), Once::SigningIn);
                }
                match self.try_sign_in().await? {
                    Signed::In(_) => {
                        self.memory().once.insert(job.clone(), Once::SignedIn);
                    }
                    Signed::NotNow(NotNow::Waiting) => return Ok(waiting(item)),
                    Signed::Lost => return Err(unavailable(LOST)),
                    Signed::NotNow(why) => return Err(unavailable(not_now(why))),
                }
            }
        }
        self.readd(handle, task_id, uuid, item, true).await
    }

    /// Every failed track failed in Deemix itself: the item is added again
    /// once, as overwrite rewrites its files. Failing the same way again, it
    /// fails over as a local fault, blaming nothing, even with some tracks
    /// arrived: landing them would count the missing ones against the
    /// album.
    async fn deemix_fault(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        item: &QueueItem,
    ) -> Result<TransferProgress, SourceError> {
        if self.memory().once.get(&handle.job_name) == Some(&Once::ReAdded) {
            return Err(SourceError::rejected(Reason::LocalFault, DEEMIX_FAULT));
        }
        tracing::warn!(
            task_id,
            uuid = uuid.as_str(),
            "Deemix could not finish the download; adding it again"
        );
        self.readd(handle, task_id, uuid, item, true).await
    }

    /// Deezer has no file of the album at the bitrate asked: add it at the
    /// next bitrate the settings allow, point the attempt at it, then
    /// remove the old item. No fail-over is spent.
    async fn step_down(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        item: &QueueItem,
        queue: &Queue,
    ) -> Result<TransferProgress, SourceError> {
        let (target, current) = item_of(uuid).ok_or_else(bad_job)?;
        let task = self.task(task_id).await?;
        let policy = self.quality()?;
        let add = self.add_for(&task, handle.pinned).await?;
        let account = self
            .connect_now()
            .await
            .map(|connect| flags(&connect))
            .unwrap_or_default();
        let Some(lower) = pick::step_down(current, account, &policy, add) else {
            let plain = AddFor {
                upgrade: false,
                held_tier: None,
                ..add
            };
            let lower_exists = pick::step_down(
                current,
                account,
                &policy,
                AddFor {
                    waived: true,
                    upgrade: false,
                    held_tier: None,
                },
            )
            .is_some();
            let upgrade_possible = pick::step_down(
                current,
                account,
                &policy,
                AddFor {
                    waived: true,
                    ..add
                },
            )
            .is_some();
            if add.upgrade
                && ((lower_exists && !upgrade_possible)
                    || pick::step_down(current, account, &policy, plain).is_some())
            {
                return Err(SourceError::rejected(
                    Reason::NoBetterCopy,
                    "Deezer has no file of this album better than the library copy.",
                ));
            }
            return Err(SourceError::rejected(
                Reason::NothingAllowed,
                "Deezer has no file of this album at a quality your settings allow.",
            ));
        };
        let (added, adopted) = self.place(task_id, target, lower, queue).await?;
        if let Err(error) = self.rewrite(handle, task_id, &added, adopted).await {
            if !adopted && let Err(error) = self.remove(&added).await {
                tracing::warn!(task_id, %error, "the stepped-down item stays in Deemix");
            }
            return Err(error);
        }
        if let Err(error) = self.remove(uuid).await {
            tracing::warn!(task_id, %error, "the item Deezer had no file for stays in Deemix");
        }
        tracing::info!(
            task_id,
            from = tier_name(current),
            to = tier_name(lower),
            "Deezer had no file at that quality; stepped down"
        );
        Ok(waiting(item))
    }

    /// Point the live attempt journaling `handle` at `uuid`, behind its
    /// revision. Answers the new job name.
    async fn rewrite(
        &self,
        handle: &SourceHandle,
        task_id: &str,
        uuid: &QueueUuid,
        adopted: bool,
    ) -> Result<String, SourceError> {
        let (_, _, index) = parse_job(&handle.job_name).ok_or_else(bad_job)?;
        let job = job_name(uuid, task_id, index);
        let attempts = self
            .parts
            .journal
            .read_attempts(task_id)
            .await
            .map_err(local)?;
        let Some(attempt) = attempts.into_iter().find(|attempt| {
            attempt.job_name == handle.job_name
                && matches!(attempt.state, AttemptState::Acquiring | AttemptState::InUse)
        }) else {
            return Err(unavailable("The download's attempt moved on."));
        };
        let next = SourceHandle {
            job_name: job.clone(),
            adopted,
            ..handle.clone()
        };
        let json = serde_json::to_string(&next)
            .map_err(|error| SourceError::LocalFault(error.to_string()))?;
        let now = self.parts.journal.db().now_unix_f64();
        let stored_job = job.clone();
        let rewritten = self
            .parts
            .journal
            .run("deemix.rewrite_handle", move |store| {
                store.rewrite_handle(&attempt.id, attempt.row_revision, &stored_job, &json, now)
            })
            .await
            .map_err(local)?;
        if rewritten.is_none() {
            tracing::warn!(task_id, job = %job, "the attempt moved on before Deemix's new item was journaled");
            return Err(unavailable("The download's attempt moved on."));
        }
        Ok(job)
    }

    async fn landed_files(&self, handle: &SourceHandle) -> Result<Landed, SourceError> {
        let (uuid, task_id, _) = parse_job(&handle.job_name).ok_or_else(bad_job)?;
        let (item, _) = item_of(&uuid).ok_or_else(bad_job)?;
        if self.held(task_id, item).await? {
            return Err(SourceError::rejected(Reason::AlreadyDownloading, HELD));
        }
        self.mount().await.map_err(SourceError::LocalFault)?;
        let journal = &self.parts.journal;
        let stored = journal
            .read_stored_paths(&SourceTag::Deezer, &handle.job_name)
            .await
            .map_err(local)?;
        let paths = match stored {
            Some(paths) => paths,
            None => {
                // Fetch Deemix's file list outside the files lock so slow HTTP
                // never stalls concurrent landings or discards.
                let mapped = self.map_files(&uuid).await?;
                let _files = self.parts.memory.1.lock().await;
                match journal
                    .read_stored_paths(&SourceTag::Deezer, &handle.job_name)
                    .await
                    .map_err(local)?
                {
                    Some(paths) => paths,
                    None => {
                        self.store_new_files(&handle.job_name, mapped.clone())
                            .await?;
                        mapped
                    }
                }
            }
        };
        Ok(Landed {
            mounts: vec![self.parts.downloads_mount.clone().into()],
            files: paths.into_iter().map(Reported::path).collect(),
        })
    }

    /// Take the item out of Deemix's queue, unless another task holds it
    /// or it was adopted. A discard or cancel first records any finished
    /// files on discard-eligible attempts before removing the item from
    /// Deemix, and a discard removes stamped files (see [`crate::deemix::cleanup`]).
    async fn give_up(&self, handle: &SourceHandle, discard: bool) -> Result<bool, SourceError> {
        if handle.adopted {
            return Ok(false);
        }
        let (uuid, task_id, _) = parse_job(&handle.job_name).ok_or_else(bad_job)?;
        let (item, _) = item_of(&uuid).ok_or_else(bad_job)?;
        if self.held(task_id, item).await? {
            return Ok(false);
        }
        if self.note_unlanded(&uuid, &handle.job_name).await? && discard {
            // Stop it first: its files go on a later pass, once Deemix
            // no longer names it.
            self.remove(&uuid).await?;
            return Err(SourceError::LocalFault(
                "Deemix is still stopping this download.".to_owned(),
            ));
        }
        if discard {
            self.remove_landed(&uuid, &handle.job_name).await?;
        }
        self.remove(&uuid).await?;
        self.forget_job(&handle.job_name);
        Ok(true)
    }

    /// A manual search or the search review: every album read, those that
    /// fit first and best first. Nothing signs in: an account not known
    /// yet is judged as able to stream.
    async fn search_albums(&self, target: &SearchTarget) -> Result<Vec<Candidate>, SourceError> {
        if target.tracklist.is_empty() || !target.has_album() {
            if target.tracklist_unread && target.has_album() {
                return Err(SourceError::rejected(
                    Reason::SourceUnanswered,
                    "MusicBrainz could not be reached for this edition's tracklist, so Deezer could not be searched.",
                ));
            }
            return Ok(Vec::new());
        }
        let connect = self.connect_now().await.map_err(|e| self.failed(&e))?;
        let account = flags(&connect);
        let policy = self.quality()?;
        let add = AddFor {
            waived: false,
            upgrade: target.is_upgrade,
            held_tier: target.held_tier,
        };
        let allowed = pick::choose_bitrate(account, &policy, add);
        let waived_choice = allowed.or_else(|| {
            pick::choose_bitrate(
                account,
                &policy,
                AddFor {
                    waived: true,
                    ..add
                },
            )
        });
        if target.is_upgrade && waived_choice.is_none() {
            return Ok(Vec::new());
        }
        let shown = waived_choice.unwrap_or(Bitrate::Mp3At128);
        let blocked = blocklist(&self.parts.journal, &SourceTag::Deezer).await?;
        let albums = self.candidates(target).await?;
        let mut judged: Vec<(&Tracklist, Result<Score, Misfit>)> = albums
            .iter()
            .filter(|album| {
                // An album lacking a song's track is still listed, as a misfit.
                let identity = queue_target(target, album)
                    .map_or_else(|| format!("deezer:album:{}", album.id), identity);
                !blocked.blocks(&identity)
            })
            .map(|album| (album, pick::fit(target, album)))
            .collect();
        judged.sort_by(|(_, left), (_, right)| match (left, right) {
            (Ok(left), Ok(right)) => right.ordering(left),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => std::cmp::Ordering::Equal,
        });
        let quality_step = pick::recipe_step(&policy, shown);
        let mut listing: Vec<Candidate> = judged
            .into_iter()
            .map(|(album, fit)| {
                let held = fit
                    .as_ref()
                    .map_or_else(|_| pick::tracks_held(target, album), |score| score.pairs);
                Candidate::from_listed_deezer(
                    album,
                    fit,
                    held,
                    target,
                    shown,
                    quality_step,
                    allowed.is_none(),
                )
            })
            .collect();
        listing.truncate(MAX_PER_SOURCE);
        Ok(listing)
    }
}

impl DownloadSource for DeemixSource {
    fn tag(&self) -> SourceTag {
        SourceTag::Deezer
    }

    fn search<'a>(
        &'a self,
        target: &'a SearchTarget,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, SourceError>> {
        Box::pin(self.search_albums(target))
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
    ) -> BoxFuture<'a, Result<Landed, SourceError>> {
        Box::pin(self.landed_files(handle))
    }

    fn discard<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.give_up(handle, true))
    }

    fn abort<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Result<bool, SourceError>> {
        Box::pin(self.give_up(handle, false))
    }

    fn queue_is_local(&self) -> bool {
        true
    }
}
