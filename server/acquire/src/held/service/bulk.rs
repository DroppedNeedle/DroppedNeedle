//! Bulk held-list actions, discard, audio preview path lookup, and on-disk file operations.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_library::identify::sources::HeardAudio;
use droppedneedle_providers::RequestPriority;

use super::tend::{
    Asker, Checked, imports_in_bulk, probe_held, rechecks, settles_as_automatic, staging_name,
    touches,
};
use super::{
    Acted, BULK_ACTION_LIMIT, BULK_RECHECK_LIMIT, BulkAction, GONE, HeldError, HeldService,
    Rechecked,
};
use crate::downloads::queue_rows::Viewer;
use crate::held::bulk_job::{
    BULK_FAILED_MESSAGE, BulkJobState, BulkJobStatus, HELD_BULK_KIND, HeldBulkJobPayload,
    StoredBulkAction,
};
use crate::held::store::{Entry, FileState, HeldFile, HeldRoot};
use crate::import_folder::site::Unusable;
use crate::landing::{confine, specs};
use crate::reason::Reason;

/// An import-folder entry whose folder is not the import folder any more.
const NO_LONGER_SET: &str = "These files are in an import folder that is no longer set.";

/// An import-folder file that is not the one listed any more.
const CHANGED: &str = "That file in the import folder changed since it was listed. DroppedNeedle looks at it again by itself.";

/// What deleting one held file did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    /// It is gone (or was already).
    Gone,
    /// Its folder is no longer the import folder: only its row goes.
    OffList,
    /// It is not the file that was listed: it stays.
    Changed,
    /// It could not be removed now: it stays, listed.
    Kept,
}

/// Validate and deduplicate bulk entry IDs preserving caller order.
pub(crate) fn validate_bulk_ids(entry_ids: Vec<i64>) -> Result<Vec<i64>, HeldError> {
    if entry_ids.is_empty() || entry_ids.len() > BULK_ACTION_LIMIT {
        return Err(HeldError::Invalid(format!(
            "Pick between 1 and {BULK_ACTION_LIMIT} entries."
        )));
    }
    let mut seen = HashSet::new();
    Ok(entry_ids
        .into_iter()
        .filter(|id| seen.insert(*id))
        .collect())
}

impl HeldService {
    /// Re-check the viewer's AcoustID holds in one go: the entries listed,
    /// in order, or every entry newest first. At most
    /// [`BULK_RECHECK_LIMIT`] checks run; one file's failure never stops
    /// the rest. Entries the viewer may not act on are left out.
    pub async fn recheck_bulk(
        &self,
        viewer: &Viewer,
        entry_ids: Option<Vec<i64>>,
        actor: &str,
    ) -> Result<Vec<Rechecked>, HeldError> {
        let mut entries = self.list(viewer, None, None, true).await?;
        if let Some(ids) = entry_ids {
            let mut seen = HashSet::new();
            entries = ids
                .into_iter()
                .filter(|id| seen.insert(*id))
                .filter_map(|id| entries.iter().find(|entry| entry.id == id).cloned())
                .collect();
        }
        let mut results = Vec::new();
        let mut checks = 0;
        for entry in entries {
            let files: Vec<HeldFile> = entry
                .files
                .iter()
                .filter(|f| rechecks(f))
                .cloned()
                .collect();
            if files.is_empty() {
                continue;
            }
            if checks >= BULK_RECHECK_LIMIT {
                break;
            }
            let files: Vec<HeldFile> = files
                .into_iter()
                .take(BULK_RECHECK_LIMIT - checks)
                .collect();
            checks += files.len();
            let ids: Vec<i64> = files.iter().map(|file| file.id).collect();
            let outcome = match self.claim(viewer, entry.id).await {
                Ok(claimed) => {
                    let mine: Vec<HeldFile> = claimed
                        .files
                        .into_iter()
                        .filter(|file| ids.contains(&file.id))
                        .collect();
                    let done = self.recheck_each(&entry, mine).await;
                    let done = self
                        .import_confirmed(&entry, done, Some(actor), viewer.admin)
                        .await;
                    self.release(entry.id).await;
                    done
                }
                Err(error) => {
                    let message = error.public_message(
                        entry.id,
                        "held bulk re-check claim failed",
                        "The re-check failed.",
                    );
                    ids.iter().map(|id| (*id, Err(message.clone()))).collect()
                }
            };
            results.extend(outcome.into_iter().map(|(file_id, outcome)| Rechecked {
                entry_id: entry.id,
                file_id,
                outcome: outcome.map(|held| held.is_none()),
            }));
        }
        Ok(results)
    }

    /// Import or discard entries, in the order named; one entry's failure
    /// never stops the rest. Import takes only the files
    /// [`imports_in_bulk`] allows and leaves an entry with none of them as
    /// it is; Discard deletes every held file. The answer holds what each
    /// did, or why it did nothing.
    pub async fn bulk(
        &self,
        viewer: &Viewer,
        entry_ids: Vec<i64>,
        action: BulkAction,
        actor: &str,
    ) -> Result<Vec<(i64, Result<Acted, String>)>, HeldError> {
        let deduped = validate_bulk_ids(entry_ids)?;
        let mut results = Vec::with_capacity(deduped.len());
        for entry_id in deduped {
            let done = self.run_bulk_entry(viewer, entry_id, action, actor).await;
            results.push((entry_id, done));
        }
        Ok(results)
    }

    /// Run one entry of a bulk import or discard, scrubbing any failure into a
    /// safe user-facing sentence. Shared by sync `bulk()` and async `HeldBulkJobs`.
    pub(crate) async fn run_bulk_entry(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        action: BulkAction,
        actor: &str,
    ) -> Result<Acted, String> {
        let done = match action {
            BulkAction::Import => self.import_in_bulk(viewer, entry_id, actor).await,
            BulkAction::Discard => self.discard(viewer, entry_id, None).await,
        };
        done.map_err(|error| {
            error.public_message(
                entry_id,
                "held bulk action failed",
                "This entry could not be handled.",
            )
        })
    }

    /// Validate ownership and enqueue a background bulk job onto `JobQueue`.
    /// Refuses with `NotFound` when none of the requested entries is open and
    /// visible to `viewer`, preventing foreign users from queueing jobs over
    /// another user's entry IDs.
    pub async fn enqueue_bulk(
        &self,
        viewer: &Viewer,
        entry_ids: Vec<i64>,
        action: BulkAction,
    ) -> Result<(i64, usize), HeldError> {
        let deduped = validate_bulk_ids(entry_ids)?;
        let viewer_check = viewer.clone();
        let ids_check = deduped.clone();
        let any_visible = self
            .read("held.bulk_visible", move |rows| {
                for entry_id in &ids_check {
                    if let Some(entry) = rows.entry(*entry_id)?
                        && entry.state.is_open()
                        && touches(&viewer_check, entry.user_id.as_deref())
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await?;
        if !any_visible {
            return Err(HeldError::NotFound(GONE));
        }
        let queued_count = deduped.len();
        let payload = HeldBulkJobPayload {
            owner_user_id: viewer.user_id.clone(),
            owner_is_admin: viewer.admin,
            action: StoredBulkAction::from(action),
            entry_ids: deduped,
        };
        let key = format!(
            "held_bulk:{}:{}",
            viewer.user_id,
            uuid::Uuid::new_v4().simple()
        );
        let queue = self.queue.clone();
        let job_id = self
            .db
            .db()
            .write(Lane::Foreground, "held.bulk_enqueue", move |tx| {
                let enqueued = queue.enqueue(tx, HELD_BULK_KIND, &key, &payload).map_err(
                    |error| match error {
                        JobError::Db(db_err) => HeldError::from(db_err),
                        other => HeldError::Unavailable(other.to_string()),
                    },
                )?;
                Ok::<_, HeldError>(enqueued.id)
            })
            .await?;
        self.bulk_tracker
            .seed(job_id, viewer.user_id.clone(), queued_count);
        self.queue.wake();
        Ok((job_id, queued_count))
    }

    /// Read durable status + live progress for one `held.bulk` job.
    /// Enforces `kind == HELD_BULK_KIND` and `admin || owner_user_id == viewer.user_id`,
    /// returning `NotFound` on any mismatch to avoid leaking existence.
    pub async fn bulk_job_status(
        &self,
        viewer: &Viewer,
        job_id: i64,
    ) -> Result<BulkJobStatus, HeldError> {
        let Some((status, payload_json)) = self.queue.get_of_kind(HELD_BULK_KIND, job_id).await?
        else {
            return Err(HeldError::NotFound(GONE));
        };
        let payload: HeldBulkJobPayload = serde_json::from_str(&payload_json).map_err(|error| {
            tracing::warn!(job_id, %error, "held bulk job payload unreadable");
            HeldError::NotFound(GONE)
        })?;
        if !viewer.admin && payload.owner_user_id != viewer.user_id {
            return Err(HeldError::NotFound(GONE));
        }
        let state = BulkJobState::from(status.state);
        let (total, processed, results) = match self.bulk_tracker.get(job_id) {
            Some(snapshot) => {
                let processed = if state == BulkJobState::Done {
                    snapshot.total
                } else {
                    snapshot.processed
                };
                (snapshot.total, processed, snapshot.results)
            }
            None => {
                let total = payload.entry_ids.len();
                let processed = if state == BulkJobState::Done {
                    total
                } else {
                    0
                };
                (total, processed, Vec::new())
            }
        };
        let message = (state == BulkJobState::Failed).then(|| BULK_FAILED_MESSAGE.to_owned());
        Ok(BulkJobStatus {
            job_id,
            action: payload.action.into(),
            state,
            processed,
            total,
            results,
            message,
        })
    }

    /// One entry of a bulk import: the files [`imports_in_bulk`] allows.
    async fn import_in_bulk(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        actor: &str,
    ) -> Result<Acted, HeldError> {
        let entry = self.get(viewer, entry_id).await?;
        let ids: Vec<i64> = entry
            .files
            .iter()
            .filter(|file| imports_in_bulk(&entry, file))
            .map(|file| file.id)
            .collect();
        if ids.is_empty() {
            return Err(HeldError::Refused(
                "Nothing here can be imported in bulk. Use the entry's own buttons.".to_owned(),
            ));
        }
        let asker = Asker::Person {
            admin: viewer.admin,
            overrules: false,
        };
        self.import_for(viewer, entry_id, Some(ids), Some(actor), asker)
            .await
    }

    pub(super) async fn recheck_files(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
        actor: Option<&str>,
        admin: bool,
    ) -> Result<Acted, HeldError> {
        let checked = self.recheck_each(entry, files).await;
        let results = self.import_confirmed(entry, checked, actor, admin).await;
        let mut acted = Acted::default();
        for (_, outcome) in results {
            match outcome {
                Ok(None) => acted.imported += 1,
                Ok(Some(reason)) => acted.held.push(reason),
                Err(message) => return Err(HeldError::Refused(message)),
            }
        }
        Ok(acted)
    }

    /// Each file's AcoustID answer: confirmed (with the file) or not.
    async fn recheck_each(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
    ) -> Vec<(HeldFile, Result<Checked, String>)> {
        let library = self.library();
        let mut out = Vec::with_capacity(files.len());
        for file in files {
            if settles_as_automatic(&file) {
                out.push((file, Ok(Checked::AsAutomatic)));
                continue;
            }
            let path = match self.on_disk(entry, &file).await {
                Ok(Some(path)) => path,
                Ok(None) => {
                    out.push((file, Err("The held file is no longer on disk.".to_owned())));
                    continue;
                }
                Err(error) => {
                    let message = error.public_message(
                        entry.id,
                        "held re-check file check failed",
                        "The re-check failed.",
                    );
                    out.push((file, Err(message)));
                    continue;
                }
            };
            // Only a length read from the file's frame count may outrank
            // its fingerprint; an MP3 with none has only an estimate.
            let measured = probe_held(&path).await.and_then(|read| {
                read.header
                    .duration_seconds
                    .filter(|_| read.header.duration_measured)
            });
            let heard = library
                .fingerprints_detailed(vec![(String::new(), path)], RequestPriority::UserInitiated)
                .await;
            // An outage says nothing about the file: it stays held as it is.
            let heard = match heard {
                Ok(heard) => heard,
                Err(unavailable) => {
                    out.push((file, Err(format!("{unavailable}."))));
                    continue;
                }
            };
            let audio = heard.get("");
            let recordings = audio.map_or(&[][..], |heard| heard.recording_ids.as_slice());
            // No AcoustID answer is no confirmation: the file stays held.
            let confirmed = !recordings.is_empty()
                && !specs::fingerprint_disagrees(
                    recordings,
                    file.pairing.recording_mbid.as_deref().unwrap_or(""),
                    measured,
                    file.pairing.expected_duration_seconds,
                );
            if !confirmed && let Some(evidence) = audio.and_then(|heard| heard.top_evidence.clone())
            {
                let file_id = file.id;
                if let Err(error) = self
                    .write("held.recheck_evidence", move |rows, _| {
                        rows.set_evidence(
                            file_id,
                            evidence.title.as_deref(),
                            evidence.artist.as_deref(),
                            Some(evidence.score),
                        )?;
                        Ok(())
                    })
                    .await
                {
                    tracing::warn!(file_id, %error, "re-check AcoustID evidence not updated");
                }
            }
            out.push((
                file,
                Ok(if confirmed {
                    Checked::Confirmed(audio.cloned().unwrap_or_default())
                } else {
                    Checked::NotConfirmed
                }),
            ));
        }
        out
    }

    /// Import the files AcoustID confirmed; answers each file's outcome.
    async fn import_confirmed(
        &self,
        entry: &Entry,
        checked: Vec<(HeldFile, Result<Checked, String>)>,
        actor: Option<&str>,
        admin: bool,
    ) -> Vec<(i64, Result<Option<Reason>, String>)> {
        let mut confirmed = Vec::new();
        let mut preheard = HashMap::new();
        let mut automatic = Vec::new();
        let mut results = Vec::new();
        for (file, outcome) in checked {
            match outcome {
                Ok(Checked::Confirmed(audio)) => {
                    preheard.insert(file.id, audio);
                    confirmed.push(file);
                }
                Ok(Checked::AsAutomatic) => automatic.push(file),
                Ok(Checked::NotConfirmed) => results.push((file.id, Ok(Some(file.reason)))),
                Err(message) => results.push((file.id, Err(message))),
            }
        }
        let person = Asker::Person {
            admin,
            overrules: false,
        };
        if !confirmed.is_empty() {
            results.extend(
                self.place_checked(entry, confirmed, actor, person, Some(&preheard))
                    .await,
            );
        }
        if !automatic.is_empty() {
            results.extend(
                self.place_checked(entry, automatic, actor, Asker::Loop, None)
                    .await,
            );
        }
        results
    }

    /// Place files a Re-check settled; answers each file's outcome.
    async fn place_checked(
        &self,
        entry: &Entry,
        files: Vec<HeldFile>,
        actor: Option<&str>,
        asker: Asker,
        preheard: Option<&HashMap<i64, HeardAudio>>,
    ) -> Vec<(i64, Result<Option<Reason>, String>)> {
        let mut results = Vec::new();
        let ids: Vec<i64> = files.iter().map(|file| file.id).collect();
        match self.place(entry, files, actor, asker, preheard).await {
            Ok(_) => {
                let still: HashMap<i64, Reason> = self
                    .read("held.recheck_left", {
                        let entry_id = entry.id;
                        move |rows| rows.entry(entry_id)
                    })
                    .await
                    .ok()
                    .flatten()
                    .map(|entry| {
                        entry
                            .files
                            .into_iter()
                            .map(|file| (file.id, file.reason))
                            .collect()
                    })
                    .unwrap_or_default();
                results.extend(ids.into_iter().map(|id| (id, Ok(still.get(&id).copied()))));
            }
            Err(error) => {
                let message = error.public_message(
                    entry.id,
                    "held re-check import failed",
                    "The re-check failed.",
                );
                results.extend(ids.into_iter().map(|id| (id, Err(message.clone()))));
            }
        }
        results
    }

    /// Delete held files. For a download, a task none of whose files is
    /// held any more loses its wrong-product verdict, and the album's
    /// automatic retry wakes.
    pub async fn discard(
        &self,
        viewer: &Viewer,
        entry_id: i64,
        file_ids: Option<Vec<i64>>,
    ) -> Result<Acted, HeldError> {
        let entry = self.claim(viewer, entry_id).await?;
        let files = match Self::chosen(&entry, file_ids.as_deref()) {
            Ok(files) => files,
            Err(error) => {
                self.release(entry_id).await;
                return Err(error);
            }
        };
        // The entry is claimed, so nothing else acts on it while its copies
        // go. A copy that could not be removed keeps its row, still listed.
        let mut ids: Vec<i64> = Vec::with_capacity(files.len());
        let mut kept: Vec<Reason> = Vec::new();
        let (mut changed, mut off_list) = (false, false);
        for file in &files {
            match self.remove(&entry, file).await {
                Removal::Gone => ids.push(file.id),
                Removal::OffList => {
                    off_list = true;
                    ids.push(file.id);
                }
                Removal::Changed => {
                    changed = true;
                    kept.push(file.reason);
                }
                Removal::Kept => kept.push(file.reason),
            }
        }
        let deleted = ids.len();
        let tasks: Vec<String> = files
            .iter()
            .filter_map(|file| file.source_task_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let now = self.now();
        let discarded = self
            .write("held.discard", move |rows, store| {
                let moved = rows.resolve(entry_id, &ids, FileState::Discarded, now)?;
                for task in &tasks {
                    // The verdict is on this task's own files.
                    if !rows.holds_own_file(task)? {
                        store.clear_wrong_product_verdict(task)?;
                    }
                }
                rows.release(entry_id, now)?;
                Ok(moved)
            })
            .await;
        let discarded = match discarded {
            Ok(discarded) => discarded,
            Err(error) => {
                self.release(entry_id).await;
                return Err(error);
            }
        };
        if let Some(item) = entry.drop_item_id {
            self.drops.tidy_item(item).await;
        }
        self.worker.wake();
        if kept.is_empty() {
            return Ok(Acted {
                discarded,
                message: off_list.then(|| {
                    "Taken off the list. Their import folder is no longer set, so the files were left where they are."
                        .to_owned()
                }),
                ..Acted::default()
            });
        }
        let message = if changed {
            "A file in the import folder changed since it was listed, so it was not deleted. DroppedNeedle looks at it again by itself."
        } else if kept.len() == 1 {
            "A held file could not be deleted, so it is still listed. Check that the server can write to its folder, then try again."
        } else {
            "Some held files could not be deleted, so they are still listed. Check that the server can write to its folder, then try again."
        };
        if deleted == 0 {
            return Err(HeldError::Refused(message.to_owned()));
        }
        // Some copies went: say what was done, and why the rest stay.
        Ok(Acted {
            discarded,
            held: kept,
            message: Some(message.to_owned()),
            ..Acted::default()
        })
    }

    /// Where a held file can be read for listening: `(base_root, full_path)`
    /// verified lexically below its own folder (`held`, `drop`, or the active
    /// import folder). The caller opens once via `LocatedFile` without
    /// following links below `base_root`.
    pub async fn audio_path(
        &self,
        viewer: &Viewer,
        file_id: i64,
    ) -> Result<(PathBuf, PathBuf), HeldError> {
        let file = self
            .read("held.file", move |rows| {
                let Some(file) = rows.file(file_id)? else {
                    return Ok(None);
                };
                Ok(rows.entry(file.entry_id)?.map(|entry| (file, entry)))
            })
            .await?
            .filter(|(_, entry)| entry.state.is_open() && touches(viewer, entry.user_id.as_deref()))
            .ok_or(HeldError::NotFound("That held file was not found."))?;
        let (file, entry) = file;
        let root = match self.folders.dir(file.root) {
            Some(dir) => dir.to_path_buf(),
            None => self.import_folder_of(&entry).await?,
        };
        let path = crate::held::below(&root, &file.path)
            .ok_or(HeldError::NotFound("That held file was not found."))?;
        Ok((root, path))
    }

    /// Compute or return a cached pure-Rust on-demand spectrogram for one held
    /// file the caller may inspect, without writing anything to disk.
    pub async fn spectrogram(
        &self,
        viewer: &Viewer,
        file_id: i64,
        width: u32,
        height: u32,
    ) -> Result<droppedneedle_library::tags::forensics::spectrogram::SpectrogramView, HeldError>
    {
        use droppedneedle_library::tags::TrackFile;
        use droppedneedle_library::tags::forensics::spectrogram::{
            SPECTROGRAM_TIMEOUT, SpectrogramError, clamp_dimensions, compute_spectrogram,
        };

        let (width, height) = clamp_dimensions(width, height);
        let (file, entry) = self
            .read("held.spectrogram_file", move |rows| {
                let Some(file) = rows.file(file_id)? else {
                    return Ok(None);
                };
                Ok(rows.entry(file.entry_id)?.map(|entry| (file, entry)))
            })
            .await?
            .filter(|(_, entry)| entry.state.is_open() && touches(viewer, entry.user_id.as_deref()))
            .ok_or(HeldError::NotFound("That held file was not found."))?;
        let root = match self.folders.dir(file.root) {
            Some(dir) => dir.to_path_buf(),
            None => self.import_folder_of(&entry).await?,
        };
        let path = crate::held::below(&root, &file.path)
            .ok_or(HeldError::NotFound("That held file was not found."))?;

        fn confined_revision(
            root: &std::path::Path,
            path: &std::path::Path,
        ) -> Result<String, HeldError> {
            let opened = droppedneedle_kernel::beneath::open_file_beneath(
                root,
                path,
                droppedneedle_kernel::beneath::RootLinks::Follow,
            )
            .map_err(|error| {
                if droppedneedle_kernel::beneath::met_a_link(&error) {
                    tracing::warn!(%error, "held spectrogram read refused on link");
                }
                HeldError::NotFound("That held file was not found.")
            })?;
            let meta = opened
                .metadata()
                .map_err(|_| HeldError::NotFound("That held file was not found."))?;
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis());
            Ok(format!("{}:{mtime_ms}", meta.len()))
        }

        let cache = self.spectrogram_cache.clone();
        let cutoff_hz = file.forensics.cutoff_hz;
        let id_key = format!("held:{file_id}");
        // Confined pre-check before acquiring a bounded decode permit: refuses
        // missing or symlinked held files immediately with 404 and serves cache
        // hits without waiting on a decode permit.
        let pre_root = root.clone();
        let pre_path = path.clone();
        let pre_cache = cache.clone();
        let pre_id = id_key.clone();
        let pre_hit = tokio::task::spawn_blocking(move || {
            let revision = confined_revision(&pre_root, &pre_path)?;
            Ok::<_, HeldError>(pre_cache.get(&pre_id, &revision, width, height))
        })
        .await
        .map_err(|error| HeldError::Unavailable(format!("spectrogram probe failed: {error}")))??;
        if let Some(hit) = pre_hit {
            return Ok(hit);
        }

        let permit = cache
            .acquire_permit()
            .await
            .map_err(|_| HeldError::Busy("spectrogram worker pool is busy".to_owned()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let revision = confined_revision(&root, &path)?;
            if let Some(hit) = cache.get(&id_key, &revision, width, height) {
                return Ok(hit);
            }
            let view = compute_spectrogram(
                TrackFile::new(&root, &path),
                width,
                height,
                cutoff_hz,
                SPECTROGRAM_TIMEOUT,
            )
            .map_err(|error| match error {
                SpectrogramError::Unreadable => {
                    HeldError::NotFound("That held file was not found.")
                }
                SpectrogramError::Undecodable => HeldError::Invalid(
                    "That held file could not be decoded for a spectrogram.".to_owned(),
                ),
                SpectrogramError::OutOfTime | SpectrogramError::Busy => {
                    HeldError::Busy("spectrogram busy or timed out".to_owned())
                }
                SpectrogramError::Unavailable => {
                    HeldError::Unavailable("spectrogram unavailable".to_owned())
                }
            })?;
            cache.insert(id_key, revision, width, height, view.clone());
            Ok(view)
        })
        .await
        .map_err(|error| HeldError::Unavailable(format!("spectrogram worker failed: {error}")))?
    }

    /// The held copy of a file, when it is still there. Opened beneath its
    /// base folder without following any link below it. A copy that vanished
    /// (`NotFound`) is resolved as discarded, so it stops showing. A symlink,
    /// folder, or unreadable copy refuses the action and changes nothing.
    pub(super) async fn on_disk(
        &self,
        entry: &Entry,
        file: &HeldFile,
    ) -> Result<Option<PathBuf>, HeldError> {
        let Some((root_dir, path)) = self.located_with_root(entry, file).await? else {
            return Ok(None);
        };
        let check_path = path.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let opened = droppedneedle_kernel::beneath::open_file_beneath(
                &root_dir,
                &check_path,
                droppedneedle_kernel::beneath::RootLinks::Follow,
            )?;
            let meta = opened.metadata()?;
            Ok::<_, std::io::Error>(meta)
        })
        .await;
        match opened {
            Ok(Ok(meta)) => {
                if file.root == HeldRoot::Import && !crate::held::as_listed(file, &meta) {
                    return Err(HeldError::Refused(CHANGED.to_owned()));
                }
                return Ok(Some(path));
            }
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(Err(error))
                if droppedneedle_kernel::beneath::met_a_link(&error)
                    || error.kind() == std::io::ErrorKind::InvalidInput =>
            {
                tracing::warn!(file_id = file.id, %error, "held file refused as link or non-regular");
                let message = if file.root == HeldRoot::Import {
                    "That file in the import folder is a link or a folder now, so it is left alone."
                } else {
                    "That held file is a link or a folder now, so it is left alone."
                };
                return Err(HeldError::Refused(message.to_owned()));
            }
            Ok(Err(error)) => {
                tracing::warn!(file_id = file.id, %error, "held file could not be checked");
                return Err(HeldError::Refused(
                    "The held file could not be read. Try again in a minute.".to_owned(),
                ));
            }
            Err(error) => {
                tracing::warn!(file_id = file.id, %error, "held file check did not run");
                return Err(HeldError::Refused(
                    "The held file could not be read. Try again in a minute.".to_owned(),
                ));
            }
        }
        let (entry_id, file_id, now) = (entry.id, file.id, self.now());
        match self
            .write("held.vanished", move |rows, _| {
                Ok(rows.resolve(entry_id, &[file_id], FileState::Discarded, now)?)
            })
            .await
        {
            Ok(_) => {
                if let Some(item) = entry.drop_item_id {
                    self.drops.tidy_item(item).await;
                }
            }
            Err(error) => {
                tracing::warn!(file_id, %error, "a vanished held file stays listed");
            }
        }
        Ok(None)
    }

    /// `(base_root, full_path)` for a held file: below its own folder, or
    /// below the import folder while that is still the folder its entry's
    /// files came from. `None` for a path that cannot be ours.
    pub(super) async fn located_with_root(
        &self,
        entry: &Entry,
        file: &HeldFile,
    ) -> Result<Option<(PathBuf, PathBuf)>, HeldError> {
        let root = match self.folders.dir(file.root) {
            Some(dir) => dir.to_path_buf(),
            None => self.import_folder_of(entry).await?,
        };
        Ok(crate::held::below(&root, &file.path).map(|path| (root, path)))
    }

    /// The import folder's real path for an import-folder entry, checked
    /// now: refused while it is no longer the folder the entry's files came
    /// from, or cannot be used.
    pub(super) async fn import_folder_of(&self, entry: &Entry) -> Result<PathBuf, HeldError> {
        self.import_folder_now(entry)
            .await?
            .map_err(|unusable| match unusable {
                Unusable::Off => HeldError::Refused(NO_LONGER_SET.to_owned()),
                _ => HeldError::Refused(
                    "The import folder can't be used right now. Check its status in Settings."
                        .to_owned(),
                ),
            })
    }

    /// The import folder's real path for an import-folder entry now, or why
    /// it cannot be used (`Off` when it is no longer the folder the entry's
    /// files came from).
    pub(super) async fn import_folder_now(
        &self,
        entry: &Entry,
    ) -> Result<Result<PathBuf, Unusable>, HeldError> {
        let item = entry.drop_item_id.ok_or(HeldError::NotFound(GONE))?;
        let dir: Option<String> = self
            .db
            .db()
            .read("held.import_folder", move |conn| {
                use rusqlite::OptionalExtension as _;
                Ok::<_, HeldError>(
                    conn.query_row(
                        crate::drop_import::sql::FOLDER_OF_ITEM.text(),
                        [item],
                        |row| row.get(0),
                    )
                    .optional()?,
                )
            })
            .await?;
        let dir = dir.ok_or(HeldError::NotFound(GONE))?;
        let site = self.site.clone();
        tokio::task::spawn_blocking(move || site.folder_of(&dir))
            .await
            .map_err(|error| HeldError::Unavailable(format!("folder check did not run: {error}")))
    }

    /// Delete a held file a person discarded. An import-folder file is
    /// deleted beneath the import folder, never through a link, and only
    /// while it is the file that was listed. One in a folder that is no
    /// longer the import folder is only taken off the list; while the folder
    /// cannot be used it stays, listed.
    async fn remove(&self, entry: &Entry, file: &HeldFile) -> Removal {
        if let Some(dir) = self.folders.dir(file.root) {
            return if crate::held::remove_copy(dir, &file.path).await {
                Removal::Gone
            } else {
                Removal::Kept
            };
        }
        let folder = match self.import_folder_now(entry).await {
            Ok(Ok(folder)) => folder,
            Ok(Err(Unusable::Off)) => return Removal::OffList,
            Ok(Err(_)) => return Removal::Kept,
            Err(error) => {
                tracing::warn!(file_id = file.id, %error, "import-folder file not removed");
                return Removal::Kept;
            }
        };
        let Some(path) = crate::held::below(&folder, &file.path) else {
            tracing::warn!(file_id = file.id, "import-folder file path refused");
            return Removal::Gone;
        };
        let listed = file.clone();
        let removed = tokio::task::spawn_blocking(move || {
            let opened = match droppedneedle_kernel::beneath::open_file_beneath(
                &folder,
                &path,
                droppedneedle_kernel::beneath::RootLinks::Refuse,
            ) {
                Ok(opened) => opened,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Removal::Gone);
                }
                Err(error)
                    if droppedneedle_kernel::beneath::met_a_link(&error)
                        || error.kind() == std::io::ErrorKind::InvalidInput =>
                {
                    return Ok(Removal::Changed);
                }
                Err(error) => return Err(error),
            };
            let meta = opened.metadata()?;
            if !meta.is_file() || !crate::held::as_listed(&listed, &meta) {
                return Ok(Removal::Changed);
            }
            let identity = confine::Identity::of(&meta);
            drop(opened);
            let folders = vec![folder.clone()];
            match confine::remove_beneath_if_unchanged(&folders, &path, &identity) {
                Ok(true) => {
                    crate::import_folder::remove_empty_folders(&folder, &path);
                    Ok(Removal::Gone)
                }
                Ok(false) => match confine::exists_beneath(&folders, &path) {
                    Ok(false) => {
                        crate::import_folder::remove_empty_folders(&folder, &path);
                        Ok(Removal::Gone)
                    }
                    _ => Ok(Removal::Changed),
                },
                Err(error) => Err(error),
            }
        })
        .await;
        match removed {
            Ok(Ok(removal)) => removal,
            Ok(Err(error)) => {
                tracing::warn!(file_id = file.id, %error, "import-folder file not removed");
                Removal::Kept
            }
            Err(error) => {
                tracing::warn!(file_id = file.id, %error, "import-folder file removal did not run");
                Removal::Kept
            }
        }
    }

    /// Remove the files that went into the library from where they were
    /// held. An import-folder file goes only while it has the exact bytes
    /// the library took for this entry and is unchanged up to the unlink;
    /// confirmed removals are pruned surgically from `staging_paths`.
    pub(super) async fn consume(&self, entry: &Entry, files: &[HeldFile], sidecar_rels: &[String]) {
        let (own, import): (Vec<&HeldFile>, Vec<&HeldFile>) =
            files.iter().partition(|file| file.root != HeldRoot::Import);
        for file in own {
            self.remove(entry, file).await;
        }
        if import.is_empty() {
            return;
        }
        let folder = match self.import_folder_of(entry).await {
            Ok(folder) => folder,
            Err(error) => {
                tracing::warn!(entry_id = entry.id, %error, "imported files stay in the import folder");
                return;
            }
        };
        let placed = match self.library().placed_sources(&staging_name(entry)).await {
            Ok(Some(placed)) => placed,
            Ok(None) => {
                tracing::info!(
                    entry_id = entry.id,
                    "imported files stay in the import folder until their publish is recovered"
                );
                return;
            }
            Err(error) => {
                tracing::warn!(entry_id = entry.id, %error, "imported files stay in the import folder");
                return;
            }
        };
        let mut rels: Vec<String> = import.iter().map(|file| file.path.clone()).collect();
        for rel in sidecar_rels {
            if !rels.contains(rel) {
                rels.push(rel.clone());
            }
        }
        let confirmed = match tokio::task::spawn_blocking(move || {
            crate::import_folder::remove_imported_files(&folder, &rels, &placed)
        })
        .await
        {
            Ok(confirmed) => confirmed,
            Err(error) => {
                tracing::warn!(entry_id = entry.id, %error, "import-folder removal did not run");
                return;
            }
        };
        if !confirmed.is_empty()
            && let Some(item_id) = entry.drop_item_id
            && let Err(error) = self.drops.store().prune_removals(item_id, &confirmed).await
        {
            tracing::warn!(entry_id = entry.id, item_id, %error, "import-folder removals not pruned");
        }
    }
}
