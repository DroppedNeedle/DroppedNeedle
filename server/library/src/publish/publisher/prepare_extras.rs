//! Staging helpers for directory renames, sidecars, generated outputs, removals, adds, and put-backs.

use std::path::{Path, PathBuf};

use droppedneedle_kernel::db::Lane;

use crate::publish::PublishError;
use crate::publish::journal::{
    FileJournal, JournalKind, JournalReplacement, JournalState, JournalWriter,
};
use crate::publish::paths;
use crate::publish::planner::{PlanBundle, SpaceProbe};
use crate::publish::snapshots::{BlobOwner, SnapshotStore, sha256_hex};

use super::prepare::{RemovedFile, output_journal_id, removal_journal_id, sidecar_journal_id};
use super::{CrashPoint, PublishRun, Publisher, durable, long_read};

impl<P: SpaceProbe> Publisher<P> {
    /// On case-insensitive filesystems, emit durably-journaled two-hop
    /// `DirRename` rows (deepest-child first, initially `Prepared`) for every
    /// directory prefix whose spelling changes only by case (`same_file(old, new)`)
    /// and that holds no outside tracks (including excluded/missing) or
    /// untracked files on disk.
    pub(super) fn prepare_dir_renames_prepared(
        &self,
        bundle: &PlanBundle,
    ) -> Result<Vec<String>, PublishError> {
        use std::collections::{BTreeSet, HashSet};
        // Collect candidate (depth, root_id, old_dir_rel, new_dir_rel) pairs.
        let mut candidates: BTreeSet<(usize, String, String, String)> = BTreeSet::new();
        let collect_dir_pair = |candidates: &mut BTreeSet<(usize, String, String, String)>,
                                src_root: &str,
                                src_rel: &str,
                                dst_root: &str,
                                dst_rel: &str| {
            if src_root != dst_root {
                return;
            }
            let src_dir = Path::new(src_rel)
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("");
            let dst_dir = Path::new(dst_rel)
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("");
            if src_dir.is_empty()
                || dst_dir.is_empty()
                || src_dir == dst_dir
                || paths::collision_key(src_root, src_dir)
                    != paths::collision_key(dst_root, dst_dir)
            {
                return;
            }
            let src_parts: Vec<&str> = src_dir.split('/').collect();
            let dst_parts: Vec<&str> = dst_dir.split('/').collect();
            if src_parts.len() != dst_parts.len() {
                return;
            }
            // Build per-component renames deepest first: each step renames
            // only its final component while keeping ancestor spelling from
            // `src_parts` so the parent exists verbatim during Hop 1/2.
            for idx in (0..src_parts.len()).rev() {
                if src_parts[idx] == dst_parts[idx] {
                    continue;
                }
                let prefix = if idx == 0 {
                    String::new()
                } else {
                    src_parts[..idx].join("/")
                };
                let old_comp = if prefix.is_empty() {
                    src_parts[idx].to_owned()
                } else {
                    format!("{prefix}/{}", src_parts[idx])
                };
                let new_comp = if prefix.is_empty() {
                    dst_parts[idx].to_owned()
                } else {
                    format!("{prefix}/{}", dst_parts[idx])
                };
                candidates.insert((idx + 1, src_root.to_owned(), old_comp, new_comp));
            }
        };
        let mut bundle_paths: HashSet<PathBuf> = HashSet::new();
        for item in &bundle.items {
            if let Ok(p) = self
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)
            {
                bundle_paths.insert(p);
            }
            if let Ok(p) = self
                .sandbox
                .resolve_no_symlink(&item.dest_root, &item.dest_rel)
            {
                bundle_paths.insert(p);
            }
            collect_dir_pair(
                &mut candidates,
                &item.source_root,
                &item.source_rel,
                &item.dest_root,
                &item.dest_rel,
            );
            for sidecar in &item.sidecars {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                {
                    bundle_paths.insert(p);
                }
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                {
                    bundle_paths.insert(p);
                }
                collect_dir_pair(
                    &mut candidates,
                    &sidecar.source_root,
                    &sidecar.source_rel,
                    &sidecar.dest_root,
                    &sidecar.dest_rel,
                );
            }
            for output in &item.outputs {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                {
                    bundle_paths.insert(p);
                }
            }
            for removal in &item.removals {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&removal.dest_root, &removal.dest_rel)
                {
                    bundle_paths.insert(p);
                }
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let bundle_tracks_json = serde_json::to_string(
            &bundle
                .items
                .iter()
                .map(|i| i.track_id.as_str())
                .collect::<Vec<_>>(),
        )?;
        // Order deepest first (descending depth, then deterministic path order).
        let mut ordered: Vec<(usize, String, String, String)> = candidates.into_iter().collect();
        ordered.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut ordinal = 0usize;
        let mut ids = Vec::new();
        for (_, root_id, old_rel, new_rel) in ordered {
            let Ok(old_abs) = self.sandbox.resolve_no_symlink(&root_id, &old_rel) else {
                continue;
            };
            let Ok(new_abs) = self.sandbox.resolve_no_symlink(&root_id, &new_rel) else {
                continue;
            };
            // Only emit DirRename when the filesystem treats old and new as the
            // same directory (case-insensitive FS). On case-sensitive FS,
            // `folders::make` creates the new folder and cleanup prunes the old.
            if !paths::same_file(&old_abs, &new_abs) {
                continue;
            }
            let prefix_start = format!("{old_rel}/");
            let shared_db: bool = long_read(&self.db, "publish.dir_rename_shared", |conn| {
                Ok(conn
                    .prepare_cached(crate::publish::sql::SUBTREE_OUTSIDE_TRACKS.text())?
                    .query_row(
                        rusqlite::params![root_id, prefix_start, bundle_tracks_json],
                        |row| row.get::<_, bool>(0),
                    )?)
            })?;
            if shared_db || !dir_only_holds_bundle_files(&old_abs, &bundle_paths) {
                continue;
            }
            let journal_id = format!("{}-dir-{ordinal:03}", bundle.id);
            ordinal += 1;
            let staged = self.sandbox.dir_case_temp_path_for(&old_abs, &journal_id)?;
            self.sandbox.ensure_under_roots(&staged)?;
            let journal = FileJournal {
                id: journal_id.clone(),
                bundle_id: bundle.id.clone(),
                kind: JournalKind::DirRename,
                source: Some((root_id.clone(), old_rel)),
                dest_root: root_id,
                dest_rel: new_rel,
                staged: staged.to_string_lossy().to_string(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            };
            durable(&self.db, "publish.journal_dir_rename_prepared", |tx| {
                JournalWriter::new(tx).insert(&journal)
            })?;
            ids.push(journal_id);
        }
        Ok(ids)
    }

    /// Advance pre-inserted `DirRename` journal rows from `Prepared` to `Staged`
    /// once every file in the bundle has staged cleanly.
    pub(super) fn stage_dir_renames(&self, ids: &[String]) -> Result<(), PublishError> {
        if ids.is_empty() {
            return Ok(());
        }
        durable(&self.db, "publish.journal_dir_rename_staged", |tx| {
            let writer = JournalWriter::new(tx);
            for id in ids {
                writer.advance(id, JournalState::Prepared, JournalState::Staged)?;
            }
            Ok(())
        })
    }
}

/// True when `dir` recursively contains no symlinks, unreadable entries, or
/// regular files outside `bundle_paths` (comparing via `same_file` so
/// case-insensitive paths match). Fails closed (`false`) on any I/O error.
fn dir_only_holds_bundle_files(
    dir: &Path,
    bundle_paths: &std::collections::HashSet<PathBuf>,
) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return false;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                return false;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let owned = bundle_paths
                    .iter()
                    .any(|bp| bp == &path || paths::same_file(bp, &path));
                if !owned {
                    return false;
                }
            } else {
                return false;
            }
        }
    }
    true
}

impl<P: SpaceProbe> PublishRun<'_, P> {
    /// Stage one sidecar as a verified byte copy with its own journal.
    /// `keep_mode` gives the copy its source's permission bits (a sidecar
    /// already in the library, not one arriving with a download).
    pub(super) fn prepare_sidecar(
        &mut self,
        bundle: &PlanBundle,
        audio_journal_id: &str,
        side_ordinal: usize,
        sidecar: &crate::publish::planner::SidecarPlan,
        keep_mode: bool,
    ) -> Result<(), PublishError> {
        let source = self
            .sandbox
            .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)?;
        let journal_id = sidecar_journal_id(audio_journal_id, side_ordinal);
        let dest = self
            .sandbox
            .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        if let Some(parent) = dest.parent() {
            crate::publish::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &sidecar.dest_root,
                parent,
            )?;
        }
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        let staged_sha = sidecar
            .rewritten
            .as_ref()
            .map_or(&sidecar.fingerprint.sha256, |r| &r.sha256)
            .clone();
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Sidecar,
            source: Some((sidecar.source_root.clone(), sidecar.source_rel.clone())),
            dest_root: sidecar.dest_root.clone(),
            dest_rel: sidecar.dest_rel.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(sidecar.fingerprint.sha256.clone()),
            staged_sha256: staged_sha.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        })?;
        let mode = keep_mode
            .then(|| paths::permission_bits(&source))
            .transpose()?;
        if let Some(rewritten) = &sidecar.rewritten {
            let cap =
                (crate::publish::playlist::MAX_PLAYLIST_BYTES as u64).max(sidecar.fingerprint.size);
            let (orig_bytes, hashed) = paths::read_regular_capped(&source, cap)?;
            if hashed.size != sidecar.fingerprint.size
                || hashed.sha256 != sidecar.fingerprint.sha256
            {
                return Err(PublishError::Validation(
                    format!("sidecar {} changed after planning", sidecar.source_rel).into(),
                ));
            }
            let rewritten_bytes = self.blob(&rewritten.sha256)?;
            if rewritten_bytes.len() as u64 != rewritten.size
                || sha256_hex(&rewritten_bytes) != rewritten.sha256
            {
                return Err(PublishError::Validation(
                    format!(
                        "rewritten sidecar {} does not match planned bytes",
                        sidecar.dest_rel
                    )
                    .into(),
                ));
            }
            // Keep original bytes under Operation (for lossless Undo and so
            // `commit_bundle` can add `BlobOwner::Baseline` atomically).
            let orig_sha = hashed.sha256.clone();
            self.blobs.keep(
                &self.db,
                Lane::Background,
                "publish.keep_rewritten_sidecar",
                &[orig_bytes.as_slice()],
                |tx, _| {
                    SnapshotStore::new(tx).add_ref(&orig_sha, BlobOwner::Operation, &bundle.id)?;
                    Ok(())
                },
            )?;
            write_staged_temp(&temp, &rewritten_bytes, mode)?;
            self.known.record(hashed.stat, &orig_sha);
            self.known
                .record(paths::FileStat::read(&temp)?, &rewritten.sha256);
        } else {
            let read = paths::copy_hashed(&source, &temp, mode)?;
            if read.size != sidecar.fingerprint.size || read.sha256 != sidecar.fingerprint.sha256 {
                return Err(PublishError::Validation(
                    format!("sidecar {} changed after planning", sidecar.source_rel).into(),
                ));
            }
            self.known.record(read.stat, &read.sha256);
            self.known
                .record(paths::FileStat::read(&temp)?, &read.sha256);
            if let Some(parent) = temp.parent() {
                crate::publish::journal::fsync_dir(parent)?;
            }
        }
        self.journal_staged(&journal_id)
    }

    /// Stage one generated file from the blob store under its own journal.
    pub(super) fn prepare_output(
        &mut self,
        bundle: &PlanBundle,
        track_id: &str,
        audio_journal_id: &str,
        index: usize,
        output: &crate::publish::planner::GeneratedOutput,
    ) -> Result<(), PublishError> {
        let bytes = self.blob(&output.sha256)?;
        if sha256_hex(&bytes) != output.sha256 {
            return Err(PublishError::Validation(
                format!(
                    "generated {} for {} is not the planned file",
                    output.kind.as_str(),
                    output.dest_rel
                )
                .into(),
            ));
        }
        let journal_id = output_journal_id(audio_journal_id, index);
        let dest = self
            .sandbox
            .resolve_no_symlink(&output.dest_root, &output.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        if let Some(parent) = dest.parent() {
            crate::publish::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &output.dest_root,
                parent,
            )?;
        }
        // The file it replaces must still be the one planned against, and
        // have a bin entry to go to; it lends the new file its permissions,
        // and its bytes are kept for undo before anything moves.
        let mut mode = None;
        if let Some(replaced) = &output.replaces {
            if replaced.recycle_to.is_empty() {
                return Err(PublishError::Validation(
                    format!("the file {} replaces has no bin entry", output.dest_rel).into(),
                ));
            }
            let held = paths::read_regular_capped(&dest, crate::publish::REPLACED_COVER_MAX_BYTES)
                .ok()
                .filter(|(_, hashed)| hashed.sha256 == replaced.sha256);
            let Some((held, hashed)) = held else {
                return Err(PublishError::Validation(
                    format!(
                        "the file {} replaces changed after planning",
                        output.dest_rel
                    )
                    .into(),
                ));
            };
            self.known.record(hashed.stat, &hashed.sha256);
            mode = Some(paths::permission_bits(&dest)?);
            self.keep_replaced(bundle, track_id, output, &held)?;
        }
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Output,
            source: None,
            dest_root: output.dest_root.clone(),
            dest_rel: output.dest_rel.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: None,
            staged_sha256: output.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: output.replaces.as_ref().map(|replaced| JournalReplacement {
                rel: output.dest_rel.clone(),
                sha256: replaced.sha256.clone(),
                track_id: None,
                recycle_to: replaced.recycle_to.clone(),
            }),
        })?;
        write_staged_temp(&temp, &bytes, mode)?;
        self.journal_staged(&journal_id)
    }

    /// Keep the bytes of a file a generated one replaces: for the run's
    /// undo, and as the track's original when they are no file Library
    /// Management wrote for the album (the cover the files came with).
    fn keep_replaced(
        &self,
        bundle: &PlanBundle,
        track_id: &str,
        output: &crate::publish::planner::GeneratedOutput,
        bytes: &[u8],
    ) -> Result<(), PublishError> {
        let now_ms = self.now_ms;
        self.blobs.keep(
            &self.db,
            Lane::Background,
            "publish.keep_replaced",
            &[bytes],
            |tx, hashes| {
                let sha256 = hashes.first().ok_or_else(|| {
                    PublishError::Snapshot("the replaced file was not kept".into())
                })?;
                let snapshots = SnapshotStore::new(tx);
                snapshots.add_ref(sha256, BlobOwner::Operation, &bundle.id)?;
                if !crate::publish::operations::generated_before(tx, track_id, sha256)?
                    && crate::publish::snapshots::BaselineStore::new(tx).capture_cover(
                        track_id,
                        &output.dest_root,
                        &output.dest_rel,
                        sha256,
                        now_ms,
                    )?
                {
                    snapshots.add_ref(sha256, BlobOwner::Baseline, track_id)?;
                }
                Ok(())
            },
        )
    }

    /// Journal taking away one generated file (an undo), inserted and
    /// staged in one durable write. Nothing moves until publish; the file
    /// must still hold the bytes that were written.
    pub(super) fn prepare_removal(
        &mut self,
        bundle: &PlanBundle,
        audio_journal_id: &str,
        index: usize,
        removal: &crate::publish::planner::GeneratedOutput,
    ) -> Result<(), PublishError> {
        let journal_id = removal_journal_id(audio_journal_id, index);
        let dest = self
            .sandbox
            .resolve_no_symlink(&removal.dest_root, &removal.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        let aside = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&aside)?;
        crate::publish::generated::check(&dest, &removal.sha256)?;
        let journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Delete,
            source: None,
            dest_root: removal.dest_root.clone(),
            dest_rel: removal.dest_rel.clone(),
            staged: aside.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(removal.sha256.clone()),
            staged_sha256: removal.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        };
        durable(&self.db, "publish.journal_removal", |tx| {
            let writer = JournalWriter::new(tx);
            writer.insert(&journal)?;
            writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
        })
    }

    /// Journal one file a removal takes away, inserted and staged in one
    /// durable write. Nothing moves until publish.
    pub(super) fn prepare_remove(
        &mut self,
        bundle: &PlanBundle,
        removed: &RemovedFile<'_>,
    ) -> Result<(), PublishError> {
        let RemovedFile {
            journal_id,
            root_id,
            rel,
            track_id,
            file,
        } = removed;
        let journal_id = journal_id.clone();
        let dest = self.sandbox.resolve_removal(root_id, rel)?;
        let aside = self.sandbox.backup_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_removal_roots(&aside)?;
        let journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Remove,
            source: None,
            dest_root: (*root_id).to_owned(),
            dest_rel: (*rel).to_owned(),
            staged: aside.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(file.fingerprint.sha256.clone()),
            staged_sha256: file.fingerprint.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: Some(JournalReplacement {
                rel: (*rel).to_owned(),
                sha256: file.fingerprint.sha256.clone(),
                track_id: track_id.map(str::to_owned),
                recycle_to: file.recycle_to.clone(),
            }),
        };
        durable(&self.db, "publish.journal_remove", |tx| {
            let writer = JournalWriter::new(tx);
            writer.insert(&journal)?;
            writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
        })
    }

    /// Journal the file a bundle adds and write its bytes to the row's
    /// hidden temp, or, for the undo of an add, journal taking that file
    /// away (inserted and staged in one durable write; nothing moves until
    /// publish).
    pub(super) fn prepare_added(
        &mut self,
        bundle: &PlanBundle,
        added: &crate::publish::add::Added,
    ) -> Result<(), PublishError> {
        let journal_id = crate::publish::add::journal_id(&bundle.id, added);
        let file = &added.file;
        let dest = self
            .sandbox
            .resolve_no_symlink(&file.root_id, &file.relative_path)?;
        self.sandbox.ensure_under_roots(&dest)?;
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        let mut journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Add,
            source: None,
            dest_root: file.root_id.clone(),
            dest_rel: file.relative_path.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: None,
            staged_sha256: file.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        };
        if added.undoes.is_some() {
            crate::publish::generated::check(&dest, &file.sha256)?;
            journal.kind = JournalKind::Delete;
            journal.source_sha256 = Some(file.sha256.clone());
            return durable(&self.db, "publish.journal_take_back", |tx| {
                let writer = JournalWriter::new(tx);
                writer.insert(&journal)?;
                writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
            });
        }
        let bytes = self
            .added_bytes
            .take()
            .ok_or_else(|| PublishError::Journal("an added file came with no bytes".into()))?;
        if bytes.len() as u64 != file.size || sha256_hex(&bytes) != file.sha256 {
            return Err(PublishError::Validation(
                "the bytes to add are not the planned file".into(),
            ));
        }
        if let Some(parent) = dest.parent() {
            crate::publish::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &file.root_id,
                parent,
            )?;
            // A folder swapped for a link while it was being made.
            paths::ensure_no_symlink_below(self.sandbox.root_dir(&file.root_id)?, parent)?;
        }
        self.journal_insert(&journal)?;
        write_staged_temp(&temp, &bytes, None)?;
        self.maybe_crash(CrashPoint::AfterTempWritten)?;
        self.journal_staged(&journal_id)
    }

    /// Journal one file a put-back brings home, then make the row's hidden
    /// temp beside home: a hard link of its recycled copy when both are on
    /// one filesystem, else a copy of it with the copy's permission bits
    /// and modified time, hashed in the one read that copies it.
    pub(super) fn prepare_put_back(
        &mut self,
        bundle: &PlanBundle,
        index: usize,
        item: &crate::publish::planner::PutBackItem,
    ) -> Result<(), PublishError> {
        let journal_id = crate::publish::put_back::journal_id(&bundle.id, index);
        let home = self
            .sandbox
            .resolve_removal(&item.root_id, &item.relative_path)?;
        if let Some(parent) = home.parent() {
            crate::publish::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &item.root_id,
                parent,
            )?;
        }
        let temp = self.sandbox.temp_path_for(&home, &journal_id)?;
        self.sandbox.ensure_under_removal_roots(&temp)?;
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::PutBack,
            source: None,
            dest_root: item.root_id.clone(),
            dest_rel: item.relative_path.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(item.fingerprint.sha256.clone()),
            staged_sha256: item.fingerprint.sha256.clone(),
            track_id: item.track_id.clone(),
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        })?;
        if !crate::publish::put_back::link_temp(&self.sandbox, item, &temp, self.place_seams)? {
            let copy = std::fs::symlink_metadata(&item.copy).map_err(PublishError::from)?;
            let bits = {
                use std::os::unix::fs::PermissionsExt as _;
                copy.permissions().mode() & 0o777
            };
            crate::publish::put_back::copy_into(&self.sandbox, item, &temp, bits)?;
            // The file comes home with the time it was last changed, not today.
            let dated = copy.modified().and_then(|modified| {
                use std::os::unix::fs::OpenOptionsExt as _;
                std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&temp)?
                    .set_modified(modified)
            });
            if let Err(error) = dated {
                tracing::warn!(%error, "a file put back keeps today's modified time");
            }
        }
        self.temps
            .insert(journal_id.clone(), paths::FileStat::read(&temp)?);
        self.maybe_crash(CrashPoint::AfterTempWritten)?;
        self.journal_staged(&journal_id)
    }

    /// Compensate a pre-commit failure with the unwind recovery uses:
    /// remove published destinations whose bytes still match the staged
    /// copy, restore same-path backups, delete unpublished temps, and
    /// mark journals compensated. A row whose original could not go home
    /// keeps its backup and needs attention; the publish still fails with
    /// its own error. True when a backup was kept.
    pub(super) fn compensate(&mut self, bundle: &PlanBundle) -> Result<bool, PublishError> {
        Ok(self.run().unwind(&bundle.id)?.is_some())
    }
}

/// Write bytes held in memory (a generated file, a file a plugin adds) to
/// a new staged temp, with the permission bits `mode` when given, and put
/// it and its folder on disk. Whatever was under the name goes first; a
/// temp that fails part way is ours (just created), so it goes too.
fn write_staged_temp(temp: &Path, bytes: &[u8], mode: Option<u32>) -> Result<(), PublishError> {
    use std::io::Write as _;
    let written = (|| {
        let mut file = paths::create_hidden(temp).map_err(PublishError::from)?;
        file.write_all(bytes).map_err(PublishError::from)?;
        paths::lend_mode(&file, mode, temp);
        crate::publish::journal::fsync_file(&file)?;
        if let Some(parent) = temp.parent() {
            crate::publish::journal::fsync_dir(parent)?;
        }
        Ok(())
    })();
    if written.is_err()
        && let Err(error) = std::fs::remove_file(temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(temp = %temp.display(), %error, "partial staging temp not removed");
    }
    written
}
