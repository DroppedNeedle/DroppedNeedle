//! Direct publish mutations over [`Publishing`].
//!
//! Handles publish settlement, placement probes, recycle-bin removals and
//! put-backs, job-planned album publishes, and internal restoration publishes.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{
    AppliedBundle, AppliedFile, PINNED_REVISION, PREVIEW_TTL_DAYS, PlacementCheck, Publishing,
    SealPins, bundle_needs_rescan, bundle_needs_sweep, policy_revision_u64, publish_error,
    switched_off,
};
use crate::adapters::FsSpaceProbe;
use crate::management::models::JobMode;
use crate::publish::journal::JournalStore;
use crate::publish::planner::{
    CollisionGate, DiskPreflight, PlanBundle, PlanItem, SealRecheck, SealedPreview,
};
use crate::publish::snapshots::sha256_hex;
use crate::publish::tags_seam::TagDocument;
use crate::publish::{PublishError, Sandbox};
use crate::service::ServiceError;
use crate::tags::TrackFile;

/// How a removal takes the publish lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemovalEntry {
    /// A person is waiting: a lock another write holds answers busy at
    /// once.
    Now,
    /// Background work: it waits its turn, as other background publishes
    /// do, so busy never fails it.
    Wait,
}

/// What a removal took out of the library.
#[derive(Debug, Clone, Default)]
pub(crate) struct RemovalDone {
    pub track_ids: Vec<String>,
    /// Each file as (where it was, where it is now): its bin entry, or its
    /// hidden name while its move into the bin waits.
    pub recycled: Vec<(PathBuf, PathBuf)>,
    /// The removal's id, when it wrote an undo record Put back names.
    pub removal_id: Option<String>,
}

impl Publishing {
    /// Run publish recovery now: reopen (and reconcile) when the roots
    /// changed, and retry any held bundle, so a bundle a crash left half
    /// way is finished or unwound before anyone asks how it ended.
    /// Blocking.
    pub(crate) fn settle_publishes(&self) -> Result<(), PublishError> {
        let mut opened = self.core.write_open_live_publish()?;
        if !opened.reopened && opened.guard.has_held()? {
            opened.guard.retry_held()?;
        }
        Ok(())
    }

    /// The sandbox over the usable roots, opening the publish cell when
    /// the root set changed. Blocking.
    pub(crate) fn publish_sandbox(&self) -> Result<Sandbox, PublishError> {
        let registry = self.core.live_registry();
        let cell = self.core.read_open_publish(&registry)?;
        Ok(cell.open_ref()?.sandbox.clone())
    }

    /// Probe one root now, under the session the saved library folders
    /// call for: a folder excluded or removed since the session opened is
    /// no longer in it and answers `None`, and nothing is written there.
    /// Waits for a write in flight. Blocking.
    pub(crate) fn check_placement(
        &self,
        root_id: &str,
    ) -> Result<Option<PlacementCheck>, PublishError> {
        // `write_open_live_publish` prepares lock-free and re-checks saved
        // settings under the write lock, so a probe waiting out a write still
        // runs against the folders saved when it gets its turn.
        let opened = self.core.write_open_live_publish()?;
        opened.guard.recheck_placement(root_id)
    }

    /// Take `targets` out of the library and their files to the recycle
    /// bin, as one removal bundle: planned, sealed and published under the
    /// publish lock. With [`RemovalEntry::Now`] a lock another write holds
    /// answers busy at once; with
    /// [`RemovalEntry::Wait`] the removal waits its turn. A removal whose
    /// commit landed answers what it removed even when a later step failed:
    /// recovery finishes it. `sidecars` go with the tracks, those still as
    /// they were read. `album_removed` queues the album's clean-up in the
    /// removal's commit, and the commit refuses once `guard` no longer
    /// holds. Blocking.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn publish_removal(
        &self,
        targets: &[crate::publish::remove::Target],
        sidecars: &[crate::publish::remove::SidecarTarget],
        reason_code: &str,
        actor: Option<&str>,
        undo: Option<crate::publish::planner::UndoRecord>,
        album_removed: Option<crate::publish::planner::AlbumRemoved>,
        guard: Option<crate::publish::remove::Guard>,
        refuse_if_others_have: Option<&str>,
        entry: RemovalEntry,
        caller_bundle_id: Option<&str>,
    ) -> Result<RemovalDone, crate::publish::remove::Refusal> {
        use crate::publish::JournalState;
        use crate::publish::remove::{self, Refusal};
        let (bundle, track_ids, policy_revision) = {
            let registry = self.core.live_registry();
            let cell = match entry {
                RemovalEntry::Wait => self.core.read_open_publish(&registry)?,
                RemovalEntry::Now => self
                    .core
                    .try_read_open_publish(&registry)?
                    .ok_or(Refusal::Busy)?,
            };
            if switched_off(&registry) {
                return Err(Refusal::LibraryOff);
            }
            let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
            let bundle_id = caller_bundle_id
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let mut removal = remove::plan(
                &self.db,
                &open.sandbox,
                &bundle_id,
                targets,
                sidecars,
                reason_code,
                actor,
                undo,
                self.core.clock.now_system(),
            )?;
            removal.album_removed = album_removed;
            removal.guard = guard;
            removal.refuse_if_others_have = refuse_if_others_have.map(str::to_owned);
            let track_ids: Vec<String> = removal
                .items
                .iter()
                .map(|item| item.track_id.clone())
                .collect();
            let policy_revision = policy_revision_u64(&registry);
            let bundle = PlanBundle {
                id: bundle_id,
                items: Vec::new(),
                profile_revision: PINNED_REVISION,
                naming_revision: PINNED_REVISION,
                policy_revision,
                put_back: None,
                added: None,
                removal: Some(removal),
                from_match: false,
                commit_as_undone: false,
            };
            (bundle, track_ids, policy_revision)
        };
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&bundle)
            .map_err(|_| Refusal::Busy)?;
        let registry = self.core.live_registry();
        let cell = match entry {
            RemovalEntry::Wait => self.core.read_open_publish(&registry)?,
            RemovalEntry::Now => self
                .core
                .try_read_open_publish(&registry)?
                .ok_or(Refusal::Busy)?,
        };
        if switched_off(&registry) {
            return Err(Refusal::LibraryOff);
        }
        let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = SealRecheck {
            fingerprints: BTreeMap::new(),
            identities: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            settings_revision: PINNED_REVISION,
            today_day: self.core.clock.today_day(),
            token_hash,
        };
        let published = open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None);
        let bundle_id = sealed.bundle.id.as_str();
        let rows = || {
            self.db.read_blocking("publish.removal_rows", |conn| {
                JournalStore::new(conn).bundle(bundle_id)
            })
        };
        if let Err(error) = published {
            let committed = self
                .core.held_bundles
                .committed(bundle_id)
                .unwrap_or_else(|read| {
                    tracing::warn!(%read, bundle_id, "could not tell whether a failed removal committed");
                    false
                });
            if !committed {
                let kept = rows().is_ok_and(|rows| {
                    rows.iter()
                        .any(|row| row.state == JournalState::NeedsAttention)
                });
                return Err(Refusal::Publish { error, kept });
            }
            tracing::warn!(%error, bundle_id, "removal committed; recovery finishes the rest");
        }
        let mut recycled = Vec::new();
        if let Some(removal) = sealed.bundle.removal.as_ref() {
            for row in rows().unwrap_or_default() {
                let (Some(file), Some(replaced)) =
                    (remove::file_of(removal, &row), row.replaces.as_ref())
                else {
                    continue;
                };
                let now_at = if row.state == JournalState::Cleaned {
                    &replaced.recycle_to
                } else {
                    &row.staged
                };
                recycled.push((PathBuf::from(&file.path), PathBuf::from(now_at)));
            }
        }
        let removal_id = sealed
            .bundle
            .removal
            .as_ref()
            .is_some_and(|removal| removal.undo.is_some() && remove::moves_a_file(removal))
            .then(|| bundle_id.to_owned());
        Ok(RemovalDone {
            track_ids,
            recycled,
            removal_id,
        })
    }

    /// Put back what the removal `removal_id` took from album `album_id`,
    /// as one put-back bundle planned, sealed and published under the
    /// publish lock. Each copy is hashed before the lock is taken. A
    /// person is waiting: a lock another write holds answers busy at once. A
    /// put-back whose commit landed answers what did not come back even
    /// when a later step failed: recovery finishes it. Answers the
    /// root-relative paths of the files that did not come back. Blocking.
    pub(crate) fn publish_put_back(
        &self,
        removal_id: &str,
        album_id: &str,
        actor: &str,
    ) -> Result<Vec<String>, crate::publish::put_back::Refusal> {
        use crate::publish::put_back::{self, Refusal};
        let (roots, prehashed) = put_back::prepare(&self.db, removal_id, album_id)?;
        let (bundle, missing, policy_revision) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .try_read_open_publish(&registry)?
                .ok_or(Refusal::Busy)?;
            if switched_off(&registry) {
                return Err(Refusal::LibraryOff);
            }
            let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
            let bundle_id = uuid::Uuid::new_v4().to_string();
            let plan = put_back::plan(
                &self.db,
                &open.sandbox,
                &registry,
                &bundle_id,
                removal_id,
                album_id,
                Some(actor),
                &roots,
                &prehashed,
            )?;
            let missing = plan.missing.clone();
            let policy_revision = policy_revision_u64(&registry);
            let bundle = PlanBundle {
                id: bundle_id,
                items: Vec::new(),
                profile_revision: PINNED_REVISION,
                naming_revision: PINNED_REVISION,
                policy_revision,
                removal: None,
                put_back: Some(plan),
                added: None,
                from_match: false,
                commit_as_undone: false,
            };
            (bundle, missing, policy_revision)
        };
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&bundle)
            .map_err(|_| Refusal::Busy)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .try_read_open_publish(&registry)?
            .ok_or(Refusal::Busy)?;
        if switched_off(&registry) {
            return Err(Refusal::LibraryOff);
        }
        let open = cell.open_ref().map_err(|_| Refusal::OutsideRoot)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = SealRecheck {
            fingerprints: BTreeMap::new(),
            identities: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            settings_revision: PINNED_REVISION,
            today_day: self.core.clock.today_day(),
            token_hash,
        };
        if let Err(error) = open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None)
        {
            let bundle_id = sealed.bundle.id.as_str();
            let committed = self
                .core.held_bundles
                .committed(bundle_id)
                .unwrap_or_else(|read| {
                    tracing::warn!(%read, bundle_id, "could not tell whether a failed put-back committed");
                    false
                });
            if !committed {
                return Err(Refusal::Publish(error));
            }
            tracing::warn!(%error, bundle_id, "put-back committed; recovery finishes the rest");
        }
        Ok(missing)
    }

    /// Publish one album a management job planned. The tags to write and
    /// the destinations were fixed at planning; the before-state is read
    /// now, and the seal refuses any file, identity, override or revision
    /// that moved since. `from_match` says a profile run wrote it from the
    /// album's match ([`PlanBundle::from_match`]); per-track source stat
    /// freshness is checked authoritatively inside `Publisher::publish_recorded`.
    /// `mode` is the job's: an undo and a restore put files back. Blocking:
    /// the job worker runs it.
    pub(crate) fn publish_plans(
        &self,
        bundle_id: &str,
        plan_items: Vec<PlanItem>,
        pins: SealPins,
        override_of: &dyn Fn(&str) -> u64,
        from_match: bool,
        mode: Option<JobMode>,
    ) -> Result<AppliedBundle, PublishError> {
        let retention = self.undo_retention_days()?;
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::items_roots(&plan_items));
        let _in_flight = self.core.in_flight.try_claim_items(&plan_items)?;
        let registry = self.core.live_registry();
        let cell = self.core.read_open_publish(&registry)?;
        let open = cell.open_ref()?;
        let mut docs = BTreeMap::new();
        let mut picture_pool = crate::publish::staging::PicturePool::new();
        for item in &plan_items {
            let path = open
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)?;
            let root = open.sandbox.root_dir(&item.source_root)?;
            let read = crate::publish::staging::document_for_write_with_pool(
                TrackFile::new(root, &path),
                &item.managed_updates,
                item.normalize_tags,
                &mut picture_pool,
            );
            let doc = item.before_state(read, mode.is_some_and(JobMode::restores))?;
            docs.insert(item.track_id.clone(), doc);
        }
        open.publisher.set_undo_retention_days(retention);
        let mut bundle = PlanBundle {
            id: bundle_id.to_owned(),
            items: plan_items,
            profile_revision: pins.profile,
            naming_revision: pins.naming,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match,
            commit_as_undone: mode == Some(JobMode::Undo),
        };
        // What moved since planning is caught by the seal recheck below;
        // the rows are sealed now, so the commit refuses only what moves
        // while the album is being saved.
        crate::publish::planner::seal_rows(&self.db, &mut bundle)?;
        let token_hash = sha256_hex(self.core.ids.new_id().as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            pins.settings,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = self.live_seal(
            &open.sandbox,
            &sealed.bundle,
            &token_hash,
            pins,
            override_of,
        )?;
        let outcome = open.publisher.publish(&sealed, &live, &docs)?;
        if bundle_needs_sweep(&sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: sealed.bundle.id.clone(),
            outcome,
            files: sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }

    /// Seal and publish an internally planned restoration bundle
    /// (undo or baseline restore), claiming the root-activity and
    /// in-flight guards before opening the publish cell.
    pub(super) fn publish_restoration(
        &self,
        plan_items: Vec<PlanItem>,
        docs: BTreeMap<String, TagDocument>,
        commit_as_undone: bool,
    ) -> Result<AppliedBundle, ServiceError> {
        let retention = self.undo_retention_days().map_err(publish_error)?;
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::items_roots(&plan_items));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_items(&plan_items)
            .map_err(publish_error)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        let mut bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: plan_items,
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone,
        };
        crate::publish::planner::seal_rows(&self.db, &mut bundle).map_err(publish_error)?;
        // Restoration bundles re-run the dry-run gates: a restore
        // onto an occupied path blocks instead of overwriting.
        CollisionGate::check_bundle(&open.sandbox, &bundle).map_err(publish_error)?;
        DiskPreflight::check(
            &bundle,
            &FsSpaceProbe::for_library(
                self.core.root_dirs.clone(),
                self.core.blobs.dir().path().to_path_buf(),
            ),
        )
        .map_err(publish_error)?;
        let token = self.core.ids.new_id();
        let token_hash = sha256_hex(token.as_bytes());
        let sealed = SealedPreview::seal(
            bundle,
            token_hash.clone(),
            PINNED_REVISION,
            self.core.clock.today_day() + PREVIEW_TTL_DAYS,
        );
        let live = self.seal_live(&open.sandbox, &sealed.bundle, &token_hash)?;
        open.publisher.set_undo_retention_days(retention);
        let outcome = open
            .publisher
            .publish(&sealed, &live, &docs)
            .map_err(publish_error)?;
        // Clean `from_match` commits and pure moves refreshed `local_tracks`
        // inline and patched the folder watcher after cleanup; bundles with
        // pending cleanup or non-`from_match` tag edits still mark dirty and
        // wake the scan loop so re-identification runs even without a watcher.
        if bundle_needs_rescan(&self.db, &sealed.bundle, &outcome) {
            for item in &sealed.bundle.items {
                self.core.dirty.mark(&item.source_root);
                self.core.dirty.mark(&item.dest_root);
            }
            self.core.wakeups.notify("scan");
        }
        if bundle_needs_sweep(&sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: sealed.bundle.id.clone(),
            outcome,
            files: sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }
}
