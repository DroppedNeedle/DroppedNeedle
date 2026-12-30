//! Bundle execution orchestration, audio staging, before-state capture, and parent pruning.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use droppedneedle_kernel::db::Lane;
use rusqlite::{Connection, OptionalExtension};

use crate::publish::PublishError;
use crate::publish::journal::{
    FileJournal, JournalKind, JournalReplacement, JournalState, JournalWriter, MgmtState,
};
use crate::publish::paths::{self, Sandbox};
use crate::publish::planner::{PlanBundle, SealRecheck, SealedPreview, SpaceProbe};
use crate::publish::snapshots::{BlobOwner, SnapshotStore};
use crate::publish::step::{AdoptionFrom, Advanced, Hooks, Run};
use crate::publish::tags_seam::TagDocument;

use super::commit::StagedTrackMeta;
use super::{
    CrashPoint, NO_SAFE_METHOD_ORIGINAL_ASIDE, OnRecord, PublishOutcome, PublishRun, Publisher,
    durable, locate, long_read,
};

/// Verify the opened source descriptor still matches the planned bytes and,
/// when this item's scanned stat matched at publish start, the pinned stat.
fn verify_staged_source(
    item: &crate::publish::planner::PlanItem,
    read: &paths::Hashed,
) -> Result<(), PublishError> {
    if read.size != item.fingerprint.size || read.sha256 != item.fingerprint.sha256 {
        return Err(PublishError::Validation(
            format!("source for track {} changed after planning", item.track_id).into(),
        ));
    }
    if item.source_stat_matches_scanned()
        && crate::scan::exact_stat_revision(read.stat.size, read.stat.mtime_ns)
            != item.source_stat_revision.as_deref().unwrap_or_default()
    {
        return Err(PublishError::Validation(
            format!(
                "source stat for track {} changed after planning",
                item.track_id
            )
            .into(),
        ));
    }
    Ok(())
}

/// The management state a track's before-state records: `None` when it
/// has none.
fn management_state(conn: &Connection, track_id: &str) -> Result<Option<String>, PublishError> {
    Ok(locate(conn, track_id)?.and_then(|located| located.last_outcome))
}

fn prior_management_state(
    conn: &Connection,
    track_id: &str,
) -> Result<Option<crate::publish::undo::PriorManagementState>, PublishError> {
    conn.prepare_cached(crate::publish::sql::PRIOR_MANAGEMENT_STATE.text())?
        .query_row(rusqlite::params![track_id], |row| {
            let row = crate::publish::sql::PriorManagementRow::read(row)?;
            Ok(crate::publish::undo::PriorManagementState {
                applied_profile_id: row.applied_profile_id,
                applied_profile_revision: row.applied_profile_revision,
                applied_naming_script_revision: row.applied_naming_script_revision,
                applied_override_revision: row.applied_override_revision,
                managed_root_id: row.managed_root_id,
                managed_path_revision: row.managed_path_revision,
                last_operation_job_id: row.last_operation_job_id,
                last_outcome: row.last_outcome,
                applied_album_identity_revision: row.applied_album_identity_revision,
                applied_track_identity_revision: row.applied_track_identity_revision,
                applied_release_mbid: row.applied_release_mbid,
                applied_release_track_mbid: row.applied_release_track_mbid,
            })
        })
        .optional()
        .map_err(PublishError::from)
}

impl<P: SpaceProbe> std::ops::Deref for PublishRun<'_, P> {
    type Target = Publisher<P>;

    fn deref(&self) -> &Self::Target {
        self.publisher
    }
}

impl<P: SpaceProbe> PublishRun<'_, P> {
    /// Run one publish to completion using this stack-local state.
    pub(super) fn publish_recorded(
        &mut self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        docs: &BTreeMap<String, TagDocument>,
        applied_by: Option<&str>,
        on_record: Option<OnRecord<'_>>,
    ) -> Result<PublishOutcome, PublishError> {
        let hash_hints = self.run_pregates(sealed, live)?;
        // Resolve any stat-pinned deferred source hashes and capture the
        // authoritative `source_stat_revision` for every non-adopted item
        // before recording the operation, journaling, staging, or capturing
        // before-states. Never trust caller-provided `source_stat_revision`.
        let needs_resolve = sealed.bundle.items.iter().any(|item| {
            item.adopt.is_none()
                || item.fingerprint.sha256.is_empty()
                || item.source_stat_revision.is_some()
        });
        let resolved_bundle: std::borrow::Cow<'_, PlanBundle> = if needs_resolve {
            let mut resolved = sealed.bundle.clone();
            for item in &mut resolved.items {
                if item.fingerprint.sha256.is_empty() {
                    let Some(live_fp) = live
                        .fingerprints
                        .get(&item.track_id)
                        .filter(|fp| item.fingerprint.matches_live(fp))
                    else {
                        return Err(PublishError::Validation(
                            format!("track {} changed under the preview", item.track_id).into(),
                        ));
                    };
                    item.fingerprint.sha256 = live_fp.sha256.clone();
                }
                if item.adopt.is_some() {
                    item.source_stat_revision = None;
                    continue;
                }
                let src_stat = match live.fingerprints.get(&item.track_id).and_then(|fp| fp.stat) {
                    Some(stat) => stat,
                    None => {
                        let source = self
                            .sandbox
                            .resolve_no_symlink(&item.source_root, &item.source_rel)?;
                        paths::FileStat::read(&source)?
                    }
                };
                let live_stat_rev =
                    crate::scan::exact_stat_revision(src_stat.size, src_stat.mtime_ns);
                let same_tick_external_edit = hash_hints.get(&item.track_id).is_some_and(|hint| {
                    hint.written_stat_revision.as_deref() == Some(live_stat_rev.as_str())
                        && hint
                            .applied_projection_hash
                            .as_deref()
                            .is_some_and(|hash| hash != item.fingerprint.sha256)
                });
                item.source_stat_revision = (!same_tick_external_edit).then_some(live_stat_rev);
            }
            std::borrow::Cow::Owned(resolved)
        } else {
            std::borrow::Cow::Borrowed(&sealed.bundle)
        };
        let bundle = resolved_bundle.as_ref();
        // Durable source operation for undo: recorded after the gates
        // pass, before the first byte stages. Rows for operations that
        // then fail linger harmlessly: undo of one compares the published
        // bytes, which never landed, so it stays put.
        let now = self.now_ms;
        self.db
            .write_blocking(Lane::Background, "publish.record_operation", |tx| {
                crate::publish::operations::record_operation(tx, bundle, now, applied_by)?;
                match on_record {
                    Some(on_record) => on_record(tx, &bundle.id, now),
                    None => Ok(()),
                }
            })?;
        // A file that cannot be staged unwinds the ones staged before it,
        // so no part of the bundle is held or later finished by recovery.
        if let Err(err) = self.prepare(bundle, docs) {
            if Publisher::<P>::compensatable(&err) {
                self.compensate(bundle)?;
            }
            return Err(err);
        }
        self.maybe_crash(CrashPoint::AfterStage)?;
        // From here on a publish runs the steps recovery runs, from
        // `Staged`, with the plan it holds.
        let advanced = self.run().advance(&bundle.id, Some(bundle));
        let (err, backup_kept) = match advanced {
            Ok(Advanced::Committed { pending: false, .. }) => return Ok(PublishOutcome::Committed),
            Ok(Advanced::Committed { pending: true, .. }) => {
                return Ok(PublishOutcome::CleanupPending);
            }
            Ok(Advanced::Unwound { refused, kept }) => (
                // A file of the bundle changed under it before anything
                // committed, and the bundle was put back as it was.
                refused.map_or_else(
                    || {
                        PublishError::Validation(
                            format!(
                                "bundle {} changed while it was being written and was put back",
                                bundle.id
                            )
                            .into(),
                        )
                    },
                    |refused| refused.error,
                ),
                kept.is_some(),
            ),
            Ok(Advanced::CommitRefused(err)) => (err, false),
            Ok(Advanced::Attention(reason)) => return Err(PublishError::Journal(reason.into())),
            Ok(Advanced::Waiting(_)) => return Err(PublishError::FolderMissing),
            Ok(
                Advanced::Noop
                | Advanced::FoldersWait
                | Advanced::CleanupFinished { .. }
                | Advanced::CleanupPending,
            ) => {
                return Err(PublishError::Journal(
                    format!("bundle {} was not published", bundle.id).into(),
                ));
            }
            Err(err) => {
                if !Publisher::<P>::compensatable(&err) {
                    return Err(err);
                }
                let backup_kept = self.compensate(bundle)?;
                (err, backup_kept)
            }
        };
        // Only the unwind knows whether a set-aside original made it home,
        // so the sentence is chosen after it.
        if backup_kept && matches!(err, PublishError::NoSafePlacement(_)) {
            return Err(PublishError::NoSafePlacement(
                NO_SAFE_METHOD_ORIGINAL_ASIDE.to_owned().into(),
            ));
        }
        Err(err)
    }

    /// The shared steps, with this publish's own state and hooks.
    pub(super) fn run(&self) -> Run<'_> {
        Run {
            db: &self.db,
            sandbox: &self.sandbox,
            jobs: &self.jobs,
            seams: self.place_seams,
            bin_seams: self.bin_seams,
            now_ms: self.now_ms,
            clock: &*self.clock,
            adoption: AdoptionFrom::Plan,
            known_removals: true,
            temps: &self.temps,
            known: &self.known,
            staged_meta: &self.staged_meta,
            watcher_sync: &self.watcher_sync,
            track_retargeter: self.track_retargeter.as_ref(),
            hooks: Hooks {
                crash: self.injector,
                before_place: self
                    .hooks
                    .before_place
                    .as_ref()
                    .map(|hook| &*hook.0 as &dyn Fn(&Path)),
                before_set_aside: self
                    .hooks
                    .before_set_aside
                    .as_ref()
                    .map(|hook| &*hook.0 as &dyn Fn(&Path)),
                add_budget: self.add_budget.as_ref(),
            },
        }
    }

    /// Prepare: copy each source into its destination-side temp, checked
    /// in the same read, write its tags in that temp, capture before-state
    /// snapshots, and journal every intent as staged.
    fn prepare(
        &mut self,
        bundle: &PlanBundle,
        docs: &BTreeMap<String, TagDocument>,
    ) -> Result<(), PublishError> {
        if let Some(removal) = &bundle.removal {
            let tracks = removal
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let file = item.file.as_ref()?;
                    Some(RemovedFile {
                        journal_id: crate::publish::remove::journal_id(&bundle.id, index),
                        root_id: &item.seal.root_id,
                        rel: &item.seal.relative_path,
                        track_id: Some(&item.track_id),
                        file,
                    })
                });
            let sidecars =
                removal
                    .sidecars
                    .iter()
                    .enumerate()
                    .map(|(index, sidecar)| RemovedFile {
                        journal_id: crate::publish::remove::sidecar_journal_id(&bundle.id, index),
                        root_id: &sidecar.root_id,
                        rel: &sidecar.relative_path,
                        track_id: None,
                        file: &sidecar.file,
                    });
            let files: Vec<RemovedFile<'_>> = tracks.chain(sidecars).collect();
            for (count, file) in files.iter().enumerate() {
                self.prepare_remove(bundle, file)?;
                if count == 0 && (files.len() > 1 || !bundle.items.is_empty()) {
                    self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
                }
            }
        }
        if let Some(put_back) = &bundle.put_back {
            let copies: Vec<_> = put_back
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.home_already)
                .collect();
            for (count, (index, item)) in copies.iter().enumerate() {
                self.prepare_put_back(bundle, *index, item)?;
                if count == 0 && copies.len() > 1 {
                    self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
                }
            }
        }
        if let Some(added) = &bundle.added {
            self.prepare_added(bundle, added)?;
        }
        // Emit any case-only directory rename rows as `Prepared` BEFORE
        // staging the first item, so a crash anywhere during staging leaves
        // them `Prepared` and prevents `staged_in_full` from resuming without
        // them. They advance to `Staged` once every item finishes staging.
        let dir_renames = self.prepare_dir_renames_prepared(bundle)?;
        for (ordinal, item) in bundle.items.iter().enumerate() {
            if item.fingerprint.sha256.is_empty() {
                return Err(PublishError::Validation(
                    format!(
                        "source for track {} has no resolved fingerprint",
                        item.track_id
                    )
                    .into(),
                ));
            }
            let source = self
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)?;
            let before = docs
                .get(&item.track_id)
                .cloned()
                .unwrap_or_else(TagDocument::empty);
            let journal_id = audio_journal_id(&bundle.id, ordinal);
            let dest = self
                .sandbox
                .resolve_no_symlink(&item.dest_root, &item.dest_rel)?;
            self.sandbox.ensure_under_roots(&dest)?;
            if let Some(parent) = dest.parent() {
                crate::publish::folders::make(
                    &self.db,
                    &self.sandbox,
                    &bundle.id,
                    &item.dest_root,
                    parent,
                )?;
            }
            if let Some(replaced) = &item.replaces {
                let holds = paths::hash_regular_file(&dest)
                    .ok()
                    .filter(|hashed| hashed.sha256 == replaced.sha256);
                let Some(holds) = holds else {
                    return Err(PublishError::Validation(
                        format!(
                            "the file this one replaces at {} changed after planning",
                            item.dest_rel
                        )
                        .into(),
                    ));
                };
                self.known.record(holds.stat, &holds.sha256);
            }
            // A tag write saves in the temp itself, so its name carries the
            // container's extension. A write with no tag change stages the
            // source's own bytes, known before the copy.
            let pictures = self
                .planned_pictures(item)
                .map_err(|error| error.track(&item.track_id))?;
            let tags_change = !item.managed_updates.is_empty()
                || pictures.is_some()
                || item.normalize_tags
                || item.raw_header_restore.is_some();
            let temp = if tags_change {
                let extension = crate::publish::staging::writable_extension(item.format)
                    .map_err(|error| error.track(&item.track_id))?;
                self.sandbox
                    .audio_temp_path_for(&dest, &journal_id, extension)?
            } else {
                self.sandbox.temp_path_for(&dest, &journal_id)?
            };
            self.sandbox.ensure_under_roots(&temp)?;
            let journal = FileJournal {
                id: journal_id.clone(),
                bundle_id: bundle.id.clone(),
                kind: JournalKind::Audio,
                source: Some((item.source_root.clone(), item.source_rel.clone())),
                dest_root: item.dest_root.clone(),
                dest_rel: item.dest_rel.clone(),
                staged: temp.to_string_lossy().to_string(),
                backup: None,
                source_backup: None,
                source_sha256: Some(item.fingerprint.sha256.clone()),
                // A tag write's hash is known once its temp is written; the
                // row records it when it moves to staged.
                staged_sha256: if tags_change {
                    String::new()
                } else {
                    item.fingerprint.sha256.clone()
                },
                track_id: Some(item.track_id.clone()),
                commit_as: Some(if item.adopt.is_some() {
                    MgmtState::Imported
                } else if bundle.commit_as_undone {
                    MgmtState::Undone
                } else {
                    MgmtState::Managed
                }),
                state: JournalState::Prepared,
                seq: 0,
                replaces: item.replaces.as_ref().map(|replaced| JournalReplacement {
                    rel: item.dest_rel.clone(),
                    sha256: replaced.sha256.clone(),
                    track_id: replaced.track_id.clone(),
                    recycle_to: replaced.recycle_to.clone(),
                }),
            };
            // Journal first, then the temp: a crash between the two leaves
            // a row recovery knows about, never an orphan temp.
            self.journal_insert(&journal)?;
            // The file this one stands in for lends its permission bits:
            // the one it replaces at the destination, else its own source
            // in the library. A download coming in keeps the default.
            let mode = if item.replaces.is_some() {
                Some(paths::permission_bits(&dest)?)
            } else if item.adopt.is_none() {
                Some(paths::permission_bits(&source)?)
            } else {
                None
            };
            // One read of the source: hashed while it is copied.
            // When tags change, capture the source bytes up to the memory cap
            // without a premature pre-tag fsync so `stage_tags_with_bytes`
            // parses pre-edit tags from memory, edits in place, and syncs once.
            let mut captured_raw_header: Option<(crate::tags::save::RawHeaderSnapshot, Vec<u8>)> =
                None;
            let staged_sha = if tags_change {
                let (read, original_bytes) = paths::copy_hashed_for_tag_edit(
                    &source,
                    &temp,
                    None,
                    paths::TAG_EDIT_BUFFER_CAP,
                )?;
                verify_staged_source(item, &read)?;
                self.known.record(read.stat, &read.sha256);
                let saved = if let Some(raw_restore) = &item.raw_header_restore {
                    let raw_blob = self.blob(&raw_restore.snapshot.blob_sha256)?;
                    crate::publish::staging::stage_raw_header_restore(
                        &temp,
                        item.format,
                        &raw_blob,
                        raw_restore,
                    )
                    .map_err(|error| {
                        error
                            .track(&item.track_id)
                            .file(&item.source_root, &item.source_rel)
                    })?
                } else {
                    let original_bytes = if item.normalize_tags && original_bytes.is_none() {
                        Some(std::fs::read(&temp)?)
                    } else {
                        original_bytes
                    };
                    let needs_heal = item.normalize_tags
                        && original_bytes.as_deref().is_some_and(|bytes| {
                            crate::tags::save::raw_header::needs_structural_healing(
                                item.format,
                                bytes,
                            )
                        });
                    if needs_heal {
                        let dest_root = self.sandbox.root_dir(&item.dest_root)?;
                        let planned_before = Some((dest_root, item.track_id.as_str(), &before));
                        let (saved, snap, raw_blob) =
                            crate::publish::staging::stage_normalized_tags(
                                &temp,
                                item.format,
                                &item.managed_updates,
                                pictures.as_deref(),
                                original_bytes,
                                &item.fingerprint.sha256,
                                planned_before,
                            )
                            .map_err(|error| {
                                error
                                    .track(&item.track_id)
                                    .file(&item.source_root, &item.source_rel)
                            })?;
                        captured_raw_header = Some((snap, raw_blob));
                        saved
                    } else {
                        let is_existing_vorbis = item.adopt.is_none()
                            && matches!(
                                item.format,
                                crate::tags::AudioFormat::Flac
                                    | crate::tags::AudioFormat::Ogg
                                    | crate::tags::AudioFormat::Opus
                            );
                        let original_bytes = if is_existing_vorbis && original_bytes.is_none() {
                            Some(std::fs::read(&temp)?)
                        } else {
                            original_bytes
                        };
                        if is_existing_vorbis
                            && let Some(bytes) = original_bytes.as_deref()
                            && crate::tags::save::file_has_non_utf8_vorbis(item.format, bytes)
                        {
                            let (snap, raw_blob) =
                                crate::tags::save::raw_header::capture_raw_header(
                                    item.format,
                                    bytes,
                                )
                                .map_err(|refusal| {
                                    crate::publish::staging::map_refusal(refusal)
                                        .track(&item.track_id)
                                        .file(&item.source_root, &item.source_rel)
                                })?;
                            captured_raw_header = Some((snap, raw_blob));
                        }
                        crate::publish::staging::stage_tags_with_bytes(
                            &temp,
                            &item.managed_updates,
                            pictures.as_deref(),
                            original_bytes,
                        )
                        .map_err(|error| {
                            error
                                .track(&item.track_id)
                                .file(&item.source_root, &item.source_rel)
                        })?
                    }
                };
                if mode.is_some() {
                    let (file, _) = paths::open_regular(&temp)?;
                    paths::lend_mode(&file, mode, &temp);
                    crate::publish::journal::fsync_file(&file)?;
                }
                self.staged_meta.insert(
                    item.track_id.clone(),
                    StagedTrackMeta {
                        tag: saved.tag,
                        header: saved.header,
                        audio_verified_unchanged: saved.audio_verified_unchanged,
                    },
                );
                saved.sha256
            } else {
                let read = paths::copy_hashed(&source, &temp, mode)?;
                verify_staged_source(item, &read)?;
                self.known.record(read.stat, &read.sha256);
                read.sha256
            };
            let staged_stat = paths::FileStat::read(&temp).map_err(PublishError::from)?;
            self.known.record(staged_stat, &staged_sha);
            if let Some(parent) = temp.parent() {
                crate::publish::journal::fsync_dir(parent)?;
            }
            self.maybe_crash(CrashPoint::AfterTempWritten)?;
            if item.adopt.is_none() {
                self.capture_before(bundle, item, before, captured_raw_header)?;
            }
            // Staged only once its before-state is kept: recovery resumes
            // a bundle only when every row is staged. This durable write
            // also puts the before-state on disk ahead of the placement
            // that overwrites the file.
            durable(&self.db, "publish.journal_staged", |tx| {
                JournalWriter::new(tx).stage(&journal_id, &staged_sha)
            })?;
            for (side_ordinal, sidecar) in item.sidecars.iter().enumerate() {
                self.prepare_sidecar(
                    bundle,
                    &journal_id,
                    side_ordinal,
                    sidecar,
                    item.adopt.is_none(),
                )?;
            }
            for (index, output) in item.outputs.iter().enumerate() {
                self.prepare_output(bundle, &item.track_id, &journal_id, index, output)?;
            }
            for (index, removal) in item.removals.iter().enumerate() {
                self.prepare_removal(bundle, &journal_id, index, removal)?;
            }
            if ordinal == 0 && bundle.items.len() > 1 {
                self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
            }
        }
        self.stage_dir_renames(&dir_renames)?;
        Ok(())
    }

    /// Before-state for undo and the first-management baseline: its
    /// files in the undo folder first, then the rows naming them in one
    /// ordinary write. The durable `Staged` write that follows puts the
    /// rows on disk before the file is overwritten.
    fn capture_before(
        &self,
        bundle: &PlanBundle,
        item: &crate::publish::planner::PlanItem,
        before: TagDocument,
        raw_header: Option<(crate::tags::save::RawHeaderSnapshot, Vec<u8>)>,
    ) -> Result<(), PublishError> {
        let retention = self.undo_retention_days.load(Ordering::Relaxed);
        let (today, expires) = (self.today_day, self.today_day + retention);
        let (prior_mgmt, prior_full) = long_read(&self.db, "publish.capture_state", |conn| {
            Ok((
                management_state(conn, &item.track_id)?,
                prior_management_state(conn, &item.track_id)?,
            ))
        })?;
        let raw_header_sha = raw_header
            .as_ref()
            .map(|(snap, _)| snap.blob_sha256.clone());
        let before_state = crate::publish::undo::BeforeState {
            doc: before,
            source_root: item.source_root.clone(),
            source_sha256: item.fingerprint.sha256.clone(),
            source_rel: item.source_rel.clone(),
            mgmt_state_before: prior_mgmt.clone(),
            management_state_before: prior_full,
            raw_header_blob: raw_header.as_ref().map(|(snap, _)| snap.clone()),
        };
        let doc = before_state.to_bytes()?;
        let pictures = &before_state.doc.picture_bytes;
        let mut blobs: Vec<&[u8]> = vec![&doc];
        blobs.extend(pictures.values().map(std::sync::Arc::as_ref));
        if let Some((_, raw_bytes)) = &raw_header {
            blobs.push(raw_bytes.as_slice());
        }
        self.blobs.keep(
            &self.db,
            Lane::Background,
            "publish.capture_before",
            &blobs,
            |tx, hashes| {
                if management_state(tx, &item.track_id)? != prior_mgmt {
                    return Err(PublishError::Snapshot(
                        format!(
                            "track {} changed while its before-state was kept",
                            item.track_id
                        )
                        .into(),
                    ));
                }
                let pic_end = 1 + pictures.len();
                if !pictures
                    .keys()
                    .eq(hashes.get(1..pic_end).unwrap_or(&[]).iter())
                {
                    return Err(PublishError::Snapshot("picture bytes hash mismatch".into()));
                }
                if let Some(expected_raw) = raw_header_sha.as_deref()
                    && hashes.get(pic_end).map(String::as_str) != Some(expected_raw)
                {
                    return Err(PublishError::Snapshot(
                        "raw header blob hash mismatch".into(),
                    ));
                }
                let blob = hashes
                    .first()
                    .ok_or_else(|| PublishError::Snapshot("before-state was not kept".into()))?;
                let snapshots = SnapshotStore::new(tx);
                let baselines = crate::publish::snapshots::BaselineStore::new(tx);
                // First-management baseline: captured once, immutable
                // forever. A baseline that appeared concurrently wins; the
                // only Snapshot error capture raises is already-exists.
                if baselines.get(&item.track_id)?.is_none() {
                    for sha256 in pictures.keys() {
                        snapshots.add_ref(sha256, BlobOwner::Baseline, &item.track_id)?;
                    }
                    if let Some(raw_sha) = raw_header_sha.as_deref() {
                        snapshots.add_ref(raw_sha, BlobOwner::Baseline, &item.track_id)?;
                    }
                    match baselines.capture(
                        &item.track_id,
                        blob,
                        &item.source_root,
                        &item.source_rel,
                        today,
                    ) {
                        Ok(()) | Err(PublishError::Snapshot(_)) => {}
                        Err(other) => return Err(other),
                    }
                }
                for sha256 in pictures.keys() {
                    snapshots.add_ref(sha256, BlobOwner::Operation, &bundle.id)?;
                }
                if let Some(raw_sha) = raw_header_sha.as_deref() {
                    snapshots.add_ref(raw_sha, BlobOwner::Operation, &bundle.id)?;
                }
                snapshots.record(
                    &format!("{}-{}", bundle.id, item.track_id),
                    &bundle.id,
                    &item.track_id,
                    blob,
                    today,
                    expires,
                )
            },
        )
    }
}

/// Deterministic journal ids for idempotent retry: an audio file's row,
/// then one per sidecar, generated output and removal it carries.
/// Zero-padded to 3 digits, so `MAX_PLAN_SUBJECTS` (1000, ordinals `000`..`999`)
/// is the ceiling for lexical sort order.
pub(super) fn audio_journal_id(bundle_id: &str, ordinal: usize) -> String {
    format!("{bundle_id}-{ordinal:03}-audio")
}

pub(super) fn sidecar_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-sidecar-{index}")
}

pub(super) fn output_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-output-{index}")
}

pub(super) fn removal_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-remove-{index}")
}

/// Probe the root a journal's file is under, by the steps its kind may
/// take: a removal's root may be a remove-only one.
pub(in crate::publish) fn probe_root(
    sandbox: &Sandbox,
    journal: &FileJournal,
) -> Result<(), PublishError> {
    match journal.kind {
        JournalKind::Remove | JournalKind::PutBack => {
            sandbox.probe_removal_placement(&journal.dest_root)?
        }
        JournalKind::Audio
        | JournalKind::Sidecar
        | JournalKind::Artwork
        | JournalKind::Output
        | JournalKind::Add
        | JournalKind::Delete
        | JournalKind::DirRename => sandbox.probe_placement(&journal.dest_root)?,
    };
    Ok(())
}

/// Every journal row `prepare` writes for a bundle staged in full.
pub(in crate::publish) fn journal_ids(bundle: &PlanBundle) -> Vec<String> {
    let mut ids = bundle
        .removal
        .as_ref()
        .map(|removal| crate::publish::remove::journal_ids(&bundle.id, removal))
        .unwrap_or_default();
    if let Some(put_back) = &bundle.put_back {
        ids.extend(crate::publish::put_back::journal_ids(&bundle.id, put_back));
    }
    ids.extend(crate::publish::add::journal_ids(bundle));
    for (ordinal, item) in bundle.items.iter().enumerate() {
        let audio = audio_journal_id(&bundle.id, ordinal);
        ids.extend((0..item.sidecars.len()).map(|index| sidecar_journal_id(&audio, index)));
        ids.extend((0..item.outputs.len()).map(|index| output_journal_id(&audio, index)));
        ids.extend((0..item.removals.len()).map(|index| removal_journal_id(&audio, index)));
        ids.push(audio);
    }
    ids
}

/// One file a removal moves, with its row's id and its track, if any.
pub(super) struct RemovedFile<'a> {
    pub(super) journal_id: String,
    pub(super) root_id: &'a str,
    pub(super) rel: &'a str,
    pub(super) track_id: Option<&'a str>,
    pub(super) file: &'a crate::publish::planner::RemoveFile,
}

/// Prune newly empty source parents up to (not including) the root,
/// after a moved file's source went. Each folder goes only while empty and
/// never through a link below the root. An empty folder left behind is not
/// worth a stuck write, so a failure is logged and the cleanup stands.
pub(in crate::publish) fn prune_empty_parents(sandbox: &Sandbox, root_id: &str, source: &Path) {
    let Ok(root) = sandbox.root_dir(root_id) else {
        return;
    };
    prune_below(root, source);
}

/// [`prune_empty_parents`] after a removed file left for the recycle bin,
/// in any folder a removal may take files from.
pub(in crate::publish) fn prune_removed_parents(sandbox: &Sandbox, root_id: &str, removed: &Path) {
    let Ok(root) = sandbox.removal_root_dir(root_id) else {
        return;
    };
    prune_below(root, removed);
}

fn prune_below(root: &Path, source: &Path) {
    let mut cursor = source.parent();
    while let Some(dir) = cursor {
        if dir == root || !dir.starts_with(root) {
            break;
        }
        if let Err(error) = paths::ensure_no_symlink_below(root, dir) {
            tracing::warn!(dir = %dir.display(), %error, "an emptied source folder was left");
            break;
        }
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                    || error.raw_os_error() == Some(libc::EEXIST) =>
            {
                break;
            }
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "an emptied source folder was left");
                break;
            }
        }
        cursor = dir.parent();
    }
}
