//! Post-commit source and backup cleanup, directory pruning, and watcher digest sync.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::publish::PublishError;
use crate::publish::journal::{
    FileJournal, JournalKind, JournalState, JournalStore, JournalWriter, MgmtState,
};
use crate::publish::paths::{self, FileStat};
use crate::publish::planner::PlanBundle;
use crate::publish::publisher::{CrashPoint, durable, long_read};

use super::{Run, removal_stat};

impl Run<'_> {
    /// Re-digest every folder touched by `bundle_id` strictly after cleanup
    /// has settled (`pending == false`), patch `library_folder_digests` for
    /// already-baselined roots, and push the live patch to `WatcherSync`.
    /// Skipped for added files and bundles containing any unsynced non-adopted
    /// audio row (manual tag edits, undos, writes over externally edited
    /// sources, pre-upgrade plans, or missing plans), returning the touched
    /// roots so callers can schedule a follow-up scan. Never fails an
    /// already-committed publish.
    pub(super) fn sync_watcher_after_cleanup(
        &self,
        bundle_id: &str,
        plan: Option<&PlanBundle>,
    ) -> BTreeSet<String> {
        let Ok((rows, unsynced)) = long_read(self.db, "publish.watcher_sync_check", |conn| {
            let rows = JournalStore::new(conn).bundle(bundle_id)?;
            if plan.is_some_and(|plan| plan.added.is_some())
                || rows.iter().any(|journal| journal.kind == JournalKind::Add)
                || crate::publish::planner::bundle_has_unsynced_audio(plan, &rows)
            {
                return Ok::<_, PublishError>((rows, true));
            }
            let has_non_adopted_audio = rows.iter().any(|journal| {
                journal.kind == JournalKind::Audio && journal.commit_as != Some(MgmtState::Imported)
            });
            let empty_stat = if has_non_adopted_audio {
                match crate::publish::planner::any_audio_track_has_empty_stat(conn, &rows) {
                    Ok(empty) => empty,
                    Err(error) => {
                        tracing::warn!(
                            bundle_id,
                            %error,
                            "post-cleanup track stat check failed; skipping watcher digest patch"
                        );
                        true
                    }
                }
            } else {
                false
            };
            Ok((rows, empty_stat))
        }) else {
            return plan
                .map(|plan| crate::wiring::bundle_roots(plan).into_iter().collect())
                .unwrap_or_default();
        };
        if unsynced {
            return roots_of_rows(&rows);
        }
        let mut touched: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for journal in &rows {
            if journal.kind == JournalKind::DirRename {
                add_dir_and_ancestors(
                    touched.entry(journal.dest_root.clone()).or_default(),
                    &journal.dest_rel,
                );
                if let Some((src_root, src_rel)) = &journal.source {
                    add_dir_and_ancestors(touched.entry(src_root.clone()).or_default(), src_rel);
                }
            } else {
                add_dir_and_ancestors(
                    touched.entry(journal.dest_root.clone()).or_default(),
                    parent_rel(&journal.dest_rel),
                );
                if let Some((src_root, src_rel)) = &journal.source {
                    add_dir_and_ancestors(
                        touched.entry(src_root.clone()).or_default(),
                        parent_rel(src_rel),
                    );
                }
            }
        }
        for (root_id, dirs) in touched {
            let Ok(root_dir) = self
                .sandbox
                .root_dir(&root_id)
                .or_else(|_| self.sandbox.removal_root_dir(&root_id))
            else {
                continue;
            };
            let mut updates = Vec::with_capacity(dirs.len());
            for rel_dir in dirs {
                match crate::scan::walk::digest_folder(root_dir, &rel_dir) {
                    Ok(digest) => updates.push((rel_dir, digest)),
                    Err(error) => {
                        tracing::debug!(
                            bundle_id,
                            root_id,
                            rel_dir,
                            %error,
                            "post-cleanup folder digest skipped"
                        );
                    }
                }
            }
            if updates.is_empty() {
                continue;
            }
            if let Err(error) = crate::scan::sqlite_store::patch_folder_digests_if_baselined(
                self.db, &root_id, &updates,
            ) {
                tracing::warn!(
                    bundle_id,
                    root_id,
                    %error,
                    "post-cleanup folder digest patch failed"
                );
            }
            self.watcher_sync
                .push(crate::scan::watcher::FolderDigestPatch { root_id, updates });
        }
        BTreeSet::new()
    }

    /// Post-commit cleanup, row by row: `Cleaned`, or `CleanupPending` for
    /// a later pass when a row fails. Never rolls back the commit. True
    /// when some cleanup stays pending. A database that refused a call ends
    /// it there.
    pub(super) fn cleanup(
        &self,
        bundle_id: &str,
        plan: Option<&PlanBundle>,
    ) -> Result<bool, PublishError> {
        let mut pending = false;
        let mut cleaned_any = false;
        let mut unlinked_source_parents: BTreeSet<(PathBuf, PathBuf)> = BTreeSet::new();
        let all_rows = self.rows(bundle_id)?;
        let bundle_dests: Vec<(String, paths::CollisionKey)> = all_rows
            .iter()
            .filter(|j| {
                matches!(
                    j.kind,
                    JournalKind::Audio
                        | JournalKind::Sidecar
                        | JournalKind::Artwork
                        | JournalKind::Output
                        | JournalKind::PutBack
                        | JournalKind::Add
                )
            })
            .map(|j| {
                (
                    j.id.clone(),
                    paths::collision_key(&j.dest_root, &j.dest_rel),
                )
            })
            .collect();
        for journal in all_rows {
            if !matches!(
                journal.state,
                JournalState::Committed | JournalState::CleanupPending
            ) {
                continue;
            }
            let failed = match self.cleanup_row(
                &journal,
                plan,
                &bundle_dests,
                &mut unlinked_source_parents,
            ) {
                Ok(()) => false,
                Err(error) if error.wrote_nothing() => return Err(error),
                // While its bin is unknown the bins' source has logged why,
                // once; each retry stays quiet.
                Err(error) if self.sandbox.bin_for(&journal.dest_root).is_err() => {
                    tracing::debug!(journal_id = %journal.id, %error, "file waits for a recycle bin");
                    true
                }
                Err(error) => {
                    tracing::warn!(journal_id = %journal.id, %error, "publish cleanup failed; left pending");
                    true
                }
            };
            let cleaned = durable(self.db, "publish.journal_cleaned", |tx| {
                let writer = JournalWriter::new(tx);
                let cleaned = !failed
                    && writer.transition(&journal.id, journal.state, JournalState::Cleaned)?;
                if !cleaned
                    && journal.state != JournalState::CleanupPending
                    && !writer.transition(
                        &journal.id,
                        journal.state,
                        JournalState::CleanupPending,
                    )?
                {
                    tracing::warn!(journal_id = %journal.id, "cleanup-pending not recorded: state moved");
                }
                Ok(cleaned)
            })?;
            if !cleaned {
                pending = true;
            } else if !cleaned_any {
                cleaned_any = true;
                self.crash(CrashPoint::DuringCleanup)?;
            }
        }
        // Sync each surviving parent directory where an old source was unlinked,
        // deduplicated across the bundle.
        let mut dirs_to_sync: BTreeSet<PathBuf> = BTreeSet::new();
        for (root_dir, mut dir) in unlinked_source_parents {
            while dir != root_dir && dir.starts_with(&root_dir) && !dir.exists() {
                let Some(parent) = dir.parent() else {
                    break;
                };
                dir = parent.to_path_buf();
            }
            if dir.exists() {
                dirs_to_sync.insert(dir);
            }
        }
        for dir in dirs_to_sync {
            if let Err(error) = crate::publish::journal::fsync_dir(&dir) {
                tracing::warn!(dir = %dir.display(), %error, "directory sync failed");
            }
        }
        Ok(pending)
    }

    /// Remove one committed row's verified source or backup, or send the
    /// file it replaced or removed to its recycle bin. Unknown files are
    /// never deleted; a file that is already gone counts as done.
    fn cleanup_row(
        &self,
        journal: &FileJournal,
        plan: Option<&PlanBundle>,
        bundle_dests: &[(String, paths::CollisionKey)],
        unlinked_source_parents: &mut BTreeSet<(PathBuf, PathBuf)>,
    ) -> Result<(), PublishError> {
        let sandbox = self.sandbox;
        match journal.kind {
            JournalKind::DirRename => return Ok(()),
            JournalKind::Delete => {
                let aside = Path::new(&journal.staged);
                sandbox.ensure_under_roots(aside)?;
                return crate::publish::generated::discard(aside, &journal.staged_sha256);
            }
            // A removed file goes to its bin, never away.
            JournalKind::Remove => {
                let replaced = journal.replaces.as_ref().ok_or_else(|| {
                    PublishError::Journal(format!("journal {} has no bin entry", journal.id).into())
                })?;
                let moved = crate::publish::bin::recycle_replaced(
                    self.db,
                    sandbox,
                    journal,
                    replaced,
                    Path::new(&journal.staged),
                    self.bin_seams,
                    self.clock,
                    removal_stat(plan, journal),
                )?;
                // A put-back from the hidden name took the file home.
                if !moved && !crate::publish::put_back::taken_back(self.db, &journal.bundle_id) {
                    tracing::warn!(journal_id = %journal.id, "the file to recycle is gone; nothing was moved");
                }
                // The folders the removal emptied go with it, once the
                // last of its files left.
                if let Ok(home) = sandbox.resolve_removal(&journal.dest_root, &journal.dest_rel) {
                    crate::publish::publisher::prune_removed_parents(
                        sandbox,
                        &journal.dest_root,
                        &home,
                    );
                }
                return Ok(());
            }
            JournalKind::PutBack => {
                let item = plan
                    .and_then(|plan| plan.put_back.as_ref())
                    .and_then(|put_back| crate::publish::put_back::item_of(put_back, journal));
                return crate::publish::put_back::drop_copy(
                    self.db,
                    sandbox,
                    journal,
                    item,
                    self.temps.get(&journal.id).copied(),
                    self.now_ms,
                );
            }
            JournalKind::Audio
            | JournalKind::Sidecar
            | JournalKind::Artwork
            | JournalKind::Output
            | JournalKind::Add => {}
        }
        if let (Some(replaced), Some(backup_text)) =
            (journal.replaces.as_ref(), journal.backup.as_deref())
        {
            let moved = crate::publish::bin::recycle_replaced(
                self.db,
                sandbox,
                journal,
                replaced,
                Path::new(backup_text),
                self.bin_seams,
                self.clock,
                self.known.vouch(Path::new(backup_text), &replaced.sha256),
            )?;
            if !moved {
                tracing::warn!(journal_id = %journal.id, "the file to recycle is gone; nothing was moved");
            }
        } else if let Some(backup_text) = journal.backup.as_deref() {
            let backup = Path::new(backup_text);
            if !gone(backup)? {
                sandbox.ensure_under_roots(backup)?;
                let expected = journal.source_sha256.as_deref().unwrap_or_default();
                // A file is deleted for good only once it is read: an edit
                // that kept its size and modified time is not deleted.
                let held = paths::hash_regular_file(backup)?.sha256 == expected;
                if expected.is_empty() || held {
                    std::fs::remove_file(backup).map_err(PublishError::from)?;
                    if let Some(parent) = backup.parent()
                        && let Err(error) = crate::publish::journal::fsync_dir(parent)
                    {
                        tracing::warn!(dir = %parent.display(), %error, "directory sync failed");
                    }
                } else {
                    tracing::warn!(journal_id = %journal.id, "a backup with other bytes is kept");
                }
            }
        }
        if let Some(sb_text) = journal.source_backup.as_deref() {
            let sb = Path::new(sb_text);
            if !gone(sb)? {
                sandbox.ensure_under_roots(sb)?;
                let expected = journal.source_sha256.as_deref().unwrap_or_default();
                let held = paths::hash_regular_file(sb)?.sha256 == expected;
                if expected.is_empty() || held {
                    std::fs::remove_file(sb).map_err(PublishError::from)?;
                    if let Some(parent) = sb.parent()
                        && let Err(error) = crate::publish::journal::fsync_dir(parent)
                    {
                        tracing::warn!(dir = %parent.display(), %error, "directory sync failed");
                    }
                } else {
                    tracing::warn!(journal_id = %journal.id, "a swap source backup with other bytes is kept");
                }
            }
            if let Some((root, rel)) = journal.source.as_ref()
                && let Ok(source) = sandbox.resolve_no_symlink(root, rel)
            {
                if let (Ok(root_dir), Some(parent)) = (sandbox.root_dir(root), source.parent()) {
                    unlinked_source_parents.insert((root_dir.to_path_buf(), parent.to_path_buf()));
                }
                crate::publish::publisher::prune_empty_parents(sandbox, root, &source);
            }
        }
        // Never unlink `journal.source` when it was set aside to `source_backup`
        // OR when another sibling row in the same bundle committed onto
        // `journal.source` (protects identical-byte swaps from deleting the
        // sibling's live track while still allowing a row's own case-only
        // rename on a case-sensitive filesystem to unlink its old-case source).
        if journal.source_backup.is_none()
            && let Some((root, rel)) = journal.source.as_ref()
            && !bundle_dests.iter().any(|(other_id, key)| {
                other_id != &journal.id && *key == paths::collision_key(root, rel)
            })
        {
            let source = sandbox.resolve_no_symlink(root, rel)?;
            let dest = sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel)?;
            // After a case-only rename on a case-folding filesystem the old
            // name reaches the published file: never delete it.
            if source != dest
                && !paths::same_file(&source, &dest)
                && !gone(&source)?
                && FileStat::read(&source).is_ok()
            {
                let expected = journal.source_sha256.as_deref().unwrap_or_default();
                if expected.is_empty() || paths::holds(&source, expected) {
                    std::fs::remove_file(&source).map_err(PublishError::from)?;
                    if let (Ok(root_dir), Some(parent)) = (sandbox.root_dir(root), source.parent())
                    {
                        unlinked_source_parents
                            .insert((root_dir.to_path_buf(), parent.to_path_buf()));
                    }
                    crate::publish::publisher::prune_empty_parents(sandbox, root, &source);
                } else {
                    tracing::warn!(
                        journal_id = %journal.id,
                        source = %source.display(),
                        "old source modified externally; kept in place"
                    );
                }
            }
        }
        Ok(())
    }
}

/// Whether nothing is at `path`, its folder included.
fn gone(path: &Path) -> Result<bool, PublishError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Ok(true)
        }
        Err(error) => Err(PublishError::from(error)),
    }
}

/// Parent directory of a POSIX relative file path, returning `"."` for files
/// directly in the root.
fn parent_rel(rel_file: &str) -> &str {
    let trimmed = rel_file.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(idx) if idx > 0 => &trimmed[..idx],
        _ => ".",
    }
}

/// Insert `rel_dir` and every ancestor directory up to and including `"."`.
fn add_dir_and_ancestors(dirs: &mut BTreeSet<String>, rel_dir: &str) {
    let mut cur = rel_dir.trim_matches('/');
    while !cur.is_empty() && cur != "." {
        dirs.insert(cur.to_owned());
        match cur.rfind('/') {
            Some(idx) => cur = &cur[..idx],
            None => break,
        }
    }
    dirs.insert(".".to_owned());
}

/// Every library root named as a source or destination by `rows`.
pub(super) fn roots_of_rows(rows: &[FileJournal]) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    for journal in rows {
        roots.insert(journal.dest_root.clone());
        if let Some((root, _)) = &journal.source {
            roots.insert(root.clone());
        }
    }
    roots
}
