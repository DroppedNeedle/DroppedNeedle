//! Local-only placement, folder settlement, SQLite recording, notifications, and staging cleanup.

use std::path::{Path, PathBuf};

use super::identify;
use super::outcomes::{
    all_waiting, batch_origin, item_outcome, named, plugin_source, put_off, rel_below,
    remove_empty_dirs, unreadable_fates,
};
use super::store::{self, DropItemStatus, DropJobSource, DropJobStatus, ItemRecord, JobRecord};
use super::{
    Counts, DropImports, Fate, FileFate, FolderRun, HeldAudio, Organised, RecordOutcome, sql,
};
use crate::flows::seams::FlowEvent;
use crate::held::store::{
    Entry, EntryOrigin, FileState, GroupKey, HeldRows, NewEntry, NewFile, Pairing as HeldPairing,
};
use crate::intake;
use crate::landing::canonical_dirs;
use crate::landing::ports::LandingLibrary;
use crate::landing::probe::{Landing, probe_beneath};
use crate::reason::Reason;
use crate::requests::models::RequestKind;
use crate::requests::settle::announce_fulfilled;
use droppedneedle_kernel::events::{DropImportUpdated, RequestImported, UserNotice, new_event_id};

impl DropImports {
    /// Put an item nothing identified in the library as a local-only album
    /// (see [`identify::local_only`] for when it may), and work out what
    /// became of each file. Files whose names would split, that name
    /// nothing, or that the library already has wait as an album not
    /// worked out. Nothing is written here: [`Self::finish`] records it.
    pub(super) async fn place_local(
        &self,
        job: &JobRecord,
        item: ItemRecord,
        library: &dyn LandingLibrary,
        landing: &Landing,
        folder: &str,
        shared_folder: bool,
    ) -> Organised {
        let from_folder = job.source == DropJobSource::ImportFolder;
        let hold = |item: ItemRecord, reason, specifics, deferred| {
            let (item, fates) = all_waiting(landing, from_folder, item, reason, specifics);
            Organised {
                item,
                fates,
                consumed: Vec::new(),
                upload_sidecars: Vec::new(),
                release: droppedneedle_library::matching::Release::default(),
                placed: 0,
                fulfills: false,
                deferred,
            }
        };
        let local = match identify::local_only(landing, folder) {
            Ok(local) => local,
            Err(specifics) => {
                return hold(
                    named(item, landing, folder),
                    Reason::NoAlbumMatch,
                    specifics,
                    None,
                );
            }
        };
        let mut item = ItemRecord {
            album_title: Some(local.title.clone()),
            artist_name: Some(local.album_artist.clone()),
            release_group_mbid: None,
            ..item
        };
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
                release: droppedneedle_library::matching::Release::default(),
                join: None,
                asked: Vec::new(),
                require_tag_write: false,
                read_only_tag_reason: None,
                health_replace_ids: std::collections::HashSet::new(),
            },
            origin,
            gate: intake::Gate::Automatic,
            owner: job.user_id.clone(),
            holders: job.uploader(),
            sidecars,
            forensics: intake::ForensicsPolicy::default(),
        };
        let placed = match intake::place_local(library, &batch, &local).await {
            Ok(placed) => placed,
            // The library already has it: the files wait, told which album.
            Err(deferred) if deferred.reason == Reason::NoAlbumMatch => {
                return hold(item, Reason::NoAlbumMatch, Some(deferred.detail), None);
            }
            Err(deferred) => {
                tracing::warn!(item_id = item.id, detail = %deferred.detail, "library could not take a local-only album");
                let (reason, specifics, told) = put_off(deferred);
                return hold(item, reason, specifics, Some(told));
            }
        };
        let mut done = Counts {
            local: true,
            ..Counts::default()
        };
        let mut consumed: Vec<PathBuf> = Vec::new();
        let mut fates: Vec<Fate> = Vec::new();
        let mut first_held: Option<Reason> = None;
        for (file, outcome) in placed.outcomes.iter().enumerate() {
            let path = landing.audio[file].path.clone();
            let outcome = match outcome {
                intake::Outcome::Imported { .. } => {
                    done.imported += 1;
                    consumed.push(path.clone());
                    FileFate::Imported
                }
                intake::Outcome::Held { reason, detail, .. } => {
                    if *reason == Reason::TargetOccupied {
                        done.occupied += 1;
                    }
                    first_held.get_or_insert(*reason);
                    FileFate::Held(*reason, detail.clone())
                }
                intake::Outcome::AlreadyOwned { .. } | intake::Outcome::Untouched => {
                    FileFate::Held(Reason::NoAlbumMatch, String::new())
                }
            };
            fates.push(Fate {
                path,
                pairing: None,
                audio: HeldAudio::from_landed(&landing.audio[file]),
                outcome,
                evidence: None,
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
        let placed = done.imported;
        item.files_imported = item
            .files_imported
            .saturating_add(i64::try_from(placed).unwrap_or(i64::MAX));
        // What went in leaves the import folder once the library holds its
        // bytes, its sidecars with it. Upload items keep their staged paths so
        // sibling split items remain identifiable across held actions.
        if from_folder {
            let folder = PathBuf::from(&job.staging_dir);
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
        let item = item_outcome(
            item,
            &fates,
            first_held,
            &done,
            landing.unreadable.len(),
            false,
        );
        Organised {
            item,
            fates,
            consumed,
            upload_sidecars,
            release: droppedneedle_library::matching::Release::default(),
            placed,
            fulfills: false,
            deferred: None,
        }
    }

    /// An import-folder album organised: a wait every album shares leaves it
    /// queued; otherwise it is recorded, files a publish of it already
    /// placed (`already`) and their sidecars leaving with the rest.
    pub(super) async fn settle_folder(
        &self,
        job: &JobRecord,
        folder: &Path,
        mut organised: Organised,
        already: Vec<String>,
        shared_folder: bool,
    ) -> FolderRun {
        // Distinguish transient DB busy, mid-pass library off, and global
        // library outages (disk full, missing folder, unreadable library,
        // AcoustID outage) from genuine per-album faults (naming script,
        // tags unsupported, library changed), which hold as leftovers.
        match organised.deferred {
            Some(Reason::JournalUnreadable) => {
                tracing::info!(
                    item_id = organised.item.id,
                    "import folder: database busy; the album waits"
                );
                return FolderRun::Busy;
            }
            Some(Reason::LibraryOff) => {
                tracing::info!(
                    item_id = organised.item.id,
                    "import folder: library switched off; the album waits"
                );
                return FolderRun::LibraryOff;
            }
            Some(
                reason @ (Reason::LibraryFolderMissing
                | Reason::LibraryUnavailable
                | Reason::AcoustidUnavailable),
            ) => {
                tracing::info!(
                    item_id = organised.item.id,
                    code = reason.code(),
                    "import folder: the library put the album off; it waits"
                );
                return FolderRun::Waits;
            }
            _ => {}
        }
        // Sidecars an earlier publish placed leave with its files, unless
        // the folder is shared across split albums or loose at root.
        if !already.is_empty() && !shared_folder && !organised.item.folder_name.is_empty() {
            let (root, album) = (folder.to_path_buf(), organised.item.folder_name.clone());
            let sidecars = tokio::task::spawn_blocking(move || {
                crate::import_folder::walk::sidecars(&root, &album)
            })
            .await
            .unwrap_or_default();
            for (below, _) in sidecars {
                if !organised.item.staging_paths.contains(&below) {
                    organised.item.staging_paths.push(below);
                }
            }
        }
        organised.item.staging_paths.extend(already);
        self.finish(job, organised, None, false).await;
        FolderRun::Done
    }

    /// Write what organising an item did, then remove the files it
    /// consumed and settle requests. A hand match passes the entry it
    /// claimed and `update_entry_identity = true`.
    pub(super) async fn finish(
        &self,
        job: &JobRecord,
        organised: Organised,
        entry: Option<&Entry>,
        update_entry_identity: bool,
    ) {
        let Organised {
            item,
            fates,
            mut consumed,
            upload_sidecars,
            release,
            placed,
            fulfills,
            ..
        } = organised;
        let outcome = self
            .record(job, &item, &fates, entry, update_entry_identity)
            .await;
        // The import folder's files leave it only by its own check, once
        // the library holds their exact bytes.
        if outcome.written && job.source == DropJobSource::Upload {
            if outcome.entry_resolved {
                consumed.extend(upload_sidecars);
            }
            intake::dispose::remove_sources(consumed, vec![self.root.clone()]).await;
        }
        self.tidy(job).await;
        // A local-only album names no release to tell anyone about.
        if placed > 0 && !release.id.is_empty() {
            self.after_import(job, &release, placed, fulfills).await;
        }
        self.publish(job.user_id.as_deref(), &job.id);
    }

    /// Settle a processing item and its files in one transaction: files
    /// still waiting join the item's entry in the held list (made for it,
    /// or the one a hand match claimed), and the claimed entry's files that
    /// went in or were already in the library are decided. Answers whether
    /// it was written and whether zero held files remain; a lost race or a
    /// failure is logged.
    pub(super) async fn record(
        &self,
        job: &JobRecord,
        item: &ItemRecord,
        fates: &[Fate],
        entry: Option<&Entry>,
        update_entry_identity: bool,
    ) -> RecordOutcome {
        self.record_with_key(job, item, fates, entry, update_entry_identity, None)
            .await
    }

    /// Like [`Self::record`], allowing loose import-folder chunks to supply a
    /// shared [`GroupKey::ImportLoose`] bucket key and settling non-owner
    /// chunks cleanly when their held files join an earlier chunk's bucket.
    pub(super) async fn record_with_key(
        &self,
        job: &JobRecord,
        item: &ItemRecord,
        fates: &[Fate],
        entry: Option<&Entry>,
        update_entry_identity: bool,
        group_key: Option<GroupKey>,
    ) -> RecordOutcome {
        let from_folder = job.source == DropJobSource::ImportFolder;
        let root = if from_folder {
            PathBuf::from(&job.staging_dir)
        } else {
            self.root.clone()
        };
        let relative = |path: &Path| {
            path.strip_prefix(&root)
                .ok()
                .map(|rel| rel.to_string_lossy().into_owned())
        };
        // A file left in the import folder is listed as it is now, so one
        // that changes later is never acted on as this file. Open through the
        // root without following symlinks so intermediate or leaf links never
        // yield metadata.
        let listed: std::collections::HashMap<PathBuf, (i64, i64)> =
            if from_folder && entry.is_none() {
                let scan_root = root.clone();
                let paths: Vec<PathBuf> = fates
                    .iter()
                    .filter(|fate| matches!(fate.outcome, FileFate::Held(..)))
                    .map(|fate| fate.path.clone())
                    .collect();
                tokio::task::spawn_blocking(move || {
                    paths
                        .into_iter()
                        .filter_map(|path| {
                            let opened = match droppedneedle_kernel::beneath::open_file_beneath(
                                &scan_root,
                                &path,
                                droppedneedle_kernel::beneath::RootLinks::Follow,
                            ) {
                                Ok(file) => file,
                                Err(error) => {
                                    if droppedneedle_kernel::beneath::met_a_link(&error) {
                                        tracing::warn!(
                                            path = %path.display(),
                                            %error,
                                            "import folder file skipped on link"
                                        );
                                    }
                                    return None;
                                }
                            };
                            let meta = opened.metadata().ok()?;
                            if !meta.is_file() {
                                return None;
                            }
                            Some((path, crate::held::listed_identity(&meta)))
                        })
                        .collect()
                })
                .await
                .unwrap_or_default()
            } else {
                std::collections::HashMap::new()
            };
        struct DecidedFile {
            rel: String,
            outcome: FileFate,
            pairing: Option<HeldPairing>,
            evidence: Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
            held_evidence: (Option<String>, Option<String>, Option<f64>),
        }
        let mut waiting: Vec<NewFile> = Vec::new();
        let mut decided: Vec<DecidedFile> = Vec::new();
        for fate in fates {
            let Some(rel) = relative(&fate.path) else {
                tracing::warn!(path = %fate.path.display(), "drop file outside the staging folder left out of the held list");
                continue;
            };
            let FileFate::Held(reason, detail) = &fate.outcome else {
                if entry.is_some() {
                    decided.push(DecidedFile {
                        rel,
                        outcome: fate.outcome.clone(),
                        pairing: fate.pairing.clone(),
                        evidence: None,
                        held_evidence: (None, None, None),
                    });
                }
                continue;
            };
            let held_evidence = crate::landing::held_evidence(
                *reason,
                fate.evidence.as_ref(),
                fate.audio.title.as_deref(),
                fate.audio.artist.as_deref(),
            );
            if entry.is_none() {
                let file = if from_folder {
                    NewFile::import_folder(&rel, *reason)
                } else {
                    NewFile::upload(&rel, *reason)
                };
                let identity = listed.get(&fate.path);
                waiting.push(NewFile {
                    pairing: fate.pairing.clone().unwrap_or_default(),
                    file_format: fate.audio.file_format.clone().or(file.file_format),
                    duration_seconds: fate.audio.duration_seconds,
                    sample_rate: fate.audio.sample_rate,
                    bit_depth: fate.audio.bit_depth,
                    bit_rate: fate.audio.bit_rate,
                    evidence_title: held_evidence.0,
                    evidence_artist: held_evidence.1,
                    evidence_score: held_evidence.2,
                    reason_detail: Some(detail.clone()).filter(|detail| !detail.is_empty()),
                    file_size: identity.map(|identity| identity.0),
                    file_modified_at: identity.map(|identity| identity.1),
                    ..file
                });
            } else {
                decided.push(DecidedFile {
                    rel,
                    outcome: fate.outcome.clone(),
                    pairing: fate.pairing.clone(),
                    evidence: fate.evidence.clone(),
                    held_evidence,
                });
            }
        }
        let key = group_key.unwrap_or(GroupKey::Upload(item.id));
        // Loose held buckets group unrelated songs from one folder; keep their
        // entry identity empty so one proven release from the same chunk never
        // names the loose bucket or blocks `open_albums()`.
        let is_loose_bucket = matches!(key, GroupKey::ImportLoose { .. });
        let new_entry = NewEntry {
            user_id: job.user_id.clone(),
            origin: if from_folder {
                EntryOrigin::ImportFolder
            } else {
                EntryOrigin::Upload
            },
            key,
            release_group_mbid: (!is_loose_bucket)
                .then(|| item.release_group_mbid.clone())
                .flatten(),
            recording_mbid: None,
            drop_item_id: Some(item.id),
            artist_name: (!is_loose_bucket)
                .then(|| item.artist_name.clone())
                .flatten(),
            album_title: (!is_loose_bucket)
                .then(|| item.album_title.clone())
                .flatten(),
        };
        let claimed = entry.map(|entry| {
            (
                entry.id,
                entry
                    .files
                    .iter()
                    .map(|file| (file.path.clone(), file.id))
                    .collect::<std::collections::HashMap<_, _>>(),
            )
        });
        let item_id = item.id;
        let settled_folder = item.folder_name.clone();
        let mut item = item.clone();
        let clock = self.store.db().clock().clone();
        let notifications = self.store.db().notifications().clone();
        let written = self
            .store
            .db()
            .write_background("drop_import.record", move |tx| {
                use rusqlite::OptionalExtension as _;
                let at = crate::db::unix_secs_f64(clock.as_ref());
                let now = clock.now_ms();
                let rows = HeldRows::new(tx);
                if let Some((entry_id, by_path)) = claimed {
                    // Verify the item is still `processing` before touching any row,
                    // and read its existing `staging_paths` so prior pending removals
                    // are merged rather than overwritten.
                    let existing: Option<(DropItemStatus, String)> = tx
                        .query_row(
                            sql::ITEM_STATUS_AND_PATHS.text(),
                            rusqlite::params![item.id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    let Some((DropItemStatus::Processing, raw_paths)) = existing else {
                        return Ok(None);
                    };
                    if from_folder {
                        let mut merged: Vec<String> =
                            serde_json::from_str(&raw_paths).unwrap_or_default();
                        for path in &item.staging_paths {
                            if !merged.contains(path) {
                                merged.push(path.clone());
                            }
                        }
                        item.staging_paths = merged;
                    }
                    for DecidedFile {
                        rel,
                        outcome,
                        pairing,
                        evidence,
                        held_evidence,
                    } in &decided
                    {
                        let Some(id) = by_path.get(rel) else {
                            continue;
                        };
                        match outcome {
                            FileFate::Imported => {
                                rows.resolve_claimed(*id, FileState::Imported, now)?;
                            }
                            FileFate::Owned => {
                                rows.resolve_claimed(*id, FileState::AlreadyOwned, now)?;
                            }
                            FileFate::Held(reason, detail) => {
                                rows.rehold_with_evidence(
                                    *id,
                                    *reason,
                                    Some(detail),
                                    evidence.as_ref(),
                                    None,
                                )?;
                                if !matches!(
                                    reason,
                                    Reason::FingerprintMismatch | Reason::FingerprintUnconfirmed
                                ) {
                                    let (title, artist, score) = held_evidence;
                                    rows.set_evidence(
                                        *id,
                                        title.as_deref(),
                                        artist.as_deref(),
                                        *score,
                                    )?;
                                }
                                // A file the Match left unpaired loses the
                                // pairing it had, so nothing retried later
                                // places it on the album this Match replaced.
                                rows.pair(*id, &pairing.clone().unwrap_or_default())?;
                            }
                        }
                    }
                    let entry_resolved = match rows.first_held_reason(entry_id)? {
                        Some(remaining_reason) => {
                            if update_entry_identity {
                                rows.update_entry_identity(
                                    entry_id,
                                    item.release_group_mbid.as_deref(),
                                    item.artist_name.as_deref(),
                                    item.album_title.as_deref(),
                                )?;
                            }
                            item.status = DropItemStatus::NeedsReview;
                            item.reason_code = item.reason_code.or(Some(remaining_reason));
                            false
                        }
                        None => true,
                    };
                    if !store::write_item(tx, &item, DropItemStatus::Processing, at)? {
                        return Ok(None);
                    }
                    rows.release(entry_id, now)?;
                    return Ok(Some((item.status, item.reason_code, entry_resolved)));
                }
                let entry_resolved = waiting.is_empty();
                if !waiting.is_empty() {
                    let current_status: Option<DropItemStatus> = tx
                        .query_row(
                            sql::ITEM_STATUS_AND_PATHS.text(),
                            rusqlite::params![item.id],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if current_status != Some(DropItemStatus::Processing) {
                        return Ok(None);
                    }
                    let hold = rows.hold_detailed(&new_entry, &waiting, now)?;
                    crate::held::store::record_import_held(
                        tx,
                        notifications.as_ref(),
                        hold.entry_id,
                        &new_entry,
                        &waiting,
                        &hold.recorded,
                    )?;
                    if hold.joined_other_owner && item.status == DropItemStatus::NeedsReview {
                        item.status = if item.files_imported > 0 {
                            DropItemStatus::Imported
                        } else {
                            DropItemStatus::Skipped
                        };
                        item.reason_code = None;
                    }
                }
                if !store::write_item(tx, &item, DropItemStatus::Processing, at)? {
                    return Ok(None);
                }
                Ok(Some((item.status, item.reason_code, entry_resolved)))
            })
            .await;
        match written {
            Ok(Some((settled_status, settled_reason, entry_resolved))) => {
                if from_folder {
                    tracing::info!(
                        item_id,
                        folder = %settled_folder,
                        status = settled_status.as_str(),
                        reason = settled_reason.map(Reason::code),
                        "import folder: album settled"
                    );
                }
                RecordOutcome {
                    written: true,
                    entry_resolved,
                }
            }
            Ok(None) => {
                tracing::warn!(item_id, "drop item changed under the import");
                RecordOutcome::default()
            }
            Err(error) => {
                tracing::warn!(%error, "drop item and its held files not saved");
                RecordOutcome::default()
            }
        }
    }

    /// After files reached the library: tell plugins, and when the album
    /// is now complete, resolve its request and wanted watch and tell
    /// everyone else who asked for it.
    pub(super) async fn after_import(
        &self,
        job: &JobRecord,
        release: &droppedneedle_library::matching::Release,
        imported: usize,
        fulfills: bool,
    ) {
        let group = release.release_group_id.clone();
        self.ticks.announce(FlowEvent::ImportFinished {
            release_group_mbid: group.clone(),
            track_count: i64::try_from(imported).unwrap_or(i64::MAX),
            source: plugin_source(job.source).to_owned(),
        });
        // A partial import keeps the request and watch open for the normal
        // recovery paths.
        if !fulfills {
            return;
        }
        let at = self.store.db().now_epoch();
        let record = match self.ledger.get(RequestKind::Album, &group).await {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(%group, ?error, "drop import could not read the request");
                None
            }
        };
        match self
            .ledger
            .settle_in_library(&group, crate::requests::ledger::WatchOutcome::Imported, at)
            .await
        {
            Ok(fulfilled) => {
                // A request with no owner left is credited to the uploader.
                let fulfilled = fulfilled
                    .into_iter()
                    .map(|mut row| {
                        if row.user_id.is_none() {
                            row.user_id.clone_from(&job.user_id);
                        }
                        row
                    })
                    .collect();
                announce_fulfilled(self.ticks.as_ref(), fulfilled, crate::db::to_i64(at));
            }
            Err(error) => {
                tracing::warn!(%group, ?error, "drop import could not settle the request");
            }
        }
        let Some(record) = record else {
            return;
        };
        let mut askers: Vec<&str> = record
            .requesters
            .iter()
            .map(|requester| requester.user_id.as_str())
            .chain(record.user_id.as_deref())
            .filter(|user_id| !user_id.is_empty() && Some(*user_id) != job.user_id.as_deref())
            .collect();
        askers.sort_unstable();
        askers.dedup();
        for user_id in askers {
            self.ticks.announce(FlowEvent::Notify {
                user_id: user_id.to_owned(),
                notice: UserNotice::RequestImported(RequestImported {
                    event_id: new_event_id(),
                    release_group_mbid: group.clone(),
                    artist_name: release.artist_text(),
                    album_title: release.title.clone(),
                }),
            });
        }
    }

    /// Read the files off the async workers, never entering the library;
    /// with `beneath`, each beneath that real folder path.
    pub(super) async fn probe(
        &self,
        library: &dyn LandingLibrary,
        paths: Vec<PathBuf>,
        beneath: Option<&Path>,
    ) -> Landing {
        let library_dirs = library.library_dirs();
        let beneath = beneath.map(Path::to_path_buf);
        match tokio::task::spawn_blocking(move || {
            let libraries = canonical_dirs(&library_dirs);
            probe_beneath(&paths, &libraries, beneath.as_deref())
        })
        .await
        {
            Ok(landing) => landing,
            Err(error) => {
                tracing::error!(%error, "drop import probe did not run");
                Landing::default()
            }
        }
    }

    /// Settle an item that is processing; a lost race is logged.
    pub(super) async fn save(&self, item: &ItemRecord) {
        match self.store.save_item(item, DropItemStatus::Processing).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!(item_id = item.id, "drop item changed under the import"),
            Err(error) => tracing::warn!(item_id = item.id, %error, "drop item not saved"),
        }
    }

    /// Remove empty folders left in an upload's staging folder while work or
    /// open held entries remain; once the job is fully closed, remove the
    /// confined staging directory whole (including any skipped split-folder
    /// sidecars). The import folder's files are its own pass's to remove.
    pub(super) async fn tidy(&self, job: &JobRecord) {
        let _ = self.tidy_job(job, false).await;
    }

    /// Tidy an upload job's staging directory. When `closing` is true (called
    /// as `process_job` finishes its item loop), ignores `j.status = 'processing'`
    /// so finished staging can be removed before `Completed` is written.
    /// Returns `true` when the job had no remaining work or open holds.
    pub(super) async fn tidy_job(&self, job: &JobRecord, closing: bool) -> bool {
        if job.source != DropJobSource::Upload {
            return true;
        }
        let Some(dir) = crate::held::below(&self.root, &job.id) else {
            tracing::warn!(job_id = %job.id, "drop staging folder path refused for tidying");
            return true;
        };
        if !closing && job.status == DropJobStatus::Processing {
            if let Err(error) = tokio::task::spawn_blocking(move || remove_empty_dirs(&dir)).await {
                tracing::warn!(%error, "drop staging tidy did not run");
            }
            return false;
        }
        let still_open = match self.store.job_still_open(&job.id, closing).await {
            Ok(open) => open,
            Err(error) => {
                tracing::warn!(job_id = %job.id, %error, "drop job state unreadable for tidying");
                true
            }
        };
        if !still_open {
            if let Err(error) = tokio::task::spawn_blocking(move || {
                match std::fs::symlink_metadata(&dir) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        tracing::warn!(dir = %dir.display(), "drop staging symlink left alone");
                    }
                    Ok(meta) if meta.is_dir() => {
                        if let Err(error) = std::fs::remove_dir_all(&dir) {
                            tracing::warn!(dir = %dir.display(), %error, "drop staging folder not removed");
                        }
                    }
                    Ok(_) => {
                        tracing::warn!(dir = %dir.display(), "drop staging path is not a directory");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::warn!(dir = %dir.display(), %error, "drop staging folder unreadable");
                    }
                }
            })
            .await
            {
                tracing::warn!(%error, "drop staging removal did not run");
            }
            return true;
        }
        if let Err(error) = tokio::task::spawn_blocking(move || remove_empty_dirs(&dir)).await {
            tracing::warn!(%error, "drop staging tidy did not run");
        }
        false
    }

    /// Tell the job's owner's open tabs. A job of no user has none to tell:
    /// the held list's triggers move the download revision instead.
    pub(super) fn publish(&self, user_id: Option<&str>, job_id: &str) {
        let Some(user_id) = user_id else {
            return;
        };
        self.events.notify(
            user_id,
            UserNotice::DropImportUpdated(DropImportUpdated {
                event_id: new_event_id(),
                job_id: job_id.to_owned(),
            }),
        );
    }
}
