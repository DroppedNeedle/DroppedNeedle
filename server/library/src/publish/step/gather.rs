//! Filesystem evidence gathering, bundle advancement entry, and pre-commit unwind.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::publish::PublishError;
use crate::publish::journal::{FileJournal, JournalKind, JournalState};
use crate::publish::paths::{self, FileStat, Sandbox};
use crate::publish::planner::PlanBundle;
use crate::publish::publisher::{CrashPoint, probe_root};
use crate::publish::recovery::{
    compensate_bundle, flag_attention, placements_first, remove_folders,
};

use super::decide::{
    Backup, BundleStep, Dest, DirRenameEvidence, Gathered, GeneratedEvidence, PlaceEvidence,
    RemovalEvidence, RowEvidence, Temp, decide,
};
use super::execute::exact_dir_entries;
use super::{Advanced, Run, removal_stat};

impl Run<'_> {
    /// Take a bundle as far as its rows and files allow: resume it, unwind
    /// it, finish its cleanup, or flag it. `plan` is the bundle the rows
    /// were written for, when known.
    pub(in crate::publish) fn advance(
        &self,
        bundle_id: &str,
        plan: Option<&PlanBundle>,
    ) -> Result<Advanced, PublishError> {
        let journals = self.rows(bundle_id)?;
        // A bundle with no rows (a removal whose files are all gone, a
        // put-back whose files are all home) is not settled: it still has
        // its commit to make.
        if !journals.is_empty() && journals.iter().all(|journal| journal.state.is_terminal()) {
            // An unwind, or a flag for attention, that stopped before the
            // folders the bundle made were removed.
            return Ok(
                if crate::publish::folders::remove(self.db, self.sandbox, bundle_id)? {
                    Advanced::Noop
                } else {
                    Advanced::FoldersWait
                },
            );
        }
        if let Some(root) = unusable_root(self.sandbox, &journals) {
            return Ok(Advanced::Waiting(root));
        }
        let gathered = self.gather(&journals, plan)?;
        let step = decide(bundle_id, &journals, gathered, plan);
        if let BundleStep::Attention(reason) = step {
            // A folder unmounted while the rows were inspected reads as
            // odd evidence: wait for it rather than hand the bundle over.
            if let Some(root) = unusable_root(self.sandbox, &journals) {
                return Ok(Advanced::Waiting(root));
            }
            flag_attention(self.db, &journals)?;
            remove_folders(self.db, self.sandbox, bundle_id);
            return Ok(Advanced::Attention(reason));
        }
        // Whatever comes next may place a file: find out how each root the
        // bundle targets can do that, if nothing has yet.
        let mut probed: BTreeSet<&str> = BTreeSet::new();
        for journal in journals
            .iter()
            .filter(|journal| !journal.state.is_terminal())
        {
            if probed.insert(journal.dest_root.as_str()) {
                probe_root(self.sandbox, journal)?;
            }
            if let Some((source_root, _)) = journal.source.as_ref()
                && !matches!(journal.kind, JournalKind::Remove | JournalKind::PutBack)
                && probed.insert(source_root.as_str())
            {
                self.sandbox.probe_placement(source_root)?;
            }
        }
        match step {
            BundleStep::Attention(reason) => Ok(Advanced::Attention(reason)),
            BundleStep::Committed => self.committed(bundle_id, &journals, plan),
            BundleStep::Unwind(why, refused) => {
                tracing::warn!(bundle_id, why, "publish bundle unwinds");
                let kept = self.unwind(bundle_id)?;
                Ok(Advanced::Unwound { refused, kept })
            }
            BundleStep::Resume(steps) => {
                let Some(plan) = plan else {
                    return Err(PublishError::Journal(
                        format!("bundle {bundle_id} has no recorded plan").into(),
                    ));
                };
                self.resume(plan, &journals, steps)
            }
        }
    }

    /// Unwind a pre-commit bundle, then remove the folders it made. The
    /// reason a file was kept under a hidden name, if one was.
    pub(in crate::publish) fn unwind(
        &self,
        bundle_id: &str,
    ) -> Result<Option<String>, PublishError> {
        let journals = self.rows(bundle_id)?;
        let journals: Vec<FileJournal> = placements_first(&journals).into_iter().cloned().collect();
        let stop_after_first = self.hooks.crash == Some(CrashPoint::AfterFirstUnwind);
        let kept = compensate_bundle(
            self.db,
            self.sandbox,
            &journals,
            self.seams,
            stop_after_first,
        )?;
        self.crash(CrashPoint::AfterFirstUnwind)?;
        self.crash(CrashPoint::BeforeFolderRemoval)?;
        remove_folders(self.db, self.sandbox, bundle_id);
        Ok(kept)
    }

    /// Read what every row shows.
    fn gather(
        &self,
        journals: &[FileJournal],
        plan: Option<&PlanBundle>,
    ) -> Result<Gathered, PublishError> {
        let sandbox = self.sandbox;
        let is_settled = |journal: &FileJournal| {
            journal.state.is_terminal()
                || matches!(
                    journal.state,
                    JournalState::Committed | JournalState::CleanupPending
                )
        };
        // Inspect active DirRename rows shallowest-first BEFORE inspecting
        // child DirRename or Place rows. Whenever an ancestor DirRename is
        // parked mid-hop at `.dircase` (or already renamed / still at old
        // spelling), record its active prefix remap so nested DirRename and
        // Place paths resolve cleanly during gather.
        let mut dir_indices: Vec<(usize, usize)> = journals
            .iter()
            .enumerate()
            .filter(|(_, journal)| journal.kind == JournalKind::DirRename && !is_settled(journal))
            .map(|(idx, journal)| {
                let depth = journal
                    .source
                    .as_ref()
                    .map_or(0, |(_, rel)| rel.split('/').count());
                (depth, idx)
            })
            .collect();
        dir_indices.sort_unstable();
        let mut dir_remaps: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut dir_evidence: BTreeMap<usize, DirRenameEvidence> = BTreeMap::new();
        for (_, idx) in dir_indices {
            let ev = dir_rename_evidence(sandbox, &journals[idx], &mut dir_remaps);
            dir_evidence.insert(idx, ev);
        }
        // A file the bundle takes away (removal or deleted generated output)
        // that is still at its path, not yet set aside (or under both names, a
        // set-aside stopped between its link and its unlink): another row in
        // the bundle may be bound for that same path.
        let not_yet_removed: Vec<(&str, &str, &str)> = journals
            .iter()
            .filter(|journal| {
                matches!(journal.kind, JournalKind::Remove | JournalKind::Delete)
                    && journal.state == JournalState::Staged
                    && {
                        let staged = remap_path(Path::new(&journal.staged), &dir_remaps);
                        std::fs::symlink_metadata(&staged).is_err() || {
                            let resolved = if journal.kind == JournalKind::Remove {
                                sandbox.resolve_removal(&journal.dest_root, &journal.dest_rel)
                            } else {
                                sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel)
                            };
                            resolved.is_ok_and(|dest| {
                                let dest = remap_path(&dest, &dir_remaps);
                                paths::same_file(&staged, &dest)
                            })
                        }
                    }
            })
            .map(|journal| {
                (
                    journal.dest_root.as_str(),
                    journal.dest_rel.as_str(),
                    journal.staged_sha256.as_str(),
                )
            })
            .collect();
        // Sibling moving rows whose source file is still sitting at its source
        // path (not yet moved to `source_backup`). Another row in a swap or
        // shift chain may target that path.
        let sibling_sources: Vec<(&str, paths::CollisionKey, &str)> = journals
            .iter()
            .filter(|journal| {
                matches!(
                    journal.kind,
                    JournalKind::Audio | JournalKind::Sidecar | JournalKind::Artwork
                ) && (!is_settled(journal) || journal.state == JournalState::Compensated)
            })
            .filter_map(|journal| {
                let (sr, srel) = journal.source.as_ref()?;
                let src_key = paths::collision_key(sr, srel);
                if src_key == paths::collision_key(&journal.dest_root, &journal.dest_rel) {
                    return None;
                }
                let sha = journal.source_sha256.as_deref()?;
                let moved_to_backup = journal.source_backup.as_deref().is_some_and(|sb| {
                    let sb_path = remap_path(Path::new(sb), &dir_remaps);
                    std::fs::symlink_metadata(&sb_path).is_ok()
                        && sandbox.resolve_no_symlink(sr, srel).is_ok_and(|src| {
                            let src = remap_path(&src, &dir_remaps);
                            !paths::same_file(&src, &sb_path)
                        })
                });
                (!moved_to_backup).then_some((journal.id.as_str(), src_key, sha))
            })
            .collect();
        // Sibling placement rows targeting a destination in this bundle: after
        // Phase 0 sets aside a `JournalKind::Delete` generated file, Phase 2
        // may place a sibling's file onto that freed destination.
        let sibling_dests: Vec<(&str, paths::CollisionKey, &str)> = journals
            .iter()
            .filter(|journal| {
                matches!(
                    journal.kind,
                    JournalKind::Audio
                        | JournalKind::Sidecar
                        | JournalKind::Artwork
                        | JournalKind::Output
                        | JournalKind::Add
                        | JournalKind::PutBack
                ) && !is_settled(journal)
            })
            .map(|journal| {
                (
                    journal.id.as_str(),
                    paths::collision_key(&journal.dest_root, &journal.dest_rel),
                    journal.staged_sha256.as_str(),
                )
            })
            .collect();
        let mut rows = Vec::with_capacity(journals.len());
        for (idx, journal) in journals.iter().enumerate() {
            if is_settled(journal) {
                rows.push(RowEvidence::Settled);
                continue;
            }
            rows.push(match journal.kind {
                JournalKind::Remove => {
                    let known = self
                        .known_removals
                        .then(|| removal_stat(plan, journal))
                        .flatten();
                    RowEvidence::Removal(removal_evidence(sandbox, journal, known))
                }
                JournalKind::PutBack => RowEvidence::PutBack(crate::publish::put_back::evidence(
                    sandbox,
                    journal,
                    self.temps.get(&journal.id).copied(),
                )),
                JournalKind::Add => RowEvidence::Add(
                    crate::publish::add::evidence(sandbox, journal),
                    std::fs::symlink_metadata(&journal.staged).is_err(),
                ),
                JournalKind::DirRename => RowEvidence::DirRename(
                    dir_evidence
                        .remove(&idx)
                        .unwrap_or_else(|| DirRenameEvidence::Ambiguous("missing evidence".into())),
                ),
                JournalKind::Audio
                | JournalKind::Sidecar
                | JournalKind::Artwork
                | JournalKind::Output
                | JournalKind::Delete => self.place_evidence(
                    journal,
                    &not_yet_removed,
                    &sibling_sources,
                    &sibling_dests,
                    &dir_remaps,
                )?,
            });
        }
        Ok(Gathered {
            rows,
            put_back_refused: put_back_refused(sandbox, journals),
        })
    }

    fn place_evidence(
        &self,
        journal: &FileJournal,
        not_yet_removed: &[(&str, &str, &str)],
        sibling_sources: &[(&str, paths::CollisionKey, &str)],
        sibling_dests: &[(&str, paths::CollisionKey, &str)],
        dir_remaps: &[(PathBuf, PathBuf)],
    ) -> Result<RowEvidence, PublishError> {
        let sandbox = self.sandbox;
        let Ok(raw_dest) = sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel) else {
            return Ok(RowEvidence::Unsafe(format!(
                "journal {} destination unsafe",
                journal.id
            )));
        };
        sandbox.ensure_under_roots(&raw_dest).map_err(|_| {
            PublishError::Journal(format!("journal {} escapes sandbox", journal.id).into())
        })?;
        let dest = remap_path(&raw_dest, dir_remaps);
        let raw_staged = Path::new(&journal.staged);
        if sandbox.ensure_under_roots(raw_staged).is_err() {
            return Ok(RowEvidence::Unsafe(format!(
                "journal {} staged path escapes sandbox",
                journal.id
            )));
        }
        let staged = remap_path(raw_staged, dir_remaps);
        let holds = |path: &Path| self.known.holds(path, &journal.staged_sha256);
        if journal.kind == JournalKind::Delete {
            // A generated file being taken away: it is either still in
            // place or set aside, never both, and never anything else — except
            // when a sibling row in the same bundle has already placed its
            // staged bytes onto the destination freed by this delete.
            let in_place = holds(&dest);
            let aside = holds(&staged);
            let linked = in_place && paths::same_file(&staged, &dest);
            let dest_present_raw = std::fs::symlink_metadata(&dest).is_ok();
            let dest_key = paths::collision_key(&journal.dest_root, &journal.dest_rel);
            let dest_held_by_sibling = aside
                && !linked
                && dest_present_raw
                && self.known.hash(&dest).is_some_and(|sha| {
                    sibling_dests.iter().any(|(sib_id, sib_key, sib_sha)| {
                        *sib_id != journal.id && *sib_key == dest_key && *sib_sha == sha
                    })
                });
            return Ok(RowEvidence::Generated(GeneratedEvidence {
                in_place: in_place && !dest_held_by_sibling,
                aside,
                linked,
                dest_present: dest_present_raw && !dest_held_by_sibling,
                aside_present: std::fs::symlink_metadata(&staged).is_ok(),
            }));
        }
        let temp = match self.known.hash(&staged) {
            None => Temp::Missing,
            Some(sha) if sha != journal.staged_sha256 => Temp::Other,
            Some(_) if paths::same_file(&staged, &dest) => Temp::SameAsDest,
            Some(_) => Temp::Staged,
        };
        let dest_key = paths::collision_key(&journal.dest_root, &journal.dest_rel);
        let dest_state = match self.known.hash(&dest) {
            None => Dest::Free,
            Some(sha) => {
                // Check unmoved or already-restored sibling sources before
                // `StagedAlsoSource` / `Source` / `Other` so both identical-byte
                // swaps and distinct-byte mid-unwind crashes classify the
                // sibling's original file cleanly.
                let is_sibling_source = temp != Temp::SameAsDest
                    && sibling_sources.iter().any(|(sib_id, sib_key, sib_sha)| {
                        *sib_id != journal.id && *sib_key == dest_key && *sib_sha == sha
                    });
                let source = journal.source_sha256.as_deref() == Some(sha.as_str());
                if is_sibling_source {
                    Dest::SiblingSource
                } else if sha == journal.staged_sha256 && source {
                    Dest::StagedAlsoSource
                } else if sha == journal.staged_sha256 {
                    Dest::Staged
                } else if source {
                    Dest::Source
                } else if journal
                    .replaces
                    .as_ref()
                    .is_some_and(|replaced| replaced.sha256 == sha)
                {
                    Dest::Replaced
                } else if not_yet_removed.iter().any(|(root, rel, removed)| {
                    *root == journal.dest_root && *rel == journal.dest_rel && *removed == sha
                }) {
                    Dest::Removed
                } else {
                    Dest::Other
                }
            }
        };
        let backup = match journal.backup.as_deref().map(Path::new) {
            None => Backup::Fine,
            Some(backup) if sandbox.ensure_under_roots(backup).is_err() => Backup::Escapes,
            Some(backup) => {
                let backup = remap_path(backup, dir_remaps);
                match self.known.hash(&backup) {
                    Some(sha) => {
                        let expected = journal.backup_sha256().unwrap_or_default();
                        if !expected.is_empty() && sha != expected {
                            Backup::Changed
                        } else {
                            Backup::Fine
                        }
                    }
                    None => Backup::Fine,
                }
            }
        };
        let source_backup = match journal.source_backup.as_deref().map(Path::new) {
            None => Backup::Fine,
            Some(sb) if sandbox.ensure_under_roots(sb).is_err() => Backup::Escapes,
            Some(sb) => {
                let sb = remap_path(sb, dir_remaps);
                match self.known.hash(&sb) {
                    Some(sha) => {
                        let expected = journal.source_sha256.as_deref().unwrap_or_default();
                        if !expected.is_empty() && sha != expected {
                            Backup::Changed
                        } else {
                            Backup::Fine
                        }
                    }
                    None => Backup::Fine,
                }
            }
        };
        Ok(RowEvidence::Place(PlaceEvidence {
            temp,
            dest: dest_state,
            backup,
            source_backup,
            in_place: in_place(sandbox, journal, &dest, dir_remaps),
            unchanged_original: unchanged_original(sandbox, journal, &dest, dir_remaps),
            source_safe: journal
                .source
                .as_ref()
                .is_none_or(|(root, rel)| sandbox.resolve_no_symlink(root, rel).is_ok()),
        }))
    }
}

fn removal_evidence(
    sandbox: &Sandbox,
    journal: &FileJournal,
    known: Option<FileStat>,
) -> RemovalEvidence {
    let Ok(dest) = sandbox.resolve_removal(&journal.dest_root, &journal.dest_rel) else {
        return RemovalEvidence::Ambiguous(format!("journal {} destination unsafe", journal.id));
    };
    let aside = Path::new(&journal.staged);
    if sandbox.ensure_under_removal_roots(aside).is_err() {
        return RemovalEvidence::Ambiguous(format!(
            "journal {} staged path escapes sandbox",
            journal.id
        ));
    }
    let holds = |path: &Path| crate::publish::remove::holds(path, &journal.staged_sha256, known);
    if std::fs::symlink_metadata(aside).is_ok() {
        if paths::same_file(aside, &dest) {
            return RemovalEvidence::Unwind;
        }
        if holds(aside) {
            return RemovalEvidence::Resume;
        }
        return RemovalEvidence::Ambiguous(format!(
            "journal {} hidden copy is not the removed file",
            journal.id
        ));
    }
    // Only a row that never set its file aside may resume from it. A
    // published row with no hidden copy was put home by an unwind that
    // stopped before it recorded so.
    if journal.state == JournalState::Staged && holds(&dest) {
        RemovalEvidence::Resume
    } else {
        RemovalEvidence::Unwind
    }
}

/// Whether an earlier unwind found no safe way to put a file back: a
/// needs-attention row whose set-aside file is still under its hidden
/// name, with the bytes the journal recorded, while its own name is free.
/// That unwind moved nothing more, since each further row would lose its
/// placed copy and not get its original back, and recovery does not
/// either. A hidden file with other bytes was kept for that reason alone,
/// and the unwind went on past it.
fn put_back_refused(sandbox: &Sandbox, journals: &[FileJournal]) -> bool {
    let check_pair = |hidden: Option<&str>, sha256: Option<&str>, home: Result<PathBuf, _>| {
        let (Some(hidden), Ok(home)) = (hidden, home) else {
            return false;
        };
        let expected = sha256.unwrap_or_default();
        let intact = if expected.is_empty() {
            FileStat::read(Path::new(hidden)).is_ok()
        } else {
            paths::holds(Path::new(hidden), expected)
        };
        intact && std::fs::symlink_metadata(&home).is_err()
    };
    journals
        .iter()
        .filter(|journal| journal.state == JournalState::NeedsAttention)
        .any(|journal| {
            let primary = match journal.kind {
                JournalKind::DirRename => return false,
                JournalKind::Delete => check_pair(
                    Some(journal.staged.as_str()),
                    Some(journal.staged_sha256.as_str()),
                    sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel),
                ),
                JournalKind::Remove => check_pair(
                    Some(journal.staged.as_str()),
                    Some(journal.staged_sha256.as_str()),
                    sandbox.resolve_removal(&journal.dest_root, &journal.dest_rel),
                ),
                JournalKind::Audio
                | JournalKind::Sidecar
                | JournalKind::Artwork
                | JournalKind::Output
                | JournalKind::Add
                | JournalKind::PutBack => check_pair(
                    journal.backup.as_deref(),
                    journal.backup_sha256(),
                    paths::backup_home(
                        sandbox,
                        journal.source.as_ref(),
                        &journal.dest_root,
                        &journal.dest_rel,
                    ),
                ),
            };
            if primary {
                return true;
            }
            if let (Some(sb), Some((sr, srel))) =
                (journal.source_backup.as_deref(), journal.source.as_ref())
            {
                return check_pair(
                    Some(sb),
                    journal.source_sha256.as_deref(),
                    sandbox.resolve_no_symlink(sr, srel),
                );
            }
            false
        })
}

/// Remap `path` through active ancestor directory renames (ordered shallowest-first),
/// replacing a matching prefix with its current live path on disk.
fn remap_path(path: &Path, remaps: &[(PathBuf, PathBuf)]) -> PathBuf {
    let mut current = path.to_path_buf();
    for (from, to) in remaps {
        if let Ok(rest) = current.strip_prefix(from) {
            current = if rest.as_os_str().is_empty() {
                to.clone()
            } else {
                to.join(rest)
            };
        }
    }
    current
}

fn dir_rename_evidence(
    sandbox: &Sandbox,
    journal: &FileJournal,
    remaps: &mut Vec<(PathBuf, PathBuf)>,
) -> DirRenameEvidence {
    let Some((src_root, src_rel)) = journal.source.as_ref() else {
        return DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} has no source",
            journal.id
        ));
    };
    let (Ok(raw_old_abs), Ok(raw_new_abs)) = (
        sandbox.resolve_no_symlink(src_root, src_rel),
        sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel),
    ) else {
        return DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} path unsafe",
            journal.id
        ));
    };
    let raw_staged_abs = Path::new(&journal.staged);
    if sandbox.ensure_under_roots(raw_staged_abs).is_err() {
        return DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} temp escapes sandbox",
            journal.id
        ));
    }
    let old_abs = remap_path(&raw_old_abs, remaps);
    let new_abs = remap_path(&raw_new_abs, remaps);
    let staged_abs = remap_path(raw_staged_abs, remaps);
    let Some(parent) = old_abs.parent() else {
        return DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} has no parent",
            journal.id
        ));
    };
    let Ok((has_old, has_temp, has_new)) =
        exact_dir_entries(parent, &old_abs, &staged_abs, &new_abs)
    else {
        return DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} parent unreadable",
            journal.id
        ));
    };
    match (has_old, has_temp, has_new) {
        (true, false, false) => {
            remaps.push((new_abs, old_abs));
            if journal.state == JournalState::Staged {
                DirRenameEvidence::Ready
            } else {
                DirRenameEvidence::Unwind
            }
        }
        (false, true, false) => {
            remaps.push((old_abs, staged_abs.clone()));
            remaps.push((new_abs, staged_abs));
            if journal.state == JournalState::Staged {
                DirRenameEvidence::FinishHop2
            } else {
                DirRenameEvidence::Unwind
            }
        }
        (false, false, true) => {
            remaps.push((old_abs, new_abs));
            DirRenameEvidence::Done
        }
        _ => DirRenameEvidence::Ambiguous(format!(
            "dir_rename journal {} has unexpected directory entries",
            journal.id
        )),
    }
}

/// The first root a bundle's active rows name that the sandbox does not
/// hold for them, or whose folder is not there now (a share not yet
/// mounted, a link to nothing). A removal's row may name a remove-only
/// root.
fn unusable_root(sandbox: &Sandbox, journals: &[FileJournal]) -> Option<String> {
    journals
        .iter()
        .filter(|journal| !journal.state.is_terminal())
        .flat_map(|journal| {
            std::iter::once((journal.kind, journal.dest_root.as_str())).chain(
                journal
                    .source
                    .as_ref()
                    .map(|(root, _)| (journal.kind, root.as_str())),
            )
        })
        .find(|(kind, root)| {
            let dir = match kind {
                JournalKind::Remove | JournalKind::PutBack => sandbox.removal_root_dir(root),
                JournalKind::Audio
                | JournalKind::Sidecar
                | JournalKind::Artwork
                | JournalKind::Output
                | JournalKind::Add
                | JournalKind::Delete
                | JournalKind::DirRename => sandbox.root_dir(root),
            };
            dir.and_then(paths::ensure_library_dir).is_err()
        })
        .map(|(_, root)| root.to_owned())
}

/// Whether a row writes its file in place: its source is its destination,
/// or the destination reaches the source by case alone.
fn in_place(
    sandbox: &Sandbox,
    journal: &FileJournal,
    dest: &Path,
    dir_remaps: &[(PathBuf, PathBuf)],
) -> bool {
    journal.source.as_ref().is_some_and(|(root, rel)| {
        sandbox.resolve_no_symlink(root, rel).is_ok_and(|source| {
            let source = remap_path(&source, dir_remaps);
            source == dest || paths::same_file(&source, dest)
        }) || paths::case_alias(
            sandbox,
            (root, rel),
            (&journal.dest_root, &journal.dest_rel),
        )
    })
}

/// A row written in place with no tag change stages the original's own
/// bytes. Until the original is set aside, the file at the destination is
/// that original, not a second staged copy: its temp is still a file of its
/// own, and no backup holds the original yet (or only a link a stopped link
/// test left, which is the original itself).
fn unchanged_original(
    sandbox: &Sandbox,
    journal: &FileJournal,
    dest: &Path,
    dir_remaps: &[(PathBuf, PathBuf)],
) -> bool {
    let staged = remap_path(Path::new(&journal.staged), dir_remaps);
    matches!(journal.state, JournalState::Prepared | JournalState::Staged)
        && journal.source_sha256.as_deref() == Some(journal.staged_sha256.as_str())
        && std::fs::symlink_metadata(&staged).is_ok()
        && !paths::same_file(&staged, dest)
        && in_place(sandbox, journal, dest, dir_remaps)
        && journal.backup.as_deref().is_none_or(|backup| {
            let backup = remap_path(Path::new(backup), dir_remaps);
            std::fs::symlink_metadata(&backup).is_err() || paths::same_file(&backup, dest)
        })
}
