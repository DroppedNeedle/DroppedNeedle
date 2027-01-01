//! Drop-import job runner, stale-upload sweep, folder execution, and album organisation.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use droppedneedle_kernel::jobs::CancellationToken;

use super::extract;
use super::identify::{self, Outcome};
use super::loose;
use super::outcomes::{
    album_pairing, all_waiting, batch_origin, item_outcome, named, put_off, rel_below, settled,
    unreadable_fates, with_unreadable,
};
use super::store::{
    DropItemStatus, DropJobSource, DropJobStatus, ItemRecord, JobRecord, StoreError,
};
use super::{
    Counts, DropImports, Fate, FileFate, FolderRun, HeldAudio, MAX_FILES_PER_UNIT, Organised, Ran,
    item_paths, sweep_stopped,
};
use crate::held::store::Pairing as HeldPairing;
use crate::intake;
use crate::landing::confine;
use crate::landing::matching::MatchSummary;
use crate::landing::ports::{JournalReadError, LandingLibrary};
use crate::landing::probe::Landing;
use crate::reason::Reason;

impl DropImports {
    /// Startup housekeeping: jobs a restart cut off fail and their files
    /// wait in the held list (a hand match cut off goes back to review),
    /// and staging folders with no file left waiting are removed, orphans
    /// and partial uploads included. When a cut-off upload cannot be read
    /// or kept, the sweep stops there: its job stays processing with its
    /// files, for a later sweep to group. A busy database stops it with an
    /// error, so the caller can run it again; any other failure is logged.
    pub async fn sweep_stale(&self) -> Result<(), StoreError> {
        // A job cut off before its upload became items: unpack and group
        // it now, so its files wait for review instead of being swept.
        match self.store.processing_jobs_without_items().await {
            Ok(jobs) => {
                for (job_id, dir) in jobs {
                    let folder = PathBuf::from(&dir);
                    let grouped =
                        tokio::task::spawn_blocking(move || extract::extract_and_group(&folder))
                            .await;
                    let units = match grouped {
                        Ok(Ok((units, _))) => units,
                        Ok(Err(error)) => {
                            tracing::warn!(%job_id, %error, "cut-off drop upload unreadable");
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(%job_id, %error, "cut-off drop upload not grouped");
                            continue;
                        }
                    };
                    let units = units.iter().map(item_paths).collect();
                    if let Err(error) = self.store.add_items(&job_id, units).await {
                        tracing::warn!(%job_id, %error, "cut-off drop upload not kept; staging left as is");
                        return sweep_stopped(error);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "cut-off drop jobs unreadable; staging left as is");
                return sweep_stopped(error);
            }
        }
        match self
            .store
            .fail_stale_processing(Reason::Interrupted, &self.root)
            .await
        {
            Ok(0) => {}
            Ok(failed) => tracing::info!(jobs = failed, "drop imports cut off by a restart failed"),
            Err(error) => {
                tracing::warn!(%error, "drop import restart sweep failed; staging left as is");
                return sweep_stopped(error);
            }
        }
        // Every folder under the drop staging root goes, except those of
        // jobs with a file still waiting in the held list. That covers
        // finished jobs, orphaned folders no job names, half-written
        // uploads, and the uploads of a deleted user.
        let keep: HashSet<std::ffi::OsString> = match self.store.staging_dirs().await {
            Ok(dirs) => dirs
                .into_iter()
                .filter(|(_, keep)| *keep)
                .filter_map(|(dir, _)| PathBuf::from(dir).file_name().map(ToOwned::to_owned))
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "drop import jobs unreadable; staging left as is");
                return sweep_stopped(error);
            }
        };
        let root = self.root.clone();
        let swept = tokio::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&root) else {
                return;
            };
            for entry in entries.flatten() {
                if keep.contains(&entry.file_name()) {
                    continue;
                }
                let dir = entry.path();
                let removed = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    std::fs::remove_dir_all(&dir)
                } else {
                    std::fs::remove_file(&dir)
                };
                if let Err(error) = removed {
                    tracing::warn!(dir = %dir.display(), %error, "drop staging not removed");
                }
            }
        })
        .await;
        if let Err(error) = swept {
            tracing::warn!(%error, "drop staging sweep did not run");
        }
        Ok(())
    }

    /// Run one job to the end; a crash records a failed job instead of
    /// vanishing.
    pub(super) async fn run_job(&self, job_id: &str) {
        let Ok(Some(job)) = self.store.get_job(job_id).await else {
            tracing::warn!(job_id, "drop import job vanished before it ran");
            return;
        };
        tracing::info!(job_id, "drop import job started");
        let cause = match self.process_job(&job).await {
            Ok(Some((status, items))) => {
                tracing::info!(
                    job_id,
                    status = status.as_str(),
                    items,
                    "drop import job finished"
                );
                return;
            }
            // The server is stopping: the job stays processing, and the
            // sweep at the next start settles it.
            Ok(None) => {
                tracing::info!(job_id, "drop import job stopped for a shutdown");
                return;
            }
            Err(cause) => cause,
        };
        tracing::error!(job_id, %cause, "drop import job failed");
        if let Err(error) = self
            .store
            .set_job_status(
                job_id,
                DropJobStatus::Failed,
                Some("The import didn't finish. Check the server log.".to_owned()),
            )
            .await
        {
            tracing::warn!(job_id, %error, "drop import failure not recorded");
        }
        self.publish(job.user_id.as_deref(), job_id);
    }

    /// Answers the job's final status and how many items it made, or
    /// `None` when a shutdown stopped it.
    async fn process_job(&self, job: &JobRecord) -> Result<Option<(DropJobStatus, usize)>, String> {
        let dir = PathBuf::from(&job.staging_dir);
        let (units, notes) = tokio::task::spawn_blocking(move || extract::extract_and_group(&dir))
            .await
            .map_err(|error| format!("unpacking did not run: {error}"))?
            .map_err(|error| format!("unpacking failed: {error}"))?;
        if units.is_empty() {
            let error = notes
                .first()
                .cloned()
                .unwrap_or_else(|| "No audio files were found in the upload.".to_owned());
            self.store
                .set_job_status(&job.id, DropJobStatus::Failed, Some(error))
                .await
                .map_err(|error| error.to_string())?;
            self.publish(job.user_id.as_deref(), &job.id);
            return Ok(Some((DropJobStatus::Failed, 0)));
        }
        let ids = self
            .store
            .add_items(&job.id, units.iter().map(item_paths).collect())
            .await
            .map_err(|error| error.to_string())?;
        let mut items: VecDeque<(i64, extract::Unit, bool)> = ids
            .into_iter()
            .zip(units)
            .map(|(id, unit)| (id, unit, false))
            .collect();
        self.publish(job.user_id.as_deref(), &job.id);
        let mut count = 0;
        while let Some((id, unit, shared_folder)) = items.pop_front() {
            count += 1;
            match self
                .process_item(job, id, &unit.folder_name, unit.files, shared_folder)
                .await
            {
                Ok(Ran::Done) => {}
                Ok(Ran::Split(parts)) => {
                    count -= 1;
                    for (part_id, part_unit) in parts.into_iter().rev() {
                        items.push_front((part_id, part_unit, true));
                    }
                }
                // Nothing more is written and nothing is tidied: the files
                // stay staged for the next start's sweep.
                Ok(Ran::Stopped) => return Ok(None),
                Err(cause) => {
                    tracing::error!(item_id = id, %cause, "drop import item failed");
                    if let Ok(Some(item)) = self.store.get_item(id).await {
                        let failed =
                            settled(item, DropItemStatus::Failed, Reason::ImportFailed, None);
                        if let Err(error) = self
                            .store
                            .save_item(&failed, DropItemStatus::Processing)
                            .await
                        {
                            tracing::warn!(item_id = id, %error, "drop item failure not recorded");
                        }
                    }
                }
            }
            self.publish(job.user_id.as_deref(), &job.id);
        }
        // A damaged archive next to good ones is still reported: the job
        // completes and the notes say what was skipped. Remove closed staging
        // before marking the job completed so observers never see `completed`
        // while skipped split-folder sidecars are still on disk.
        let cleaned = self.tidy_job(job, true).await;
        let note = (!notes.is_empty()).then(|| notes.join(" "));
        self.store
            .set_job_status(&job.id, DropJobStatus::Completed, note)
            .await
            .map_err(|error| error.to_string())?;
        if !cleaned {
            let _ = self.tidy_job(job, true).await;
        }
        self.publish(job.user_id.as_deref(), &job.id);
        Ok(Some((DropJobStatus::Completed, count)))
    }

    async fn process_item(
        &self,
        job: &JobRecord,
        item_id: i64,
        folder: &str,
        paths: Vec<PathBuf>,
        shared_folder: bool,
    ) -> Result<Ran, String> {
        let item = self
            .store
            .get_item(item_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("item vanished")?;
        let library = self.library.clone();
        let landing = self.probe(library.as_ref(), paths, None).await;
        let unreadable = landing.unreadable.len();
        let name = if shared_folder {
            extract::LOOSE_UNIT_NAME
        } else {
            folder
        };
        if landing.audio.is_empty() {
            if !landing.samples.is_empty() {
                self.wait_whole(
                    job,
                    named(item, &landing, name),
                    &landing,
                    Reason::Samples,
                    None,
                )
                .await;
                return Ok(Ran::Done);
            }
            let failed = settled(item, DropItemStatus::Failed, Reason::Corrupt, None);
            self.save(&failed).await;
            return Ok(Ran::Done);
        }
        if landing.audio.len() > MAX_FILES_PER_UNIT {
            let specifics = format!("It has {} audio files.", landing.audio.len());
            self.wait_whole(
                job,
                named(item, &landing, name),
                &landing,
                Reason::TooManyFiles,
                Some(specifics),
            )
            .await;
            return Ok(Ran::Done);
        }
        match identify::identify(library.as_ref(), &landing, name).await {
            Outcome::Matched(summary) => {
                if identify::holds_another_album(&landing, &summary)
                    && let Some(parts) = identify::parts_by_album(&landing)
                    && let Some(ran) = self
                        .split_upload(&item, folder, &landing, parts.tagged, parts.rest)
                        .await?
                {
                    return Ok(ran);
                }
                let organised = self
                    .organise(
                        job,
                        item,
                        library.as_ref(),
                        &landing,
                        &summary,
                        false,
                        shared_folder,
                    )
                    .await;
                self.finish(job, organised, None, false).await;
            }
            Outcome::Review { reason, .. }
                if identify::places_local(library.as_ref(), &landing, reason).await =>
            {
                let organised = self
                    .place_local(job, item, library.as_ref(), &landing, name, shared_folder)
                    .await;
                self.finish(job, organised, None, false).await;
            }
            Outcome::Review { reason, detail } => {
                let detail = with_unreadable(detail, unreadable);
                self.wait_whole(job, named(item, &landing, name), &landing, reason, detail)
                    .await;
            }
            Outcome::Unavailable(cause) => {
                tracing::warn!(item_id, %cause, "drop import: MusicBrainz unavailable");
                self.wait_whole(
                    job,
                    named(item, &landing, name),
                    &landing,
                    Reason::MusicbrainzUnavailable,
                    None,
                )
                .await;
            }
            Outcome::AcoustidUnavailable => {
                tracing::info!(item_id, "drop import: AcoustID unavailable");
                self.wait_whole(
                    job,
                    named(item, &landing, name),
                    &landing,
                    Reason::AcoustidUnavailable,
                    None,
                )
                .await;
            }
            // Background identification reads a busy edition until it
            // answers, so busy should never reach here.
            Outcome::Busy => {
                tracing::warn!(
                    item_id,
                    "drop import: identification answered busy; item left as it is"
                );
            }
            Outcome::Closed => return Ok(Ran::Stopped),
        }
        Ok(Ran::Done)
    }

    /// Queue an upload's folder that matched one album but holds songs of
    /// another as the albums its files' tags name, so none is filed beside
    /// the match as an extra. Untagged audio and samples persist
    /// `LOOSE_UNIT_NAME` so held retries never borrow the parent
    /// `Artist - Album` folder name; unreadable files are dropped (uploads
    /// ignore unreadable files rather than creating a spurious failed item).
    async fn split_upload(
        &self,
        item: &ItemRecord,
        folder: &str,
        landing: &Landing,
        tagged: Vec<Vec<&Path>>,
        rest: Option<Vec<&Path>>,
    ) -> Result<Option<Ran>, String> {
        let rest = rest.and_then(|files| {
            let keep: HashSet<&Path> = landing
                .audio
                .iter()
                .map(|file| file.path.as_path())
                .chain(landing.samples.iter().map(PathBuf::as_path))
                .collect();
            let filtered: Vec<&Path> = files
                .into_iter()
                .filter(|path| keep.contains(path))
                .collect();
            (!filtered.is_empty()).then_some(filtered)
        });
        let capacity = tagged.len() + usize::from(rest.is_some());
        if capacity < 2 {
            return Ok(None);
        }
        let mut units: Vec<extract::Unit> = Vec::with_capacity(capacity);
        let mut parts: Vec<super::store::SplitPart> = Vec::with_capacity(capacity);
        for files in tagged {
            let unit = extract::Unit {
                folder_name: folder.to_owned(),
                files: files.into_iter().map(Path::to_path_buf).collect(),
            };
            parts.push(super::store::SplitPart {
                files: item_paths(&unit).1,
                folder_name: None,
            });
            units.push(unit);
        }
        if let Some(files) = rest {
            let unit = extract::Unit {
                folder_name: extract::LOOSE_UNIT_NAME.to_owned(),
                files: files.into_iter().map(Path::to_path_buf).collect(),
            };
            parts.push(super::store::SplitPart {
                files: item_paths(&unit).1,
                folder_name: Some(extract::LOOSE_UNIT_NAME.to_owned()),
            });
            units.push(unit);
        }
        let Some(ids) = self
            .store
            .split_item(item.id, &parts)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(Some(Ran::Done));
        };
        Ok(Some(Ran::Split(ids.into_iter().zip(units).collect())))
    }

    /// Run one album of the import folder `folder` (its real path, checked
    /// just now): identify it, file it with its sidecars, and record what
    /// became of each file. A wait on something every album needs records
    /// nothing, so the album stays queued. Files a publish of this album
    /// already put in the library (a restart cut it off before its record)
    /// are not imported again: they only wait to leave the folder.
    pub(crate) async fn run_folder_item(
        &self,
        folder: &Path,
        item: ItemRecord,
        shared_folder: bool,
        cancel: &CancellationToken,
    ) -> FolderRun {
        let job = match self.store.get_job(&item.job_id).await {
            Ok(Some(job)) => job,
            Ok(None) => {
                tracing::warn!(item_id = item.id, "import folder: the album's job vanished");
                return FolderRun::PassOver;
            }
            Err(StoreError::Busy { .. }) => {
                tracing::info!(
                    item_id = item.id,
                    "import folder: database busy reading job"
                );
                return FolderRun::Busy;
            }
            Err(error) => {
                tracing::warn!(item_id = item.id, %error, "import folder: the album's job does not read");
                return FolderRun::Waits;
            }
        };
        let library = self.library.clone();
        let placed = match library.placed_sources(&format!("drop-{}", item.id)).await {
            Ok(Some(placed)) => placed,
            Ok(None) => {
                tracing::info!(
                    item_id = item.id,
                    "import folder: an earlier publish of the album waits for recovery"
                );
                return FolderRun::PassOver;
            }
            Err(JournalReadError::Busy(_)) => {
                tracing::info!(
                    item_id = item.id,
                    "import folder: database busy reading publish journal"
                );
                return FolderRun::Busy;
            }
            Err(error) => {
                tracing::warn!(item_id = item.id, %error, "import folder: the publish journal does not read");
                return FolderRun::Waits;
            }
        };
        let mut paths: Vec<PathBuf> = Vec::with_capacity(item.staging_paths.len());
        for rel in &item.staging_paths {
            match crate::held::below(folder, rel) {
                Some(path) => paths.push(path),
                None => tracing::warn!(rel, "import folder: a path that climbs out is left alone"),
            }
        }
        let mut already: Vec<String> = Vec::new();
        if !placed.is_empty() {
            let folders = vec![folder.to_path_buf()];
            let checked = paths.clone();
            let in_library = tokio::task::spawn_blocking(move || {
                checked
                    .iter()
                    .map(|path| {
                        confine::hash_beneath(&folders, path)
                            .is_ok_and(|hashed| placed.contains(&hashed.sha256))
                    })
                    .collect::<Vec<bool>>()
            })
            .await
            .unwrap_or_default();
            let mut rest = Vec::with_capacity(paths.len());
            for (index, path) in paths.into_iter().enumerate() {
                if in_library.get(index).copied().unwrap_or(false) {
                    already.push(rel_below(folder, &path));
                } else {
                    rest.push(path);
                }
            }
            paths = rest;
        }
        // Oversized import-folder items (> MAX_FILES_PER_UNIT) stream-probe in
        // 200-file batches BEFORE `self.probe()`, bypassing `probe.rs::MAX_FILES = 2_000`.
        if already.is_empty()
            && paths.len() > MAX_FILES_PER_UNIT
            && let Some(run) = self
                .stream_preprobe_and_split(folder, &item, &paths, cancel)
                .await
        {
            return run;
        }
        let landing = self.probe(library.as_ref(), paths, Some(folder)).await;
        let name = if shared_folder {
            extract::LOOSE_UNIT_NAME.to_owned()
        } else {
            match item.folder_name.rsplit('/').next() {
                Some(name) if !name.is_empty() => name.to_owned(),
                _ => extract::LOOSE_UNIT_NAME.to_owned(),
            }
        };
        // Everything readable went in before a restart cut the album off.
        if landing.audio.is_empty()
            && landing.unreadable.is_empty()
            && landing.samples.is_empty()
            && !already.is_empty()
        {
            return self
                .settle_placed(&job, item, folder, already, &name, shared_folder)
                .await;
        }
        if landing.audio.is_empty() {
            self.folder_wait(
                &job,
                named(item, &landing, &name),
                &landing,
                Reason::Corrupt,
                None,
                already,
            )
            .await;
            return FolderRun::Done;
        }
        if loose::is_loose_folder_item(&landing, &item, &name, shared_folder) {
            if already.is_empty() && landing.audio.len() > loose::LOOSE_CHUNK_SIZE {
                return self.split_loose_landing(folder, &item, &landing).await;
            }
            return self
                .run_loose_chunk(&job, item, folder, &landing, already, cancel)
                .await;
        }
        if landing.audio.len() > MAX_FILES_PER_UNIT {
            if already.is_empty()
                && let Some(run) = self.split_folder(folder, &item, &landing).await
            {
                return run;
            }
            let specifics = format!("It has {} audio files.", landing.audio.len());
            self.folder_wait(
                &job,
                named(item, &landing, &name),
                &landing,
                Reason::TooManyFiles,
                Some(specifics),
                already,
            )
            .await;
            return FolderRun::Done;
        }
        match identify::identify(library.as_ref(), &landing, &name).await {
            Outcome::Matched(summary) => {
                if already.is_empty()
                    && identify::holds_another_album(&landing, &summary)
                    && let Some(run) = self.split_folder(folder, &item, &landing).await
                {
                    return run;
                }
                let organised = self
                    .organise(
                        &job,
                        item,
                        library.as_ref(),
                        &landing,
                        &summary,
                        false,
                        shared_folder,
                    )
                    .await;
                return self
                    .settle_folder(&job, folder, organised, already, shared_folder)
                    .await;
            }
            Outcome::Review { reason, .. }
                if identify::places_local(library.as_ref(), &landing, reason).await =>
            {
                if already.is_empty()
                    && identify::local_only(&landing, &name).is_err()
                    && let Some(run) = self.split_folder(folder, &item, &landing).await
                {
                    return run;
                }
                let organised = self
                    .place_local(&job, item, library.as_ref(), &landing, &name, shared_folder)
                    .await;
                return self
                    .settle_folder(&job, folder, organised, already, shared_folder)
                    .await;
            }
            Outcome::Review { reason, detail } => {
                self.folder_wait(
                    &job,
                    named(item, &landing, &name),
                    &landing,
                    reason,
                    detail,
                    already,
                )
                .await;
            }
            Outcome::Unavailable(cause) => {
                tracing::warn!(item_id = item.id, %cause, "import folder: MusicBrainz unavailable; the album waits");
                return FolderRun::Waits;
            }
            Outcome::AcoustidUnavailable => {
                tracing::info!(
                    item_id = item.id,
                    "import folder: AcoustID unavailable; the album waits"
                );
                return FolderRun::Waits;
            }
            Outcome::Busy => return FolderRun::Busy,
            Outcome::Closed => return FolderRun::Stopped,
        }
        FolderRun::Done
    }

    /// Queue a folder that is not one album as one item for each album its
    /// files' tags name, each then run as a folder of its own. `None` when
    /// the tags do not tell its files apart.
    async fn split_folder(
        &self,
        folder: &Path,
        item: &ItemRecord,
        landing: &Landing,
    ) -> Option<FolderRun> {
        if landing.truncated {
            return None;
        }
        let parts_by_album = identify::parts_by_album(landing)?;
        let tagged = parts_by_album.tagged;
        let rest = parts_by_album.rest;
        let albums = tagged.len();
        let has_rest = rest.is_some();
        let mut parts: Vec<super::store::SplitPart> = tagged
            .into_iter()
            .map(|files| super::store::SplitPart {
                files: files
                    .into_iter()
                    .map(|path| rel_below(folder, path))
                    .collect(),
                folder_name: None,
            })
            .collect();
        if let Some(rest_paths) = rest {
            parts.extend(loose::chunk_loose_rest(folder, landing, rest_paths));
        }
        let total_parts = parts.len();
        match self.store.split_item(item.id, &parts).await {
            Ok(Some(_)) => {
                tracing::info!(
                    item_id = item.id,
                    albums,
                    parts = total_parts,
                    has_rest,
                    "import folder: a folder of several albums is split"
                );
                Some(FolderRun::Split)
            }
            Ok(None) => {
                tracing::info!(
                    item_id = item.id,
                    "import folder: album changed before it could be split"
                );
                Some(FolderRun::PassOver)
            }
            Err(StoreError::Busy { operation }) => {
                tracing::info!(
                    item_id = item.id,
                    operation,
                    "import folder: database busy splitting folder"
                );
                Some(FolderRun::Busy)
            }
            Err(error) => {
                tracing::warn!(
                    item_id = item.id,
                    %error,
                    "import folder: a folder of several albums not split"
                );
                Some(FolderRun::Waits)
            }
        }
    }

    /// An import-folder album all of whose files a publish already put in
    /// the library before a restart cut it off: it settles as imported, the
    /// album's requests and plugins hear of it, and its files and sidecars
    /// wait to leave the folder.
    async fn settle_placed(
        &self,
        job: &JobRecord,
        item: ItemRecord,
        folder: &Path,
        already: Vec<String>,
        name: &str,
        shared_folder: bool,
    ) -> FolderRun {
        let library = self.library.clone();
        let all: Vec<PathBuf> = already
            .iter()
            .filter_map(|rel| crate::held::below(folder, rel))
            .collect();
        let landing = self.probe(library.as_ref(), all, Some(folder)).await;
        let release = match identify::identify(library.as_ref(), &landing, name).await {
            Outcome::Matched(summary) => summary.best().map(|found| {
                let mut audio = found.release.audio_tracks().peekable();
                let fulfills =
                    audio.peek().is_some() && audio.all(|(_, track)| summary.owns(track));
                (found.release.clone(), fulfills)
            }),
            Outcome::Busy => return FolderRun::Busy,
            Outcome::Unavailable(_) | Outcome::AcoustidUnavailable => {
                return FolderRun::Waits;
            }
            Outcome::Closed => return FolderRun::Stopped,
            Outcome::Review { .. } => None,
        };
        let sidecars = if shared_folder || item.folder_name.is_empty() {
            Vec::new()
        } else {
            let (root, album) = (folder.to_path_buf(), item.folder_name.clone());
            tokio::task::spawn_blocking(move || crate::import_folder::walk::sidecars(&root, &album))
                .await
                .unwrap_or_default()
        };
        let count = already.len();
        let mut leaving = already;
        leaving.extend(sidecars.into_iter().map(|(below, _)| below));
        let imported = ItemRecord {
            status: DropItemStatus::Imported,
            detail: Some(format!(
                "Imported {count} {}.",
                if count == 1 { "file" } else { "files" }
            )),
            reason_code: None,
            release_group_mbid: release
                .as_ref()
                .map(|(release, _)| release.release_group_id.clone())
                .or(item.release_group_mbid.clone()),
            album_title: release
                .as_ref()
                .map(|(release, _)| release.title.clone())
                .or(item.album_title.clone()),
            artist_name: release
                .as_ref()
                .map(|(release, _)| release.artist_text())
                .or(item.artist_name.clone()),
            files_imported: item
                .files_imported
                .saturating_add(i64::try_from(count).unwrap_or(i64::MAX)),
            staging_paths: leaving,
            ..item
        };
        if !self.record(job, &imported, &[], None, false).await.written {
            return FolderRun::PassOver;
        }
        if let Some((release, fulfills)) = release {
            self.after_import(job, &release, count, fulfills).await;
        }
        FolderRun::Done
    }

    /// Every file of an import-folder album waits for a person: its audio
    /// for `reason`, unreadable files as unreadable, samples as samples.
    /// `done` are files already in the library, which only wait to leave
    /// the folder.
    async fn folder_wait(
        &self,
        job: &JobRecord,
        item: ItemRecord,
        landing: &Landing,
        reason: Reason,
        specifics: Option<String>,
        done: Vec<String>,
    ) {
        let detail = specifics.clone().unwrap_or_default();
        let fates: Vec<Fate> = landing
            .audio
            .iter()
            .map(|file| Fate::held_file(file, reason, &detail))
            .chain(
                landing
                    .unreadable
                    .iter()
                    .map(|path| Fate::held(path.clone(), Reason::Corrupt, "")),
            )
            .chain(
                landing
                    .samples
                    .iter()
                    .map(|path| Fate::held(path.clone(), Reason::Samples, "")),
            )
            .collect();
        let status = if fates.is_empty() {
            DropItemStatus::Skipped
        } else {
            DropItemStatus::NeedsReview
        };
        let mut settled = settled(item, status, reason, specifics);
        settled.staging_paths = done;
        self.record(job, &settled, &fates, None, false).await;
    }

    /// Every staged file of an item waits in the held list for `reason`,
    /// carrying probed audio properties and tags for paths in `landing.audio`.
    async fn wait_whole(
        &self,
        job: &JobRecord,
        item: ItemRecord,
        landing: &Landing,
        reason: Reason,
        specifics: Option<String>,
    ) {
        let detail = specifics.clone().unwrap_or_default();
        let probed: std::collections::HashMap<&Path, &crate::landing::probe::LandedFile> = landing
            .audio
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect();
        let fates: Vec<Fate> = item
            .staging_paths
            .iter()
            .map(|path| match probed.get(Path::new(path)) {
                Some(file) => Fate::held_file(file, reason, &detail),
                None => Fate::held(PathBuf::from(path), reason, &detail),
            })
            .collect();
        let review = settled(item, DropItemStatus::NeedsReview, reason, specifics);
        self.record(job, &review, &fates, None, false).await;
    }

    /// Put an identified item's files in the library and work out what
    /// became of each file and of the item. Nothing is written here:
    /// [`Self::finish`] records it.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn organise(
        &self,
        job: &JobRecord,
        mut item: ItemRecord,
        library: &dyn LandingLibrary,
        landing: &Landing,
        summary: &MatchSummary,
        manual: bool,
        shared_folder: bool,
    ) -> Organised {
        let from_folder = job.source == DropJobSource::ImportFolder;
        let all_wait = |item: ItemRecord, reason: Reason, specifics: Option<String>| {
            all_waiting(landing, from_folder, item, reason, specifics)
        };
        let Some(found) = summary.best() else {
            let (item, fates) = all_wait(item, Reason::NoAlbumMatch, None);
            return Organised {
                item,
                fates,
                consumed: Vec::new(),
                upload_sidecars: Vec::new(),
                release: droppedneedle_library::matching::Release::default(),
                placed: 0,
                fulfills: false,
                deferred: None,
            };
        };
        let release = &found.release;
        let Some((_, file_plan, pairing)) =
            album_pairing(summary, landing.audio.len(), manual, true)
        else {
            let (item, fates) = all_wait(item, Reason::NoAlbumMatch, None);
            return Organised {
                item,
                fates,
                consumed: Vec::new(),
                upload_sidecars: Vec::new(),
                release: release.clone(),
                placed: 0,
                fulfills: false,
                deferred: None,
            };
        };
        let folder = PathBuf::from(&job.staging_dir);
        let (origin, sidecars) = batch_origin(job, &item, landing, shared_folder).await;
        let batch = intake::IntakeBatch {
            files: landing
                .audio
                .iter()
                .map(|file| intake::IntakeFile {
                    file: file.clone(),
                    held_for: None,
                    set_aside: false,
                })
                .collect(),
            target: intake::Target {
                release: release.clone(),
                join: None,
                asked: Vec::new(),
                require_tag_write: false,
                read_only_tag_reason: None,
                health_replace_ids: std::collections::HashSet::new(),
            },
            origin,
            gate: if manual {
                intake::Gate::PersonChoseAlbum
            } else {
                intake::Gate::Automatic
            },
            owner: job.user_id.clone(),
            holders: job.uploader(),
            sidecars,
            forensics: intake::ForensicsPolicy::default(),
        };
        let pairing_of = |file: usize, track: Option<usize>| {
            let track = track.or_else(|| found.scored.pair_for(file).map(|pair| pair.track))?;
            let on = release.tracks.get(track)?;
            Some(HeldPairing {
                release_mbid: Some(release.id.clone()),
                release_track_mbid: Some(on.id.clone()),
                recording_mbid: Some(on.recording_id.clone()),
                disc_number: Some(i64::from(on.disc.max(1))),
                track_number: Some(i64::from(on.position)),
                track_title: Some(on.title.clone()),
                expected_duration_seconds: on.length_ms.map(|ms| ms as f64 / 1000.0),
            })
        };
        let placed = match intake::place(library, &batch, pairing, None).await {
            Ok(placed) => placed,
            Err(deferred) => {
                tracing::warn!(item_id = item.id, detail = %deferred.detail, "library could not take a drop import");
                // An automatic upload is held paired, so the held list retries
                // it by itself, a wait for AcoustID included (checked as an
                // automatic import is); a person's Match answers busy and
                // changes nothing.
                let (reason, specifics, put_off) = put_off(deferred);
                let (item, mut fates) = all_wait(item, reason, specifics);
                for (file, fate) in fates.iter_mut().take(landing.audio.len()).enumerate() {
                    fate.pairing = pairing_of(file, None);
                }
                return Organised {
                    item,
                    fates,
                    consumed: Vec::new(),
                    upload_sidecars: Vec::new(),
                    release: release.clone(),
                    placed: 0,
                    fulfills: false,
                    deferred: Some(put_off),
                };
            }
        };

        let mut done = Counts {
            expected: release.audio_tracks().count(),
            tags_kept: placed.tags_kept,
            ..Counts::default()
        };
        let mut imported_tracks: HashSet<usize> = HashSet::new();
        // Imported and already owned uploads are consumed; the rest wait
        // for a person, never deleted.
        let mut consumed: Vec<PathBuf> = Vec::new();
        let mut fates: Vec<Fate> = Vec::new();
        let mut first_held: Option<Reason> = None;
        for (file, outcome) in placed.outcomes.iter().enumerate() {
            let path = landing.audio[file].path.clone();
            let (outcome, track, evidence) = match outcome {
                intake::Outcome::Imported {
                    track: Some(track),
                    upgraded,
                } => {
                    done.imported += 1;
                    done.upgraded += usize::from(*upgraded);
                    imported_tracks.insert(*track);
                    consumed.push(path.clone());
                    (FileFate::Imported, Some(*track), None)
                }
                intake::Outcome::Imported { track: None, .. } => {
                    done.bonus += 1;
                    consumed.push(path.clone());
                    (FileFate::Imported, None, None)
                }
                // The import folder's file is a person's own copy: one no
                // better than the library's waits for them, never removed.
                intake::Outcome::AlreadyOwned { track } if from_folder => {
                    first_held.get_or_insert(Reason::NoBetterThanYours);
                    (
                        FileFate::Held(Reason::NoBetterThanYours, String::new()),
                        Some(*track),
                        None,
                    )
                }
                intake::Outcome::AlreadyOwned { track } => {
                    done.owned += 1;
                    consumed.push(path.clone());
                    (FileFate::Owned, Some(*track), None)
                }
                intake::Outcome::Held {
                    reason,
                    detail,
                    track,
                    evidence,
                    ..
                } => {
                    match reason {
                        Reason::TargetOccupied => done.occupied += 1,
                        Reason::UpgradeBlocked => {
                            tracing::warn!(
                                item_id = item.id,
                                "library copy not taken away; the upgrade waits for review"
                            );
                            done.blocked += 1;
                        }
                        _ => {}
                    }
                    first_held.get_or_insert(*reason);
                    (
                        FileFate::Held(*reason, detail.clone()),
                        *track,
                        evidence.clone(),
                    )
                }
                // Not paired with any track: it waits, unpaired.
                intake::Outcome::Untouched => (
                    FileFate::Held(Reason::NoAlbumMatch, String::new()),
                    None,
                    None,
                ),
            };
            let pairing = match outcome {
                FileFate::Held(..) => pairing_of(file, track),
                _ => None,
            };
            fates.push(Fate {
                path,
                pairing,
                audio: HeldAudio::from_landed(&landing.audio[file]),
                outcome,
                evidence,
            });
        }
        fates.extend(
            landing
                .samples
                .iter()
                .map(|path| Fate::held(path.clone(), Reason::Samples, "")),
        );
        fates.extend(unreadable_fates(landing, from_folder));
        done.waiting = fates
            .iter()
            .filter(|fate| matches!(fate.outcome, FileFate::Held(..)))
            .count();
        let owned_tracks: HashSet<usize> = found
            .scored
            .pairs
            .iter()
            .filter(|pair| file_plan.owned.contains(&pair.local))
            .map(|pair| pair.track)
            .collect();
        done.covered = release
            .audio_tracks()
            .filter(|(index, track)| {
                imported_tracks.contains(index)
                    || owned_tracks.contains(index)
                    || summary.owns(track)
            })
            .count();

        let unreadable = landing.unreadable.len();
        let placed = done.imported + done.bonus;
        let fulfills = done.imported > 0
            && done.covered == done.expected
            && done.expected > 0
            && unreadable == 0
            && done.occupied == 0
            && done.blocked == 0;
        item.release_group_mbid = Some(release.release_group_id.clone());
        item.album_title = Some(release.title.clone());
        item.artist_name = Some(release.artist_text());
        item.files_imported = item
            .files_imported
            .saturating_add(i64::try_from(placed).unwrap_or(i64::MAX));
        // What went in leaves the import folder once the library holds its
        // bytes; the sidecars with it, those the library took. Upload items
        // retain their staged paths so sibling split items remain identifiable.
        if from_folder {
            let mut leaving: Vec<String> = consumed
                .iter()
                .map(|path| rel_below(&folder, path))
                .collect();
            if placed > 0 {
                leaving.extend(
                    batch
                        .sidecars
                        .iter()
                        .map(|sidecar| rel_below(&folder, &sidecar.path)),
                );
            }
            item.staging_paths = leaving;
        }
        let upload_sidecars = if !from_folder && placed > 0 {
            batch
                .sidecars
                .iter()
                .map(|sidecar| sidecar.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let item = item_outcome(item, &fates, first_held, &done, unreadable, fulfills);
        Organised {
            item,
            fates,
            consumed,
            upload_sidecars,
            release: release.clone(),
            placed,
            fulfills,
            deferred: None,
        }
    }
}
