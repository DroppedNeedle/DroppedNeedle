//! Held-list import placement, release matching, and download task settlement.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppedneedle_library::identify::sources::HeardAudio;
use droppedneedle_library::matching::Release;

use super::tend::{
    Asker, Decided, asking_owner, job_source, probe_files, probe_held, read_release, refused,
    staging_name, track_on,
};
use super::{Acted, HeldError, HeldService};
use crate::dispatch::DispatchOrigin;
use crate::downloads::plan::PlannedAlbum;
use crate::downloads::state::TaskStatus;
use crate::downloads::store::TaskRow;
use crate::drop_import::identify;
use crate::held::store::{Entry, EntryOrigin, FileState, HeldFile, Pairing};
use crate::intake::{self, Gate, IntakeBatch, IntakeFile, Origin, Outcome};
use crate::landing::ports::LandingLibrary;
use crate::landing::specs;
use crate::reason::Reason;
use crate::requests::settle::held_import_holders;

impl HeldService {
    /// Place held files as a person's choice: one batch per download they
    /// came from, each with that download's plan, so a file fetched for a
    /// copy joins it and a version replaces yours.
    pub(super) async fn place(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
        actor: Option<&str>,
        asker: Asker,
        preheard: Option<&HashMap<i64, HeardAudio>>,
    ) -> Result<Acted, HeldError> {
        let mut groups: Vec<Vec<HeldFile>> = Vec::new();
        for file in files {
            match groups
                .iter_mut()
                .find(|group| group[0].source_task_id == file.source_task_id)
            {
                Some(group) => group.push(file),
                None => groups.push(vec![file]),
            }
        }
        let mut acted = Acted::default();
        for group in groups {
            self.place_group(entry, group, actor, asker, preheard, &mut acted)
                .await?;
        }
        Ok(acted)
    }

    async fn place_group(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
        actor: Option<&str>,
        asker: Asker,
        preheard: Option<&HashMap<i64, HeardAudio>>,
        acted: &mut Acted,
    ) -> Result<(), HeldError> {
        let library = self.library();
        if matches!(
            entry.origin,
            EntryOrigin::Upload | EntryOrigin::ImportFolder
        ) && files.iter().any(|file| !file.is_paired())
        {
            return Err(HeldError::Refused(
                "These files are not paired with any track yet. Pick the album with Match."
                    .to_owned(),
            ));
        }
        let mut paths = Vec::with_capacity(files.len());
        for file in &files {
            let Some(path) = self.on_disk(entry, file).await? else {
                return Err(HeldError::Refused(
                    "The held file is no longer on disk. Download the album again.".to_owned(),
                ));
            };
            paths.push(path);
        }
        let first = &files[0];
        let (task, target) = self.task_target(first).await?;
        let (release, join) = self
            .release_for(&library, entry, first, target.as_ref(), asker)
            .await?;
        let mut batch_files = Vec::with_capacity(files.len());
        let mut pairing = intake::Pairing::default();
        for (index, (file, path)) in files.iter().zip(&paths).enumerate() {
            // A file whose quality cannot be read is never judged against
            // your copy: that could replace it with something unplayable.
            let Some(probed) = probe_held(path).await else {
                return Err(HeldError::Refused(
                    "The held file could not be read to compare its quality with your copy, \
                     so nothing was changed. Play it to check it, or discard it."
                        .to_owned(),
                ));
            };
            let track = track_on(&release, &file.pairing).ok_or_else(|| {
                HeldError::Refused(
                    "This track is not on the edition chosen for the album. Choose the edition \
                     it belongs to on the album page, or discard the file."
                        .to_owned(),
                )
            })?;
            // A song from another edition of the album adds the song and
            // leaves the album's match alone, as at its landing.
            let set_aside = target.as_ref().is_some_and(|target| {
                crate::landing::matching::song_from_another_edition(target, &probed, &release)
                    .is_some()
            });
            batch_files.push(IntakeFile {
                file: probed,
                held_for: asker.answers(file.reason).then_some(file.reason),
                set_aside,
            });
            // Every file is compared with the library's copies of its
            // track; with none there, it is placed as it is.
            pairing.owned.push((index, track));
        }
        let folder = match entry.origin {
            EntryOrigin::ImportFolder => Some(self.import_folder_of(entry).await?),
            EntryOrigin::Upload | EntryOrigin::Download => None,
        };
        let (sidecars, import_sidecar_rels, upload_sidecar_rels) = match (entry.origin, &folder) {
            (EntryOrigin::ImportFolder, Some(folder)) => {
                let shared = entry.group_key.starts_with("import-loose:")
                    || match entry.drop_item_id {
                        Some(item_id) => self.drops.shares_folder(item_id).await,
                        None => true,
                    };
                if shared {
                    (Vec::new(), Vec::new(), Vec::new())
                } else {
                    let albums = files
                        .iter()
                        .map(|file| crate::import_folder::walk::album_folder(&file.path))
                        .collect();
                    let sidecars =
                        crate::import_folder::walk::collect_sidecars(folder.clone(), albums).await;
                    let rels: Vec<String> = sidecars
                        .iter()
                        .filter_map(|sidecar| {
                            sidecar
                                .path
                                .strip_prefix(folder)
                                .ok()
                                .map(|rel| rel.to_string_lossy().into_owned())
                        })
                        .collect();
                    (sidecars, rels, Vec::new())
                }
            }
            (EntryOrigin::Upload, _) => {
                let shared = match entry.drop_item_id {
                    Some(item_id) => self.drops.upload_shares_staging_dir(item_id).await,
                    None => true,
                };
                if shared {
                    (Vec::new(), Vec::new(), Vec::new())
                } else {
                    let mut by_job: HashMap<String, Vec<String>> = HashMap::new();
                    for file in &files {
                        if let Some((job_id, below_job)) = file.path.split_once('/') {
                            let album = crate::import_folder::walk::album_folder(below_job);
                            if !album.is_empty() {
                                by_job.entry(job_id.to_owned()).or_default().push(album);
                            }
                        }
                    }
                    let mut sidecars = Vec::new();
                    let mut rels = Vec::new();
                    for (job_id, albums) in by_job {
                        let Some(job_dir) = crate::held::below(&self.folders.drop, &job_id) else {
                            continue;
                        };
                        let found =
                            crate::import_folder::walk::collect_sidecars(job_dir, albums).await;
                        for sidecar in &found {
                            if let Ok(rel) = sidecar.path.strip_prefix(&self.folders.drop) {
                                rels.push(rel.to_string_lossy().into_owned());
                            }
                        }
                        sidecars.extend(found);
                    }
                    (sidecars, Vec::new(), rels)
                }
            }
            _ => (Vec::new(), Vec::new(), Vec::new()),
        };
        let strict_forensics = target
            .as_ref()
            .is_some_and(specs::Target::is_health_replace);
        let health_replace_ids = target
            .as_ref()
            .map(|target| target.health_replace_ids.clone())
            .unwrap_or_default();
        let origin = self.origin_of(entry, first, task.as_ref(), folder, strict_forensics);
        let presser = match asker {
            Asker::Person { admin, .. } => actor.map(|actor| (actor, admin)),
            Asker::Loop => None,
        };
        let holders = held_import_holders(
            &self.journal,
            presser,
            asking_owner(entry),
            task.as_ref(),
            self.now(),
        )
        .await?;
        let batch = IntakeBatch {
            files: batch_files,
            target: intake::Target {
                release: release.clone(),
                join,
                asked: target.map(|target| target.album_wanted).unwrap_or_default(),
                require_tag_write: false,
                read_only_tag_reason: None,
                health_replace_ids,
            },
            origin,
            gate: asker.gate(),
            owner: actor.map(str::to_owned),
            holders,
            sidecars,
            forensics: intake::ForensicsPolicy::default(),
        };
        let heard = preheard.and_then(|preheard| {
            files
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    preheard
                        .get(&file.id)
                        .cloned()
                        .map(|audio| (index.to_string(), audio))
                })
                .collect::<Option<HashMap<String, HeardAudio>>>()
        });
        let placement = match intake::place(library.as_ref(), &batch, pairing, heard).await {
            Ok(placement) => placement,
            Err(deferred) => {
                tracing::warn!(
                    entry_id = entry.id,
                    detail = %deferred.detail,
                    code = deferred.reason.code(),
                    "held import refused"
                );
                if deferred.reason == Reason::JournalUnreadable {
                    return Err(HeldError::Busy("held import".to_owned()));
                }
                if deferred.reason != Reason::LibraryChanged {
                    return Err(refused(deferred.reason));
                }
                // The library changed under the import twice: the files
                // stay held with the publisher's words, to try again.
                let ids: Vec<i64> = files.iter().map(|file| file.id).collect();
                let detail = deferred.detail.clone();
                self.write("held.rehold", move |rows, _| {
                    for id in &ids {
                        rows.rehold(*id, Reason::LibraryChanged, Some(&detail))?;
                    }
                    Ok(())
                })
                .await?;
                acted
                    .held
                    .extend(std::iter::repeat_n(Reason::LibraryChanged, files.len()));
                return Ok(());
            }
        };
        let mut imported: Vec<i64> = Vec::new();
        let mut reheld: Vec<(
            i64,
            Reason,
            String,
            Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
            crate::held::store::ForensicEvidence,
        )> = Vec::new();
        for (file, outcome) in files.iter().zip(&placement.outcomes) {
            match outcome {
                Outcome::Imported { .. } => imported.push(file.id),
                Outcome::Held {
                    reason,
                    detail,
                    evidence,
                    forensics,
                    ..
                } => {
                    // A file the person chose to replace yours stays chosen
                    // when your copy could not be taken away: once it can,
                    // the same button tries again. Preserve `UpgradeBlocked`
                    // on `LowerDynamicRange` overrides so the real recycle-bin
                    // failure stays visible and automatic retry can recover it.
                    let (reason, detail) = match (file.reason, reason) {
                        (
                            chosen @ (Reason::NoBetterThanYours | Reason::VersionLowerQuality),
                            Reason::UpgradeBlocked,
                        ) => (chosen, detail.clone()),
                        _ => (*reason, detail.clone()),
                    };
                    tracing::info!(
                        entry_id = entry.id,
                        file_id = file.id,
                        code = reason.code(),
                        detail,
                        "held file stays held"
                    );
                    reheld.push((file.id, reason, detail, evidence.clone(), forensics.clone()));
                    acted.held.push(reason);
                }
                // A person's import is never dropped as owned; the file
                // stays as it was.
                Outcome::AlreadyOwned { .. } | Outcome::Untouched => acted.held.push(file.reason),
            }
        }
        let (entry_id, item, now) = (entry.id, entry.drop_item_id, self.now());
        let entry_origin = entry.origin;
        let count = imported.len();
        let done = imported.clone();
        let went_in: Vec<HeldFile> = files
            .iter()
            .filter(|file| imported.contains(&file.id))
            .cloned()
            .collect();
        let mut pending_removals: Vec<String> =
            if entry_origin == EntryOrigin::ImportFolder && count > 0 {
                went_in.iter().map(|file| file.path.clone()).collect()
            } else {
                Vec::new()
            };
        if entry_origin == EntryOrigin::ImportFolder && count > 0 {
            for rel in &import_sidecar_rels {
                if !pending_removals.contains(rel) {
                    pending_removals.push(rel.clone());
                }
            }
        }
        let entry_resolved = self
            .write("held.import", move |rows, _| {
                if let Some(item) = item {
                    rows.add_item_imports(item, count)?;
                    if entry_origin == EntryOrigin::ImportFolder && !pending_removals.is_empty() {
                        rows.append_item_removals(item, &pending_removals, now)?;
                    }
                }
                rows.resolve(entry_id, &done, FileState::Imported, now)?;
                for (id, reason, detail, evidence, forensics) in &reheld {
                    rows.rehold_with_evidence(
                        *id,
                        *reason,
                        Some(detail),
                        evidence.as_ref(),
                        Some(forensics),
                    )?;
                }
                Ok(rows.first_held_reason(entry_id)?.is_none())
            })
            .await
            .map_err(|error| self.record_failed(entry_id, error))?;
        acted.imported += count;
        let consume_sidecars = if count > 0 {
            import_sidecar_rels.as_slice()
        } else {
            &[]
        };
        self.consume(entry, &went_in, consume_sidecars).await;
        if entry.origin == EntryOrigin::Upload && count > 0 && entry_resolved {
            for rel in &upload_sidecar_rels {
                crate::held::remove_copy(&self.folders.drop, rel).await;
            }
        }
        if count > 0 {
            tracing::info!(entry_id = entry.id, files = count, "held files imported");
            match (item, task) {
                (Some(item), _) => {
                    self.drops
                        .announce_import(&release.release_group_id, count, job_source(entry));
                    self.drops.tidy_item(item).await;
                }
                (None, Some(task)) => self.settle_task(&library, &task, &release).await,
                (None, None) => {}
            }
            if entry_origin == EntryOrigin::Download {
                self.worker.wake();
            }
        }
        Ok(())
    }

    /// The batch origin of an entry's files: the download they came from
    /// (its import staged under the entry's own name), or the upload.
    fn origin_of(
        &self,
        entry: &Entry,
        file: &HeldFile,
        task: Option<&TaskRow>,
        folder: Option<PathBuf>,
        strict_forensics: bool,
    ) -> Origin {
        match (entry.origin, entry.drop_item_id, folder) {
            (EntryOrigin::ImportFolder, Some(drop_item_id), Some(folder)) => Origin::Folder {
                drop_item_id,
                folders: vec![folder],
            },
            (EntryOrigin::Upload, Some(drop_item_id), _) => Origin::Upload { drop_item_id },
            _ => Origin::Download {
                task_id: file
                    .source_task_id
                    .clone()
                    .unwrap_or_else(|| staging_name(entry)),
                upgrade: task.is_some_and(|task| task.origin == DispatchOrigin::Upgrade),
                picked_by_person: task.is_some_and(|task| task.picked_by_person),
                strict_forensics,
                staging: Some(staging_name(entry)),
                downloads_folders: None,
                held_dir: self.folders.dir(file.root).map(Path::to_path_buf),
            },
        }
    }

    /// What the download a held file came from was for: its row, and its
    /// details and plan. `None` when the file names no download, or the
    /// download is gone. A plan that does not read is an error, never an
    /// empty plan: that would lose the copy the file joins.
    async fn task_target(
        &self,
        file: &HeldFile,
    ) -> Result<(Option<TaskRow>, Option<specs::Target>), HeldError> {
        let Some(task_id) = file.source_task_id.clone() else {
            return Ok((None, None));
        };
        let Some(task) = self.journal.read_task(&task_id).await? else {
            return Ok((None, None));
        };
        let (details, plan) = self
            .journal
            .read("downloads.held_plan", move |store| {
                Ok((store.task_details(&task_id)?, store.task_plan(&task_id)?))
            })
            .await?;
        let target = crate::landing::target_for(&task, &details, &plan);
        Ok((Some(task), Some(target)))
    }

    /// The release the files go into and the copy they join: the planned
    /// copy's release when the download was fetched for one, else the
    /// album's chosen edition, else the one the file was paired to. A file
    /// paired to another album than that (a curator's Match) goes on the
    /// album it was paired to, never back onto the one it was taken from.
    async fn release_for(
        &self,
        library: &Arc<dyn LandingLibrary>,
        entry: &Entry,
        file: &HeldFile,
        target: Option<&specs::Target>,
        asker: Asker,
    ) -> Result<(Release, Option<PlannedAlbum>), HeldError> {
        let priority = asker.priority();
        let unmatched = || {
            HeldError::Refused(
                "This file was never matched to an album, so it cannot be imported as it is. \
                 Match it to an album, or discard it."
                    .to_owned(),
            )
        };
        let paired = file
            .pairing
            .release_mbid
            .clone()
            .filter(|mbid| !mbid.is_empty());
        let planned = target.and_then(|target| target.planned_album.clone());
        let release_mbid = match &planned {
            Some(planned) => planned.release_mbid.clone(),
            None => match entry
                .release_group_mbid
                .as_deref()
                .filter(|mbid| !mbid.is_empty())
            {
                Some(group) => library
                    .chosen_edition(group)
                    .await?
                    .or_else(|| paired.clone())
                    .ok_or_else(unmatched)?,
                None => paired.clone().ok_or_else(unmatched)?,
            },
        };
        let release = read_release(library, entry, &release_mbid, priority).await?;
        // A paired edition MusicBrainz no longer has leaves the chosen one
        // when a person imports. The retry cannot tell which album that
        // edition was on (a curator may have matched the file away from
        // this one), so it waits for a person. One MusicBrainz could not be
        // asked about refuses for now: the pairing may name another album,
        // so the chosen one is never assumed.
        if let Some(paired) = paired.filter(|mbid| !release.answers_to(mbid)) {
            match library.release(&paired, priority).await {
                Ok(Some(other))
                    if !other
                        .release_group_id
                        .eq_ignore_ascii_case(&release.release_group_id) =>
                {
                    return Ok((other, None));
                }
                Ok(None) if asker == Asker::Loop => {
                    return Err(HeldError::Refused(
                        "The album this file was matched to is no longer on MusicBrainz. \
                         Match it again, or discard it."
                            .to_owned(),
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(entry_id = entry.id, ?error, "paired release lookup failed");
                    return Err(HeldError::Refused(
                        "MusicBrainz could not be reached to read the matched album's \
                         tracklist. Try again in a minute."
                            .to_owned(),
                    ));
                }
            }
        }
        Ok((release, planned))
    }

    /// Place a download's held files on the album a curator picked: one
    /// batch per download they came from, each paired by the app.
    pub(super) async fn match_download(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
        group: &str,
        actor: &str,
        admin: bool,
    ) -> Result<Acted, HeldError> {
        let actor = Some(actor);
        let library = self.library();
        let mut groups: Vec<Vec<HeldFile>> = Vec::new();
        for file in files {
            match groups
                .iter_mut()
                .find(|batch| batch[0].source_task_id == file.source_task_id)
            {
                Some(batch) => batch.push(file),
                None => groups.push(vec![file]),
            }
        }
        let mut acted = Acted::default();
        for files in groups {
            let mut paths = Vec::with_capacity(files.len());
            let mut kept = Vec::with_capacity(files.len());
            for file in files {
                if let Some(path) = self.on_disk(entry, &file).await? {
                    paths.push(path);
                    kept.push(file);
                }
            }
            if kept.is_empty() {
                continue;
            }
            let landing = probe_files(library.as_ref(), paths).await;
            // Files that no longer read are left as they are.
            let files: Vec<HeldFile> = kept
                .into_iter()
                .filter(|file| {
                    self.folders
                        .locate(file.root, &file.path)
                        .is_some_and(|path| landing.audio.iter().any(|audio| audio.path == path))
                })
                .collect();
            if files.is_empty() {
                return Err(HeldError::Refused(
                    "The held files could not be read as audio, so nothing was changed. Play \
                     them to check them, or discard them."
                        .to_owned(),
                ));
            }
            let summary = match identify::assigned(library.as_ref(), &landing, group).await {
                identify::Outcome::Matched(summary) => summary,
                identify::Outcome::Review { reason, .. } => return Err(refused(reason)),
                identify::Outcome::Busy | identify::Outcome::Closed => {
                    return Err(HeldError::Busy("held match edition read".to_owned()));
                }
                identify::Outcome::Unavailable(detail) => {
                    tracing::warn!(entry_id = entry.id, %detail, "held match: MusicBrainz unavailable");
                    return Err(refused(Reason::MusicbrainzUnavailable));
                }
                identify::Outcome::AcoustidUnavailable => {
                    return Err(refused(Reason::AcoustidUnavailable));
                }
            };
            let Some((found, _, pairing)) =
                crate::drop_import::album_pairing(&summary, landing.audio.len(), true, false)
            else {
                return Err(refused(Reason::NoAlbumMatch));
            };
            let release = found.release.clone();
            let first = &files[0];
            let (task, target) = self.task_target(first).await?;
            let strict_forensics = target
                .as_ref()
                .is_some_and(specs::Target::is_health_replace);
            let holders = held_import_holders(
                &self.journal,
                actor.map(|actor| (actor, admin)),
                asking_owner(entry),
                task.as_ref(),
                self.now(),
            )
            .await?;
            let forensics = self
                .journal
                .policy()
                .map(|p| intake::ForensicsPolicy::from_download_policy(&p))
                .unwrap_or_default();
            let same_release = target.as_ref().is_some_and(|target| {
                target
                    .release_group_mbid
                    .eq_ignore_ascii_case(&release.release_group_id)
            });
            let (join, asked, health_replace_ids) = if same_release {
                (
                    target
                        .as_ref()
                        .and_then(|target| target.planned_album.clone()),
                    target
                        .as_ref()
                        .map(|target| target.album_wanted.clone())
                        .unwrap_or_default(),
                    target
                        .as_ref()
                        .map(|target| target.health_replace_ids.clone())
                        .unwrap_or_default(),
                )
            } else {
                (None, Vec::new(), std::collections::HashSet::new())
            };
            let batch = IntakeBatch {
                files: landing
                    .audio
                    .iter()
                    .map(|file| IntakeFile {
                        file: file.clone(),
                        held_for: None,
                        set_aside: false,
                    })
                    .collect(),
                target: intake::Target {
                    release: release.clone(),
                    join,
                    asked,
                    require_tag_write: false,
                    read_only_tag_reason: None,
                    health_replace_ids,
                },
                origin: self.origin_of(entry, first, task.as_ref(), None, strict_forensics),
                gate: Gate::PersonChoseAlbum,
                owner: actor.map(str::to_owned),
                holders,
                sidecars: Vec::new(),
                forensics,
            };
            let placement = intake::place(library.as_ref(), &batch, pairing, None)
                .await
                .map_err(|deferred| {
                    tracing::warn!(entry_id = entry.id, detail = %deferred.detail, "held match refused");
                    if deferred.reason == Reason::JournalUnreadable {
                        return HeldError::Busy("held match import".to_owned());
                    }
                    refused(deferred.reason)
                })?;
            if let Some(rejection) = placement.rejected {
                return Err(refused(rejection.code));
            }
            let by_path = |path: &Path| {
                files.iter().find(|file| {
                    self.folders
                        .locate(file.root, &file.path)
                        .is_some_and(|located| located == path)
                })
            };
            let mut decided: Vec<Decided> = Vec::new();
            let mut consumed = Vec::new();
            for (audio, outcome) in landing.audio.iter().zip(&placement.outcomes) {
                let Some(file) = by_path(&audio.path) else {
                    continue;
                };
                match outcome {
                    Outcome::Imported { .. } => {
                        acted.imported += 1;
                        consumed.push(file.clone());
                        decided.push((file.id, Some(FileState::Imported), None));
                    }
                    Outcome::AlreadyOwned { .. } => {
                        acted.owned += 1;
                        consumed.push(file.clone());
                        decided.push((file.id, Some(FileState::AlreadyOwned), None));
                    }
                    Outcome::Held {
                        reason,
                        detail,
                        track,
                        evidence,
                        forensics,
                    } => {
                        acted.held.push(*reason);
                        let pairing = track
                            .and_then(|track| release.tracks.get(track))
                            .map(|on| Pairing {
                                release_mbid: Some(release.id.clone()),
                                release_track_mbid: Some(on.id.clone()),
                                recording_mbid: Some(on.recording_id.clone()),
                                disc_number: Some(i64::from(on.disc.max(1))),
                                track_number: Some(i64::from(on.position)),
                                track_title: Some(on.title.clone()),
                                expected_duration_seconds: on
                                    .length_ms
                                    .map(|ms| ms as f64 / 1000.0),
                            })
                            .unwrap_or_else(|| file.pairing.clone());
                        decided.push((
                            file.id,
                            None,
                            Some((
                                *reason,
                                detail.clone(),
                                pairing,
                                evidence.clone(),
                                forensics.clone(),
                            )),
                        ));
                    }
                    Outcome::Untouched => acted.held.push(file.reason),
                }
            }
            let (entry_id, now) = (entry.id, self.now());
            let match_group = release.release_group_id.clone();
            let match_artist = release.artist_text();
            let match_album = release.title.clone();
            self.write("held.match", move |rows, _| {
                for (id, state, held) in &decided {
                    if let Some(state) = state {
                        rows.resolve(entry_id, &[*id], *state, now)?;
                    }
                    if let Some((reason, detail, pairing, evidence, forensics)) = held {
                        rows.rehold_with_evidence(
                            *id,
                            *reason,
                            Some(detail),
                            evidence.as_ref(),
                            Some(forensics),
                        )?;
                        rows.pair(*id, pairing)?;
                    }
                }
                if rows.first_held_reason(entry_id)?.is_some() {
                    rows.update_entry_identity(
                        entry_id,
                        Some(&match_group),
                        Some(&match_artist),
                        Some(&match_album),
                    )?;
                }
                Ok(())
            })
            .await
            .map_err(|error| self.record_failed(entry_id, error))?;
            self.consume(entry, &consumed, &[]).await;
            if let Some(task) = task
                && acted.imported > 0
            {
                self.settle_task(&library, &task, &release).await;
            }
            if !consumed.is_empty() {
                self.worker.wake();
            }
        }
        Ok(acted)
    }

    /// The import may have made the album whole (or finished replacing an
    /// upgrade's held tracks): then a failed or partial source task
    /// completes, so it stops waiting on a retry it no longer needs. Best
    /// effort: the import already stuck.
    pub(super) async fn settle_task(
        &self,
        library: &Arc<dyn LandingLibrary>,
        task: &TaskRow,
        release: &Release,
    ) {
        if !matches!(task.status, TaskStatus::Failed | TaskStatus::Partial) {
            return;
        }
        let task_id = task.id.clone();
        let probe = task_id.clone();
        // Only the task's own held files keep it from completing: the
        // import may have made its album whole.
        match self
            .read("held.holds_own_file", move |rows| {
                rows.holds_own_file(&probe)
            })
            .await
        {
            Ok(false) => {}
            Ok(true) => return,
            Err(error) => {
                tracing::warn!(%task_id, %error, "held files unreadable after a held import");
                return;
            }
        }
        if task.download_type != "track" && task.origin != DispatchOrigin::Upgrade {
            let owned = library.owned(&release.release_group_id, None).await;
            let mut audio = release.audio_tracks().peekable();
            let whole = audio.peek().is_some()
                && audio.all(|(_, track)| {
                    owned
                        .release_tracks
                        .contains(&track.id.to_ascii_lowercase())
                        || owned
                            .recordings
                            .contains(&track.recording_id.to_ascii_lowercase())
                });
            if !whole {
                return;
            }
        }
        let now = self.db.now_unix_f64();
        let id = task_id.clone();
        match self
            .journal
            .run("downloads.held_settle", move |store| {
                store.complete_after_manual_import(&id, now)
            })
            .await
        {
            Ok(true) => self.worker.announce_completed(task).await,
            Ok(false) => {}
            Err(error) => tracing::warn!(%task_id, %error, "task not settled after a held import"),
        }
    }
}
