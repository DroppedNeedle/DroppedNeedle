//! Phased filesystem execution, directory renames, and catalog commit handoff.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::publish::PublishError;
use crate::publish::journal::{
    FileJournal, JournalKind, JournalState, JournalStore, JournalWriter, MgmtState,
};
use crate::publish::paths;
use crate::publish::place::{
    Original, PlaceError, SetAsideError, place_from_hidden, place_with, set_aside_with,
};
use crate::publish::planner::PlanBundle;
use crate::publish::publisher::{
    BundleCommit, CrashPoint, SidecarCommit, TrackCommit, commit_bundle, durable,
    enqueue_after_commit, locate, long_read, mark_missing, read_adopted,
    read_non_adopted_before_commit,
};
use crate::publish::recovery::{flag_attention, flag_rows, removals_first};

use super::cleanup::roots_of_rows;
use super::decide::RowStep;
use super::{AdoptionFrom, Advanced, Refused, Run, removal_stat};

impl Run<'_> {
    /// Finish every row in 4 phases:
    /// 0. Removals and generated-output deletes (`JournalKind::Remove`, `JournalKind::Delete`)
    /// 1. Swap/shift-chain source set-asides (`source -> source_backup`)
    /// 2. Placements (`Audio`, `Sidecar`, `Artwork`, `Output`, `PutBack`, `Add`)
    /// 3. Two-hop case-only directory renames (`JournalKind::DirRename`)
    ///
    /// Then commit and clean up. A refused row unwinds the bundle.
    pub(super) fn resume(
        &self,
        plan: &PlanBundle,
        journals: &[FileJournal],
        steps: Vec<RowStep>,
    ) -> Result<Advanced, PublishError> {
        let bundle_id = plan.id.as_str();
        // The commit's rows, from the journal and the plan, before any
        // file moves.
        let tracks = self.track_commits(plan, journals)?;
        let mut by_id: BTreeMap<&str, RowStep> = journals
            .iter()
            .map(|journal| journal.id.as_str())
            .zip(steps)
            .collect();
        let mut first = true;
        // Phase 0: Removals and deleted generated outputs.
        for journal in journals
            .iter()
            .filter(|journal| matches!(journal.kind, JournalKind::Remove | JournalKind::Delete))
        {
            let Some(step) = by_id.remove(journal.id.as_str()) else {
                continue;
            };
            if journal.state.is_terminal()
                || matches!(
                    journal.state,
                    JournalState::Committed | JournalState::CleanupPending
                )
            {
                continue;
            }
            if let Some(refused) = self.step(plan, journal, step)? {
                tracing::warn!(
                    bundle_id,
                    reason = refused.reason,
                    "publish bundle unwound after a refusal"
                );
                let kept = self.unwind(bundle_id)?;
                return Ok(Advanced::Unwound {
                    refused: Some(refused),
                    kept,
                });
            }
            if first {
                first = false;
                self.crash(CrashPoint::AfterFirstRename)?;
            }
        }
        // Phase 1: Swap / shift-chain source set-asides. Move any moving
        // row's source to `source_backup` when another sibling in this bundle
        // targets that source path, so Phase 2 placements stay 100% no-clobber.
        let targeted_dests: Vec<(&str, paths::CollisionKey)> = journals
            .iter()
            .filter(|journal| {
                !journal.state.is_terminal()
                    && !matches!(
                        journal.state,
                        JournalState::Committed | JournalState::CleanupPending
                    )
                    && matches!(
                        journal.kind,
                        JournalKind::Audio
                            | JournalKind::Sidecar
                            | JournalKind::Artwork
                            | JournalKind::Output
                            | JournalKind::PutBack
                            | JournalKind::Add
                    )
            })
            .map(|journal| {
                (
                    journal.id.as_str(),
                    paths::collision_key(&journal.dest_root, &journal.dest_rel),
                )
            })
            .collect();
        let swap_rows: Vec<&FileJournal> = journals
            .iter()
            .filter(|journal| {
                matches!(
                    journal.kind,
                    JournalKind::Audio | JournalKind::Sidecar | JournalKind::Artwork
                ) && journal.state == JournalState::Staged
                    && journal.source.as_ref().is_some_and(|(sr, srel)| {
                        let src_key = paths::collision_key(sr, srel);
                        src_key != paths::collision_key(&journal.dest_root, &journal.dest_rel)
                            && targeted_dests.iter().any(|(other_id, dest_key)| {
                                *other_id != journal.id && *dest_key == src_key
                            })
                    })
            })
            .collect();
        if !swap_rows.is_empty() {
            let mut first_swap = true;
            for journal in &swap_rows {
                if let Some(refused) = self.set_aside_swap_source(journal)? {
                    tracing::warn!(
                        bundle_id,
                        reason = refused.reason,
                        "publish bundle unwound after a swap source refusal"
                    );
                    let kept = self.unwind(bundle_id)?;
                    return Ok(Advanced::Unwound {
                        refused: Some(refused),
                        kept,
                    });
                }
                if first_swap {
                    first_swap = false;
                    self.crash(CrashPoint::AfterFirstSwapSetAside)?;
                }
            }
            self.crash(CrashPoint::AfterAllSwapSetAsides)?;
        }
        // Phase 2: Placements (everything except Remove, Delete, and DirRename).
        for journal in removals_first(journals) {
            if matches!(
                journal.kind,
                JournalKind::Remove | JournalKind::Delete | JournalKind::DirRename
            ) {
                continue;
            }
            let Some(step) = by_id.remove(journal.id.as_str()) else {
                continue;
            };
            if journal.state.is_terminal()
                || matches!(
                    journal.state,
                    JournalState::Committed | JournalState::CleanupPending
                )
            {
                continue;
            }
            if let Some(refused) = self.step(plan, journal, step)? {
                tracing::warn!(
                    bundle_id,
                    reason = refused.reason,
                    "publish bundle unwound after a refusal"
                );
                let kept = self.unwind(bundle_id)?;
                return Ok(Advanced::Unwound {
                    refused: Some(refused),
                    kept,
                });
            }
            if first {
                first = false;
                self.crash(CrashPoint::AfterFirstRename)?;
            }
        }
        // Phase 3: Two-hop case-only directory renames (deepest-child first).
        for journal in journals
            .iter()
            .filter(|journal| journal.kind == JournalKind::DirRename)
        {
            let Some(step) = by_id.remove(journal.id.as_str()) else {
                continue;
            };
            if journal.state.is_terminal()
                || matches!(
                    journal.state,
                    JournalState::Committed | JournalState::CleanupPending
                )
            {
                continue;
            }
            if let Some(refused) = self.step(plan, journal, step)? {
                tracing::warn!(
                    bundle_id,
                    reason = refused.reason,
                    "publish bundle unwound after a directory rename refusal"
                );
                let kept = self.unwind(bundle_id)?;
                return Ok(Advanced::Unwound {
                    refused: Some(refused),
                    kept,
                });
            }
        }
        self.crash(CrashPoint::BeforeCatalogCommit)?;
        if let Err(error) = self.commit(plan, tracks) {
            // Nothing committed. A database that refused the call would
            // refuse the unwind's rows too, so the bundle waits.
            if error.is_interrupted() {
                return Err(error);
            }
            if let Some(reason) = self.unwind(bundle_id)? {
                tracing::warn!(
                    bundle_id,
                    reason,
                    "publish bundle needs attention after its unwind"
                );
            }
            return Ok(Advanced::CommitRefused(error));
        }
        self.crash(CrashPoint::AfterCatalogCommit)?;
        // Committed: nothing below fails the publish. What is left is
        // pending, and recovery finishes it.
        let pending = match self.cleanup(bundle_id, Some(plan)) {
            Ok(pending) => pending,
            Err(error @ PublishError::InjectedCrash(_)) => return Err(error),
            Err(error) => {
                tracing::warn!(bundle_id, %error, "publish cleanup stopped; recovery finishes it");
                true
            }
        };
        let rescan_roots = if pending {
            self.rows(bundle_id)
                .map(|rows| roots_of_rows(&rows))
                .unwrap_or_else(|_| crate::wiring::bundle_roots(plan).into_iter().collect())
        } else {
            self.sync_watcher_after_cleanup(bundle_id, Some(plan))
        };
        Ok(Advanced::Committed {
            pending,
            rescan_roots,
        })
    }

    /// Run one row's step. `Some` when the row was refused.
    fn step(
        &self,
        plan: &PlanBundle,
        journal: &FileJournal,
        step: RowStep,
    ) -> Result<Option<Refused>, PublishError> {
        let (root, rel) = (journal.dest_root.as_str(), journal.dest_rel.as_str());
        match step {
            RowStep::Skip => return Ok(None),
            RowStep::RecordPlaced => {}
            RowStep::Place => {
                let dest = self.sandbox.resolve_no_symlink(root, rel)?;
                if let Some(refused) = self.place(journal, &dest)? {
                    return Ok(Some(refused));
                }
            }
            RowStep::SetAsideThenPlace => {
                let dest = self.sandbox.resolve_no_symlink(root, rel)?;
                if let Some(refused) = self.set_aside_original(journal, &dest)? {
                    return Ok(Some(refused));
                }
                if let Some(refused) = self.place(journal, &dest)? {
                    return Ok(Some(refused));
                }
            }
            RowStep::SetAsideRemoval => {
                let dest = self.sandbox.resolve_removal(root, rel)?;
                let aside = Path::new(&journal.staged);
                self.sandbox.ensure_under_removal_roots(aside)?;
                let known = self
                    .known_removals
                    .then(|| removal_stat(Some(plan), journal))
                    .flatten();
                let linked_earlier = plan.removal.as_ref().is_some_and(|removal| {
                    crate::publish::remove::linked_to_earlier(removal, journal)
                });
                let set_aside = crate::publish::remove::set_aside(
                    self.sandbox.placement_mode(root),
                    self.root_dev(root),
                    (root, rel),
                    &dest,
                    aside,
                    &journal.staged_sha256,
                    known,
                    linked_earlier,
                    self.seams,
                    self.hooks.before_set_aside,
                );
                if let Some(refused) = refusal(set_aside, || {
                    format!("journal {} could not set its file aside", journal.id)
                })? {
                    return Ok(Some(refused));
                }
            }
            RowStep::PlacePutBack => {
                let placed = crate::publish::put_back::place(
                    self.sandbox,
                    journal,
                    self.temps.get(&journal.id).copied(),
                    self.seams,
                    self.hooks.before_place,
                );
                if let Some(refused) = refusal(placed, || {
                    format!("journal {} could not put its file back", journal.id)
                })? {
                    return Ok(Some(refused));
                }
            }
            RowStep::SetAsideGenerated => {
                let dest = self.sandbox.resolve_no_symlink(root, rel)?;
                self.sandbox.ensure_under_roots(&dest)?;
                let aside = Path::new(&journal.staged);
                self.sandbox.ensure_under_roots(aside)?;
                let set_aside = crate::publish::generated::set_aside(
                    self.sandbox.placement_mode(root),
                    self.root_dev(root),
                    (root, rel),
                    &dest,
                    aside,
                    &journal.staged_sha256,
                    self.seams,
                );
                if let Some(refused) = refusal(set_aside, || {
                    format!(
                        "journal {} could not set its generated file aside",
                        journal.id
                    )
                })? {
                    return Ok(Some(refused));
                }
            }
            RowStep::RenameDir => {
                if let Some(refused) = self.rename_dir_two_hop(journal)? {
                    return Ok(Some(refused));
                }
            }
            RowStep::Unwind | RowStep::Refuse(_) | RowStep::Attention(_) => {
                return Err(PublishError::Journal(
                    format!("journal {} has no step to finish it", journal.id).into(),
                ));
            }
        }
        durable(self.db, "publish.journal_published", |tx| {
            JournalWriter::new(tx).advance(&journal.id, journal.state, JournalState::Published)
        })?;
        Ok(None)
    }

    /// Set the file at a row's destination aside under its backup name,
    /// journaled first. A name an earlier attempt journaled is kept: a link
    /// an interrupted put-back left there is then found and removed.
    fn set_aside_original(
        &self,
        journal: &FileJournal,
        dest: &Path,
    ) -> Result<Option<Refused>, PublishError> {
        let (root, rel) = (journal.dest_root.as_str(), journal.dest_rel.as_str());
        let backup = match &journal.backup {
            Some(journaled) => PathBuf::from(journaled),
            None => self.sandbox.backup_path_for(dest, &journal.id)?,
        };
        self.sandbox.ensure_under_roots(&backup)?;
        let backup_text = backup.to_string_lossy();
        durable(self.db, "publish.journal_backup", |tx| {
            JournalWriter::new(tx).set_backup(&journal.id, &backup_text)
        })?;
        self.crash(CrashPoint::AfterBackupJournaled)?;
        let home = paths::backup_home(self.sandbox, journal.source.as_ref(), root, rel)?;
        let original = Original {
            visible: dest,
            hidden: &backup,
            home: &home,
            sha256: journal.backup_sha256(),
            root_dev: self.root_dev(root),
            known: journal
                .backup_sha256()
                .and_then(|sha256| self.known.vouch(dest, sha256)),
        };
        let mode = self.sandbox.placement_mode(root);
        match set_aside_with(mode, original, self.seams, self.hooks.before_set_aside) {
            Ok(()) => Ok(None),
            Err(SetAsideError::Io(error)) => Err(PublishError::from(error)),
            Err(error) => Ok(Some(Refused {
                reason: format!(
                    "journal {} could not set its original aside: {error}",
                    journal.id
                ),
                error: error.into_publish(root, rel),
            })),
        }
    }

    /// Phase 1 swap/shift-chain set-aside: durably record `source_backup`
    /// beside `source` and move `source -> source_backup` before any sibling
    /// places onto `source`.
    fn set_aside_swap_source(
        &self,
        journal: &FileJournal,
    ) -> Result<Option<Refused>, PublishError> {
        let Some((src_root, src_rel)) = journal.source.as_ref() else {
            return Ok(None);
        };
        let source = self.sandbox.resolve_no_symlink(src_root, src_rel)?;
        let backup = match &journal.source_backup {
            Some(journaled) => PathBuf::from(journaled),
            None => self.sandbox.swap_backup_path_for(&source, &journal.id)?,
        };
        self.sandbox.ensure_under_roots(&backup)?;
        if journal.source_backup.is_none() {
            let backup_text = backup.to_string_lossy();
            durable(self.db, "publish.journal_source_backup", |tx| {
                JournalWriter::new(tx).set_source_backup(&journal.id, &backup_text)
            })?;
            self.crash(CrashPoint::AfterSwapBackupJournaled)?;
        }
        // Idempotent on recovery: if `source` is already gone and `backup`
        // holds the source bytes, nothing left to move.
        if std::fs::symlink_metadata(&source).is_err() {
            return Ok(None);
        }
        if std::fs::symlink_metadata(&backup).is_ok() && !paths::same_file(&source, &backup) {
            return Ok(None);
        }
        let original = Original {
            visible: &source,
            hidden: &backup,
            home: &source,
            sha256: journal.source_sha256.as_deref(),
            root_dev: self.root_dev(src_root),
            known: journal
                .source_sha256
                .as_deref()
                .and_then(|sha256| self.known.vouch(&source, sha256)),
        };
        let mode = self.sandbox.placement_mode(src_root);
        match set_aside_with(mode, original, self.seams, self.hooks.before_set_aside) {
            Ok(()) => Ok(None),
            Err(SetAsideError::Io(error)) => Err(PublishError::from(error)),
            Err(error) => Ok(Some(Refused {
                reason: format!(
                    "journal {} could not set its swap source aside: {error}",
                    journal.id
                ),
                error: error.into_publish(src_root, src_rel),
            })),
        }
    }

    /// Execute two-hop case-only directory rename (`old -> temp -> new`),
    /// inspecting exact `read_dir` names so recovery after Hop 1 finishes
    /// Hop 2 cleanly on both case-insensitive and case-sensitive filesystems.
    fn rename_dir_two_hop(&self, journal: &FileJournal) -> Result<Option<Refused>, PublishError> {
        let Some((src_root, src_rel)) = journal.source.as_ref() else {
            return Err(PublishError::Journal(
                format!("dir_rename journal {} has no source", journal.id).into(),
            ));
        };
        let old_abs = self.sandbox.resolve_no_symlink(src_root, src_rel)?;
        let new_abs = self
            .sandbox
            .resolve_no_symlink(&journal.dest_root, &journal.dest_rel)?;
        let staged_abs = Path::new(&journal.staged);
        self.sandbox.ensure_under_roots(staged_abs)?;
        let Some(parent) = old_abs.parent() else {
            return Err(PublishError::UnsafePath("dir_rename has no parent".into()));
        };
        let (has_old, has_temp, has_new) =
            exact_dir_entries(parent, &old_abs, staged_abs, &new_abs)?;
        if has_old && !has_temp && !has_new {
            if let Err(error) = crate::publish::place::rename_dir_noreplace(&old_abs, staged_abs) {
                if error.raw_os_error() == Some(libc::EEXIST) {
                    return Ok(Some(Refused {
                        reason: format!("journal {} temp dir name is taken", journal.id),
                        error: PublishError::Collision(
                            format!("dir rename temp collision: {}", journal.dest_rel).into(),
                        )
                        .file(&journal.dest_root, &journal.dest_rel),
                    }));
                }
                return Err(PublishError::from(error));
            }
            if let Err(error) = crate::publish::journal::fsync_dir(parent) {
                tracing::warn!(dir = %parent.display(), %error, "directory sync failed");
            }
            self.crash(CrashPoint::AfterDirRenameHop1)?;
        }
        let (_, has_temp_now, has_new_now) =
            exact_dir_entries(parent, &old_abs, staged_abs, &new_abs)?;
        if has_temp_now && !has_new_now {
            if let Err(error) = crate::publish::place::rename_dir_noreplace(staged_abs, &new_abs) {
                if error.raw_os_error() == Some(libc::EEXIST) {
                    return Ok(Some(Refused {
                        reason: format!("journal {} destination dir name is taken", journal.id),
                        error: PublishError::Collision(
                            format!("dir rename dest collision: {}", journal.dest_rel).into(),
                        )
                        .file(&journal.dest_root, &journal.dest_rel),
                    }));
                }
                return Err(PublishError::from(error));
            }
            if let Err(error) = crate::publish::journal::fsync_dir(parent) {
                tracing::warn!(dir = %parent.display(), %error, "directory sync failed");
            }
        }
        Ok(None)
    }

    /// Place a row's staged temp on its destination. The placing call
    /// itself refuses a name that is taken by then.
    fn place(&self, journal: &FileJournal, dest: &Path) -> Result<Option<Refused>, PublishError> {
        let (root, rel) = (journal.dest_root.as_str(), journal.dest_rel.as_str());
        if let Some(hook) = self.hooks.before_place {
            hook(dest);
        }
        if let Some((deadline, cancelled)) = self.hooks.add_budget
            && (cancelled.load(Ordering::SeqCst) || Instant::now() >= *deadline)
        {
            return Err(PublishError::TimedOut(
                "the file was not placed in time and was not added".into(),
            ));
        }
        let mode = crate::publish::add::mode_for(self.sandbox, journal);
        match place_with(mode, Path::new(&journal.staged), dest, self.seams) {
            Ok(_) => Ok(None),
            Err(PlaceError::Collision) => Ok(Some(Refused {
                reason: format!(
                    "another file holds the destination of journal {}",
                    journal.id
                ),
                error: PlaceError::Collision.into_publish(root, rel),
            })),
            Err(error @ (PlaceError::Unavailable(_) | PlaceError::CrossDevice)) => {
                Ok(Some(Refused {
                    reason: format!(
                        "journal {} has no safe way onto its destination",
                        journal.id
                    ),
                    error: error.into_publish(root, rel),
                }))
            }
            Err(error) => Err(error.into_publish(root, rel)),
        }
    }

    /// The catalog commit's track rows, from the journal rows and the plan.
    fn track_commits(
        &self,
        plan: &PlanBundle,
        journals: &[FileJournal],
    ) -> Result<Vec<TrackCommit>, PublishError> {
        let bundle_id = plan.id.as_str();
        let mut tracks = Vec::new();
        for journal in journals {
            let (Some(track_id), Some(mgmt)) = (journal.track_id.as_deref(), journal.commit_as)
            else {
                continue;
            };
            let item = plan.items.iter().find(|item| item.track_id == track_id);
            let adopted = mgmt == MgmtState::Imported;
            let dest = self
                .sandbox
                .resolve_no_symlink(&journal.dest_root, &journal.dest_rel)?;
            let adopt = match (adopted, self.adoption) {
                (false, AdoptionFrom::Plan | AdoptionFrom::Provenance) => None,
                (true, AdoptionFrom::Plan) => item.and_then(|item| item.adopt.clone()),
                (true, AdoptionFrom::Provenance) => {
                    let provenance = journal
                        .source
                        .as_ref()
                        .and_then(|(root, rel)| self.sandbox.resolve_no_symlink(root, rel).ok())
                        .map(|staged| {
                            crate::import::recovered_provenance(&staged, bundle_id, track_id)
                        })
                        .unwrap_or_default();
                    Some(crate::publish::planner::Adoption::recovered(
                        item.and_then(|item| item.adopt.as_ref()),
                        provenance.task_id,
                        provenance.source_path,
                        provenance.ingest_source,
                        provenance.join,
                        provenance.track,
                        provenance.set_aside,
                    ))
                }
            };
            tracks.push(TrackCommit {
                track_id: track_id.to_string(),
                root_id: journal.dest_root.clone(),
                rel_path: journal.dest_rel.clone(),
                file_path: dest.to_string_lossy().into_owned(),
                fingerprint: journal.staged_sha256.clone(),
                source: journal.source.clone(),
                source_sha256: journal.source_sha256.clone(),
                mgmt_state: mgmt,
                adopt,
                replaces: journal.replaces.as_ref().and_then(|replaced| {
                    replaced
                        .track_id
                        .clone()
                        .map(|track| (track, replaced.recycle_to.clone()))
                }),
                indexed: None,
                placed_stat: None,
                placed_file_stat: None,
                sync_stat: false,
                source_fresh: item
                    .is_some_and(crate::publish::planner::PlanItem::source_stat_matches_scanned),
                refreshed_meta: None,
                sealed: item.and_then(|item| item.commit_seal()),
                identity: item.filter(|_| adopted).map(|item| item.identity.clone()),
            });
        }
        Ok(tracks)
    }

    /// The catalog commit, checked against the plan's seals, and every row
    /// `published -> committed`, in one durable transaction. Adopted files,
    /// `lstat` metadata, and recovered tag metadata are collected before the
    /// transaction opens so `WriteLane` never waits on filesystem I/O.
    fn commit(&self, plan: &PlanBundle, mut tracks: Vec<TrackCommit>) -> Result<(), PublishError> {
        read_adopted(&mut tracks, self.clock)?;
        read_non_adopted_before_commit(&mut tracks, plan.from_match, self.staged_meta);
        let put_back = plan
            .put_back
            .as_ref()
            .map(|put_back| {
                crate::publish::put_back::read_placed(self.sandbox, put_back, self.clock)
            })
            .transpose()?;
        let sidecars: Vec<SidecarCommit> = plan
            .items
            .iter()
            .filter(|item| item.adopt.is_none())
            .flat_map(|item| {
                item.sidecars.iter().map(|sidecar| SidecarCommit {
                    track_id: item.track_id.clone(),
                    source_root: sidecar.source_root.clone(),
                    source_rel: sidecar.source_rel.clone(),
                    dest_root: sidecar.dest_root.clone(),
                    dest_rel: sidecar.dest_rel.clone(),
                    original_sha256: sidecar.fingerprint.sha256.clone(),
                    original_size_bytes: sidecar.fingerprint.size,
                    rewritten: sidecar.rewritten.is_some(),
                })
            })
            .collect();
        let commit = BundleCommit {
            bundle_id: plan.id.clone(),
            tracks,
            removal: plan.removal.clone(),
            put_back,
            sidecars,
            from_match: plan.from_match,
            commit_as_undone: plan.commit_as_undone,
        };
        durable(self.db, "publish.bundle_commit", |tx| {
            commit_bundle(tx, &commit, self.clock, self.track_retargeter)?;
            enqueue_after_commit(tx, self.jobs, &commit, self.clock)?;
            let journals = JournalStore::new(tx).bundle(&commit.bundle_id)?;
            for journal in &journals {
                if journal.state != JournalState::Published {
                    return Err(PublishError::Journal(
                        format!(
                            "journal {} is {} at commit",
                            journal.id,
                            journal.state.as_str()
                        )
                        .into(),
                    ));
                }
            }
            JournalWriter::new(tx).advance_bundle(
                &commit.bundle_id,
                JournalState::Published,
                JournalState::Committed,
                journals.len(),
            )?;
            Ok(())
        })
    }

    /// A bundle found committed: never roll back. Verify the catalog still
    /// names each journaled destination with matching bytes, restore an
    /// exact remaining staged copy when the destination went missing, and
    /// retry cleanup. The staged copy only ever goes onto a free name: a
    /// destination holding anything else keeps it, and the staged copy
    /// stays beside it as evidence.
    pub(super) fn committed(
        &self,
        bundle_id: &str,
        journals: &[FileJournal],
        plan: Option<&PlanBundle>,
    ) -> Result<Advanced, PublishError> {
        let (db, sandbox) = (self.db, self.sandbox);
        for journal in journals {
            if journal.state.is_terminal() {
                continue;
            }
            if matches!(journal.state, JournalState::Prepared | JournalState::Staged) {
                flag_attention(db, journals)?;
                return Ok(Advanced::Attention(format!(
                    "bundle {bundle_id} has mixed commit states"
                )));
            }
            if journal.state == JournalState::Published {
                flag_attention(db, journals)?;
                return Ok(Advanced::Attention(format!(
                    "bundle {bundle_id} disagrees with its catalog commit"
                )));
            }
            match journal.kind {
                // Its destination is meant to be gone: cleanup deletes the
                // set-aside copy of a generated file, and moves a removed
                // file's copy to its bin. Neither ever goes back.
                JournalKind::Delete | JournalKind::Remove => continue,
                // The file put back must be home; its copy is kept until it
                // is.
                JournalKind::PutBack => {
                    let home = sandbox.resolve_removal(&journal.dest_root, &journal.dest_rel)?;
                    if crate::publish::remove::holds(&home, &journal.staged_sha256, None) {
                        continue;
                    }
                    let staged = Path::new(&journal.staged);
                    let free = matches!(
                        std::fs::symlink_metadata(&home),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound
                    );
                    if free
                        && sandbox.ensure_under_removal_roots(staged).is_ok()
                        && crate::publish::remove::holds(staged, &journal.staged_sha256, None)
                        && place_from_hidden(
                            sandbox.placement_mode(&journal.dest_root),
                            staged,
                            &home,
                        )
                        .is_ok()
                    {
                        continue;
                    }
                    durable(db, "publish.recover_put_back_lost", |tx| {
                        if let Some(track_id) = journal.track_id.as_deref() {
                            mark_missing(tx, track_id, self.clock)?;
                        }
                        flag_rows(tx, journals)
                    })?;
                    return Ok(Advanced::Attention(format!(
                        "the file put back by journal {} is not home",
                        journal.id
                    )));
                }
                JournalKind::DirRename => {
                    if let Some((src_root, src_rel)) = journal.source.as_ref()
                        && let (Ok(old_abs), Ok(new_abs)) = (
                            sandbox.resolve_no_symlink(src_root, src_rel),
                            sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel),
                        )
                        && let Some(parent) = old_abs.parent()
                    {
                        let staged_abs = Path::new(&journal.staged);
                        if let Ok((has_old, has_temp, has_new)) =
                            exact_dir_entries(parent, &old_abs, staged_abs, &new_abs)
                        {
                            if has_new {
                                continue;
                            }
                            if has_temp
                                && !has_old
                                && sandbox.ensure_under_roots(staged_abs).is_ok()
                                && crate::publish::place::rename_dir_noreplace(staged_abs, &new_abs)
                                    .is_ok()
                            {
                                let _ = crate::publish::journal::fsync_dir(parent);
                                continue;
                            }
                        }
                    }
                    flag_attention(db, journals)?;
                    return Ok(Advanced::Attention(format!(
                        "committed directory rename missing for journal {}",
                        journal.id
                    )));
                }
                JournalKind::Audio
                | JournalKind::Sidecar
                | JournalKind::Artwork
                | JournalKind::Output
                | JournalKind::Add => {}
            }
            let dest = sandbox.resolve_no_symlink(&journal.dest_root, &journal.dest_rel)?;
            let staged = Path::new(&journal.staged);
            let holds = |path: &Path| self.known.holds(path, &journal.staged_sha256);
            let staged_holds = sandbox.ensure_under_roots(staged).is_ok() && holds(staged);
            let mode = crate::publish::add::mode_for(sandbox, journal);
            let dest_free = matches!(
                std::fs::symlink_metadata(&dest),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
            if holds(&dest) {
                // Still under its hidden name too, as the same file: a
                // placement that linked and stopped. The hidden name goes.
                if staged_holds && paths::same_file(staged, &dest) {
                    place_from_hidden(mode, staged, &dest).map_err(|error| {
                        error.into_publish(&journal.dest_root, &journal.dest_rel)
                    })?;
                }
            } else if !staged_holds {
                durable(db, "publish.recover_output_lost", |tx| {
                    if let Some(track_id) = journal.track_id.as_deref() {
                        mark_missing(tx, track_id, self.clock)?;
                    }
                    flag_rows(tx, journals)
                })?;
                return Ok(Advanced::Attention(format!(
                    "committed output missing for journal {}",
                    journal.id
                )));
            } else if !dest_free {
                flag_attention(db, journals)?;
                return Ok(Advanced::Attention(format!(
                    "another file holds the committed destination of journal {}",
                    journal.id
                )));
            } else {
                match place_from_hidden(mode, staged, &dest) {
                    Ok(_) => {}
                    Err(
                        PlaceError::Collision
                        | PlaceError::Unavailable(_)
                        | PlaceError::CrossDevice,
                    ) => {
                        flag_attention(db, journals)?;
                        return Ok(Advanced::Attention(format!(
                            "committed output for journal {} could not be restored without \
                             risking an overwrite",
                            journal.id
                        )));
                    }
                    Err(error) => {
                        return Err(error.into_publish(&journal.dest_root, &journal.dest_rel));
                    }
                }
            }
            if let Some(track_id) = journal.track_id.as_deref() {
                match long_read(db, "publish.locate", |conn| locate(conn, track_id))? {
                    Some(located) => {
                        if located.root_id != journal.dest_root
                            || located.rel_path != journal.dest_rel
                            || located.published_sha256 != journal.staged_sha256
                        {
                            flag_attention(db, journals)?;
                            return Ok(Advanced::Attention(format!(
                                "catalog disagrees with journal {}",
                                journal.id
                            )));
                        }
                    }
                    None => {
                        flag_attention(db, journals)?;
                        return Ok(Advanced::Attention(format!(
                            "catalog lost track {track_id}"
                        )));
                    }
                }
            }
        }
        let pending = self.cleanup(bundle_id, plan)?;
        if pending {
            Ok(Advanced::CleanupPending)
        } else {
            let rescan_roots = self.sync_watcher_after_cleanup(bundle_id, plan);
            Ok(Advanced::CleanupFinished { rescan_roots })
        }
    }
}

/// A step's error as a refusal (the file was not touched), or the error
/// to stop on.
fn refusal(
    result: Result<(), PublishError>,
    what: impl FnOnce() -> String,
) -> Result<Option<Refused>, PublishError> {
    match result {
        Ok(()) => Ok(None),
        Err(
            error @ (PublishError::NotLinkable(_)
            | PublishError::NoSafePlacement(_)
            | PublishError::Collision(_)
            | PublishError::Validation(_)),
        ) => Ok(Some(Refused {
            reason: format!("{}: {error}", what()),
            error,
        })),
        Err(error) => Err(error),
    }
}

/// Inspect exact entry names inside `parent` (`read_dir`) for `old`, `temp`,
/// and `new`, immune to case-insensitive `exists()` aliasing.
pub(in crate::publish) fn exact_dir_entries(
    parent: &Path,
    old_abs: &Path,
    staged_abs: &Path,
    new_abs: &Path,
) -> Result<(bool, bool, bool), PublishError> {
    let old_name = old_abs.file_name();
    let temp_name = staged_abs.file_name();
    let new_name = new_abs.file_name();
    let (mut has_old, mut has_temp, mut has_new) = (false, false, false);
    for entry in std::fs::read_dir(parent).map_err(PublishError::from)? {
        let entry = entry.map_err(PublishError::from)?;
        let name = entry.file_name();
        if Some(name.as_os_str()) == old_name {
            has_old = true;
        }
        if Some(name.as_os_str()) == temp_name {
            has_temp = true;
        }
        if Some(name.as_os_str()) == new_name {
            has_new = true;
        }
    }
    Ok((has_old, has_temp, has_new))
}
