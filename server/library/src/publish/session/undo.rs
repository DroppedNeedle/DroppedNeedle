//! Bundle undo planning and execution over [`Publishing`].
//!
//! Restores published bundles from their immediate before-states, takes back
//! plugin-added files, restores sidecars and replaced covers, and reports
//! per-file undo blocks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{
    AppliedBundle, OpenPublish, PINNED_OVERRIDE, PINNED_REVISION, Publishing, policy_revision_u64,
    publish_error, seal_pinned,
};
use crate::publish::journal::{JournalState, JournalStore};
use crate::publish::planner::{
    Capability, FileFingerprint, GeneratedOutput, PlanBundle, PlanItem, PlanKind,
    STAGED_HEADROOM_BYTES,
};
use crate::publish::publisher::{PublishOutcome, locate};
use crate::publish::snapshots::{BlobStore, SnapshotStore};
use crate::publish::tags_seam::TagUpdates;
use crate::publish::{PublishError, Sandbox};
use crate::scan::roots::RootRegistry;
use crate::service::ServiceError;
use crate::tags::TrackFile;

/// Why undo leaves one file of a bundle alone.
#[derive(Debug, Clone)]
pub(crate) enum UndoSkip {
    Plan(crate::publish::undo::UndoBlock),
    /// The file is no longer in the library, unreadable, or unmatched.
    Gone,
    /// The saved copy of its earlier tags is missing or damaged.
    CopyMissing,
}

/// One file undo would restore, with its tags as they are now.
#[derive(Debug, Clone)]
pub(crate) struct UndoFile {
    pub plan: PlanItem,
    /// The file's tags now, by stored name.
    pub current: BTreeMap<String, Vec<String>>,
    /// Sidecars that changed or whose old path is taken: they stay put.
    pub sidecars_left: Vec<String>,
}

/// A generated output owned by a blocked track that cannot be undone or restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputLeft {
    pub track_id: String,
    pub dest_rel: String,
}

/// What undoing one bundle would do.
#[derive(Debug, Clone, Default)]
pub(crate) struct UndoFiles {
    pub eligible: Vec<UndoFile>,
    pub blocked: Vec<(String, UndoSkip)>,
    /// Generated outputs owned by blocked tracks that cannot be undone or restored.
    pub outputs_left: Vec<OutputLeft>,
}

impl Publishing {
    /// Undo one published bundle as a new operation over the exact
    /// immediate before state. Blocked files (external edits, moves,
    /// identity drift, expired snapshots, occupied restores) 409 with
    /// per-file reasons; the bundle only writes when every sibling is
    /// eligible. The write guards span the refresh plus the
    /// restoration publish. With `only_by`, a bundle that account did
    /// not apply is not found, so its existence does not leak.
    /// Blocking: handlers run this off the async runtime.
    pub fn undo_bundle(
        &self,
        bundle_id: &str,
        only_by: Option<&str>,
    ) -> Result<AppliedBundle, ServiceError> {
        if let Some(caller) = only_by {
            let applied_by = self
                .db
                .read_blocking("publish.applied_by", |conn| {
                    crate::publish::operations::applied_by(conn, bundle_id)
                })
                .map_err(publish_error)?;
            if applied_by.flatten().as_deref() != Some(caller) {
                return Err(ServiceError::NotFound);
            }
        }
        // A bundle that added a file (a plugin's) is undone by taking the
        // file away; it has no before-states.
        let added = self
            .db
            .read_blocking("publish.undo_added", |conn| {
                crate::publish::add::plan_take_back(conn, bundle_id)
            })
            .map_err(publish_error)?;
        if !matches!(added, Err(crate::publish::add::TakeBackRefusal::NotAnAdd)) {
            let (_root_guard, _in_flight) = match &added {
                Ok(plan) => {
                    let root_guard = self
                        .core
                        .root_activity
                        .enter_publish([plan.file.root_id.clone()]);
                    let in_flight = self
                        .core
                        .in_flight
                        .try_claim(
                            [],
                            [],
                            [crate::publish::paths::collision_key(
                                &plan.file.root_id,
                                &plan.file.relative_path,
                            )],
                        )
                        .map_err(publish_error)?;
                    (Some(root_guard), Some(in_flight))
                }
                Err(_) => (None, None),
            };
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            return self.take_back(open, &registry, added);
        }
        let (plan_items, docs) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            let files = self.undo_files_in(open, bundle_id, &|_| PINNED_OVERRIDE)?;
            // A file whose saved copy is gone can never be undone, so it does
            // not hold the rest of the bundle back.
            let held = files
                .blocked
                .iter()
                .any(|(_, skip)| !matches!(skip, UndoSkip::CopyMissing));
            if held || files.eligible.is_empty() {
                return Err(ServiceError::Conflict {
                    message: format!("Undo blocked: {}", undo_blocks(&files.blocked)),
                });
            }
            let mut plan_items = Vec::new();
            let mut docs = BTreeMap::new();
            let mut picture_pool = crate::publish::staging::PicturePool::new();
            for file in files.eligible {
                let path = open
                    .sandbox
                    .resolve_no_symlink(&file.plan.source_root, &file.plan.source_rel)
                    .map_err(publish_error)?;
                let root = open
                    .sandbox
                    .root_dir(&file.plan.source_root)
                    .map_err(publish_error)?;
                let read = crate::publish::staging::document_for_write_with_pool(
                    TrackFile::new(root, &path),
                    &file.plan.managed_updates,
                    false,
                    &mut picture_pool,
                );
                let doc = file.plan.before_state(read, true).map_err(publish_error)?;
                docs.insert(file.plan.track_id.clone(), doc);
                plan_items.push(file.plan);
            }
            (plan_items, docs)
        };
        self.publish_restoration(plan_items, docs, true)
    }

    /// Undo a bundle that added a file: take the file away while it still
    /// holds the bytes written, in a new bundle. The caller holds the cell
    /// and the guards.
    fn take_back(
        &self,
        open: &OpenPublish,
        registry: &RootRegistry,
        planned: Result<crate::publish::add::Added, crate::publish::add::TakeBackRefusal>,
    ) -> Result<AppliedBundle, ServiceError> {
        use crate::publish::add::TakeBackRefusal;
        let blocked = |why: String| ServiceError::Conflict {
            message: format!("Undo blocked: {why}"),
        };
        let refused = |refusal: TakeBackRefusal| match refusal {
            TakeBackRefusal::NotAnAdd => ServiceError::NotFound,
            TakeBackRefusal::IsATakeBack => {
                blocked("this change took a plugin's file away and can't be undone".to_owned())
            }
            TakeBackRefusal::NotLanded => blocked("the plugin's file was never added".to_owned()),
            TakeBackRefusal::AlreadyTakenBack => {
                blocked("the plugin's file was already taken away".to_owned())
            }
            TakeBackRefusal::FolderUnusable(path) => blocked(format!(
                "the library folder of {path} takes no file changes now"
            )),
            TakeBackRefusal::Gone(path) => blocked(format!("{path} is no longer there")),
            TakeBackRefusal::Changed(path) => {
                blocked(format!("{path} changed since the plugin wrote it"))
            }
        };
        let added = planned.map_err(refused)?;
        crate::publish::add::check_take_back(&open.sandbox, &added.file).map_err(refused)?;
        let root_id = added.file.root_id.clone();
        let policy_revision = policy_revision_u64(registry);
        let bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: Vec::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            removal: None,
            put_back: None,
            added: Some(added),
            from_match: false,
            commit_as_undone: false,
        };
        let (sealed, live) = seal_pinned(
            bundle,
            &self.core.ids.new_id(),
            policy_revision,
            self.core.clock.today_day(),
        );
        let bundle_id = sealed.bundle.id.clone();
        let outcome = match open
            .publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None)
        {
            Ok(outcome) => outcome,
            Err(error) => {
                if !self
                    .core
                    .held_bundles
                    .committed(&bundle_id)
                    .unwrap_or(false)
                {
                    return Err(publish_error(error));
                }
                tracing::warn!(%error, bundle_id, "plugin file taken away; recovery finishes the rest");
                PublishOutcome::CleanupPending
            }
        };
        // A track the scan made from the file goes missing at the next scan.
        self.core.rescan(&root_id);
        Ok(AppliedBundle {
            bundle_id,
            outcome,
            files: Vec::new(),
        })
    }

    /// What undoing one published bundle would do, file by file. Blocking.
    pub(crate) fn undo_files(
        &self,
        bundle_id: &str,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<UndoFiles, ServiceError> {
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        self.undo_files_in(open, bundle_id, override_of)
    }

    /// Read the per-track management state saved before `bundle_id` ran.
    /// Used after an undo commits to restore the prior profile/naming/override
    /// state (or clear it when the track had not been managed before).
    pub(crate) fn prior_management_states(
        &self,
        bundle_id: &str,
    ) -> Result<HashMap<String, Option<crate::publish::undo::PriorManagementState>>, ServiceError>
    {
        self.db
            .read_blocking("publish.prior_management_states", |conn| {
                let snapshots = SnapshotStore::new(conn).bundle(bundle_id)?;
                let mut states = HashMap::new();
                for (_, track_id, blob_sha, _) in snapshots {
                    let Some(bytes) = self.core.blobs.fetch(conn, &blob_sha)? else {
                        continue;
                    };
                    match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                        Ok(before) => {
                            states.insert(track_id, before.management_state_before);
                        }
                        Err(error) => {
                            tracing::error!(
                                %error,
                                bundle_id,
                                track_id,
                                "undo snapshot unreadable when restoring management state"
                            );
                        }
                    }
                }
                Ok::<_, PublishError>(states)
            })
            .map_err(publish_error)
    }

    /// Sidecars an apply moved or rewrote, moved/restored back: each one
    /// still holding the bytes the apply put there, going to an old path
    /// nothing took since (or freed by a sibling sidecar in the same undo).
    /// The others stay where they are and are named in the second list.
    fn undo_sidecars(
        sandbox: &Sandbox,
        moved: &[crate::publish::planner::SidecarPlan],
        original_blobs: &HashSet<String>,
        freed_paths: &HashSet<PathBuf>,
    ) -> (Vec<crate::publish::planner::SidecarPlan>, Vec<String>) {
        let mut back = Vec::new();
        let mut left = Vec::new();
        for sidecar in moved {
            let expected_live = sidecar.rewritten.as_ref().unwrap_or(&sidecar.fingerprint);
            let live_path = sandbox
                .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                .ok();
            let unchanged = live_path
                .as_ref()
                .is_some_and(|path| crate::publish::paths::holds(path, &expected_live.sha256));
            let original_ready =
                sidecar.rewritten.is_none() || original_blobs.contains(&sidecar.fingerprint.sha256);
            let dest_path = sandbox
                .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                .ok();
            let free = dest_path.as_ref().is_some_and(|path| {
                path.symlink_metadata().is_err()
                    || live_path
                        .as_ref()
                        .is_some_and(|live| crate::publish::paths::same_file(live, path))
                    || freed_paths.contains(path)
                    || freed_paths
                        .iter()
                        .any(|freed| crate::publish::paths::same_file(freed, path))
            });
            if unchanged && original_ready && free {
                back.push(crate::publish::planner::SidecarPlan {
                    source_root: sidecar.dest_root.clone(),
                    source_rel: sidecar.dest_rel.clone(),
                    dest_root: sidecar.source_root.clone(),
                    dest_rel: sidecar.source_rel.clone(),
                    fingerprint: expected_live.clone(),
                    rewritten: sidecar
                        .rewritten
                        .as_ref()
                        .map(|_| sidecar.fingerprint.clone()),
                });
            } else {
                left.push(sidecar.dest_rel.clone());
            }
        }
        (back, left)
    }

    /// [`undo_files`](Self::undo_files) under a publish cell the caller holds.
    fn undo_files_in(
        &self,
        open: &OpenPublish,
        bundle_id: &str,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<UndoFiles, ServiceError> {
        use crate::publish::undo::{UndoInput, UndoLive, plan_undo};

        // Everything the undo reads from the database, in one read that
        // ends before any file is looked at.
        let (sources, outputs, replaced, sidecar_original_blobs) = self
            .db
            .read_blocking("publish.undo_sources", |conn| {
                let Some(source) = crate::publish::operations::load_operation(conn, bundle_id)?
                else {
                    return Ok(None);
                };
                let snapshots = SnapshotStore::new(conn).bundle(bundle_id)?;
                let journals = JournalStore::new(conn).bundle(bundle_id)?;
                let blobs = &self.core.blobs;
                let mut rows = Vec::new();
                let mut sidecar_original_blobs = HashSet::new();
                for (_, track_id, blob_sha, expires_day) in snapshots {
                    let Some(item) = source.items.iter().find(|item| item.track_id == track_id)
                    else {
                        continue;
                    };
                    let Some(journal) = journals
                        .iter()
                        .find(|journal| journal.track_id.as_deref() == Some(track_id.as_str()))
                    else {
                        continue;
                    };
                    for sidecar in &item.sidecars {
                        if sidecar.rewritten.is_some()
                            && blobs.fetch(conn, &sidecar.fingerprint.sha256)?.is_some()
                        {
                            sidecar_original_blobs.insert(sidecar.fingerprint.sha256.clone());
                        }
                    }
                    let bytes = blobs.fetch(conn, &blob_sha)?;
                    let raw_header_present = match &bytes {
                        Some(raw) => match crate::publish::undo::BeforeState::from_bytes(raw) {
                            Ok(before) => match &before.raw_header_blob {
                                Some(snap) => blobs.fetch(conn, &snap.blob_sha256)?.is_some(),
                                None => true,
                            },
                            Err(_) => true,
                        },
                        None => false,
                    };
                    let located = locate(conn, &track_id)?;
                    rows.push((
                        track_id,
                        item.clone(),
                        journal.clone(),
                        bytes,
                        raw_header_present,
                        expires_day,
                        located,
                    ));
                }
                let mut outputs = crate::publish::operations::outputs_of(conn, bundle_id)?;
                // `library_publish_outputs_rule` excludes `put_back = 1` outputs so
                // undo-restored covers are not misclassified as app-generated files.
                // Supplement landed `put_back` outputs from the committed bundle so
                // undoing an Undo still restores the replaced archive cover.
                let landed_outputs: HashSet<(&str, &str, &str)> = journals
                    .iter()
                    .filter(|journal| {
                        journal.kind == crate::publish::JournalKind::Output
                            && matches!(
                                journal.state,
                                JournalState::Committed
                                    | JournalState::CleanupPending
                                    | JournalState::Cleaned
                            )
                    })
                    .map(|journal| {
                        (
                            journal.dest_root.as_str(),
                            journal.dest_rel.as_str(),
                            journal.staged_sha256.as_str(),
                        )
                    })
                    .collect();
                for item in &source.items {
                    for output in item.outputs.iter().filter(|output| output.put_back) {
                        if !landed_outputs.contains(&(
                            output.dest_root.as_str(),
                            output.dest_rel.as_str(),
                            output.sha256.as_str(),
                        )) {
                            continue;
                        }
                        let entry = outputs.entry(item.track_id.clone()).or_default();
                        let already = entry.iter().any(|existing| {
                            existing.dest_root == output.dest_root
                                && existing.dest_rel == output.dest_rel
                                && existing.sha256 == output.sha256
                        });
                        if !already {
                            entry.push(output.clone());
                        }
                    }
                }
                let replaced = replaced_files(conn, blobs, &source)?;
                Ok::<_, PublishError>(Some((rows, outputs, replaced, sidecar_original_blobs)))
            })
            .map_err(publish_error)?
            .ok_or(ServiceError::NotFound)?;
        let mut inputs = Vec::new();
        let mut locations_read = HashMap::new();
        let mut by_track: HashMap<String, PlanItem> = HashMap::new();
        let mut copies_missing = Vec::new();
        for (track_id, item, journal, bytes, raw_header_present, expires_day, located) in sources {
            let Some(bytes) = bytes else {
                copies_missing.push(track_id);
                continue;
            };
            if !raw_header_present {
                copies_missing.push(track_id);
                continue;
            }
            let before = match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                Ok(before) => before,
                Err(error) => {
                    tracing::error!(%error, bundle_id, track_id, "undo snapshot unreadable");
                    copies_missing.push(track_id);
                    continue;
                }
            };
            locations_read.insert(track_id.clone(), located);
            by_track.insert(track_id.clone(), item.clone());
            let staged_size = crate::publish::paths::FileStat::read(
                &open
                    .sandbox
                    .resolve_no_symlink(&journal.dest_root, &journal.dest_rel)
                    .unwrap_or_else(|_| PathBuf::from(&journal.staged)),
            )
            .map(|stat| stat.size)
            .unwrap_or(item.fingerprint.size);
            inputs.push(UndoInput {
                track_id: track_id.clone(),
                before,
                published: FileFingerprint {
                    size: staged_size,
                    sha256: journal.staged_sha256.clone(),
                    stat: None,
                },
                published_root: journal.dest_root.clone(),
                published_rel: journal.dest_rel.clone(),
                identity: item.identity.clone(),
                override_revision: item.override_revision,
                expires_day,
            });
        }
        let mut files = UndoFiles::default();
        files.blocked.extend(
            copies_missing
                .into_iter()
                .map(|track_id| (track_id, UndoSkip::CopyMissing)),
        );
        let mut fingerprints = BTreeMap::new();
        let mut locations = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        let mut live_inputs = Vec::new();
        for input in inputs {
            let located = locations_read.remove(&input.track_id).flatten();
            let live = match located {
                Some(crate::publish::publisher::Located {
                    root_id, rel_path, ..
                }) => match Self::live_fingerprint(&open.sandbox, &root_id, &rel_path) {
                    Ok(fingerprint) => self
                        .live_identity_for(
                            &input.track_id,
                            input
                                .identity
                                .release_mbid
                                .starts_with(crate::management::custom::LOCAL_PREFIX),
                        )?
                        .map(|identity| (root_id, rel_path, fingerprint, identity)),
                    Err(_) => None,
                },
                None => None,
            };
            let Some((root_id, rel_path, fingerprint, identity)) = live else {
                files.blocked.push((input.track_id.clone(), UndoSkip::Gone));
                continue;
            };
            fingerprints.insert(input.track_id.clone(), fingerprint);
            locations.insert(input.track_id.clone(), (root_id, rel_path));
            identities.insert(input.track_id.clone(), identity);
            overrides.insert(input.track_id.clone(), override_of(&input.track_id));
            live_inputs.push(input);
        }
        let live = UndoLive {
            fingerprints,
            locations,
            identities,
            overrides,
            today_day: self.core.clock.today_day(),
        };
        let sandbox = open.sandbox.clone();
        let live_paths: Vec<PathBuf> = live
            .locations
            .values()
            .filter_map(|(root, rel)| sandbox.resolve_no_symlink(root, rel).ok())
            .collect();
        let plan = plan_undo(bundle_id, &live_inputs, &live, &|root_id, rel_path| {
            match sandbox.resolve_no_symlink(root_id, rel_path) {
                // Undoing a case-only rename on a case-folding filesystem
                // reaches the file itself: that is not an occupier.
                Ok(path) => {
                    path.symlink_metadata().is_ok()
                        && !live_paths
                            .iter()
                            .any(|live| crate::publish::paths::same_file(live, &path))
                }
                // An unresolvable restore target fails closed as
                // occupied: undo never writes through a symlink.
                Err(_) => true,
            }
        });
        files.blocked.extend(
            plan.blocked
                .into_iter()
                .map(|(track, block)| (track, UndoSkip::Plan(block))),
        );
        let freed_sidecar_paths: HashSet<PathBuf> = plan
            .eligible
            .iter()
            .filter_map(|item| by_track.get(item.track_id.as_str()))
            .flat_map(|source| source.sidecars.iter())
            .filter_map(|sidecar| {
                let blob_available = sidecar.rewritten.is_none()
                    || sidecar_original_blobs.contains(&sidecar.fingerprint.sha256);
                if !blob_available {
                    return None;
                }
                let expected = sidecar.rewritten.as_ref().unwrap_or(&sidecar.fingerprint);
                let path = open
                    .sandbox
                    .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                    .ok()?;
                crate::publish::paths::holds(&path, &expected.sha256).then_some(path)
            })
            .collect();
        for item in plan.eligible {
            let (Some(live_loc), Some(fingerprint), Some(identity)) = (
                live.locations.get(&item.track_id),
                live.fingerprints.get(&item.track_id),
                live.identities.get(&item.track_id),
            ) else {
                files.blocked.push((item.track_id.clone(), UndoSkip::Gone));
                continue;
            };
            let format = Self::live_format(&live_loc.1)?;
            let same_path = live_loc.0 == item.restore_root && live_loc.1 == item.restore_rel;
            let already_original =
                !item.source_sha256.is_empty() && fingerprint.sha256 == item.source_sha256;
            let managed_updates = if already_original {
                TagUpdates::new()
            } else {
                item.doc.managed.clone()
            };
            let raw_header_restore = (!already_original)
                .then(|| item.raw_header_blob.clone())
                .flatten()
                .map(|snapshot| crate::publish::planner::RawHeaderRestore {
                    snapshot,
                    expected_source_sha256: item.source_sha256.clone(),
                });
            let mut capabilities = Vec::new();
            if !managed_updates.is_empty() || raw_header_restore.is_some() {
                capabilities.push(Capability::Metadata);
            }
            if managed_updates.pictures().is_some() {
                capabilities.push(Capability::Artwork);
            }
            if !same_path {
                capabilities.push(if live_loc.0 == item.restore_root {
                    Capability::SameRootMove
                } else {
                    Capability::CrossRootMove
                });
            }
            let current = if already_original {
                item.doc.managed.named()
            } else {
                Self::live_doc(&open.sandbox, &live_loc.0, &live_loc.1)
                    .map(|doc| doc.managed.named())
                    .unwrap_or_default()
            };
            let (sidecars, mut left) = by_track
                .get(item.track_id.as_str())
                .map(|source| {
                    Self::undo_sidecars(
                        &open.sandbox,
                        &source.sidecars,
                        &sidecar_original_blobs,
                        &freed_sidecar_paths,
                    )
                })
                .unwrap_or_default();
            if !sidecars.is_empty() {
                capabilities.push(Capability::Sidecars);
            }
            // Files the run generated go away, while they are still what it
            // wrote; one that replaced a file gives that file back.
            let mut removals = Vec::new();
            let mut put_back = Vec::new();
            for output in outputs
                .get(item.track_id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let unchanged = open
                    .sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                    .is_ok_and(|path| crate::publish::paths::holds(&path, &output.sha256));
                let key = (
                    output.dest_root.clone(),
                    output.dest_rel.clone(),
                    output.sha256.clone(),
                );
                match (unchanged, replaced.get(&key)) {
                    (true, None) => removals.push(output.clone()),
                    (true, Some(Some((sha256, size)))) => {
                        put_back.push(
                            self.giving_back(&open.sandbox, output, sha256, *size)
                                .map_err(publish_error)?,
                        );
                    }
                    // Changed since, or the replaced bytes are gone: it stays.
                    _ => left.push(output.dest_rel.clone()),
                }
            }
            files.eligible.push(UndoFile {
                current,
                sidecars_left: left,
                plan: PlanItem {
                    track_id: item.track_id.clone(),
                    source_root: live_loc.0.clone(),
                    source_rel: live_loc.1.clone(),
                    dest_root: item.restore_root.clone(),
                    dest_rel: item.restore_rel.clone(),
                    kind: if same_path {
                        PlanKind::SamePath
                    } else {
                        PlanKind::Move
                    },
                    fingerprint: fingerprint.clone(),
                    identity: identity.clone(),
                    override_revision: override_of(&item.track_id),
                    capabilities,
                    format,
                    managed_updates,
                    sidecars,
                    staged_bytes_estimate: fingerprint.size + STAGED_HEADROOM_BYTES,
                    adopt: None,
                    replaces: None,
                    outputs: put_back,
                    removals,
                    sealed: None,
                    source_stat_revision: None,
                    normalize_tags: false,
                    raw_header_restore,
                },
            });
        }
        for (track_id, _) in &files.blocked {
            if let Some(track_outputs) = outputs.get(track_id.as_str()) {
                for output in track_outputs {
                    let already = files
                        .outputs_left
                        .iter()
                        .any(|left| left.track_id == *track_id && left.dest_rel == output.dest_rel);
                    if !already {
                        files.outputs_left.push(OutputLeft {
                            track_id: track_id.clone(),
                            dest_rel: output.dest_rel.clone(),
                        });
                    }
                }
            }
        }
        Ok(files)
    }

    /// The file an earlier run replaced at `output`'s place, given back
    /// over it: `sha256` and `size` are the replaced bytes, kept in the
    /// blob store. The generated file goes to a fresh bin entry, which a
    /// management run chooses again at apply.
    pub(super) fn giving_back(
        &self,
        sandbox: &Sandbox,
        output: &GeneratedOutput,
        sha256: &str,
        size: u64,
    ) -> Result<GeneratedOutput, PublishError> {
        if let Some(cause) = sandbox.bins_unknown() {
            return Err(PublishError::BinsUnknown(cause));
        }
        let name = Path::new(&output.dest_rel)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bin = sandbox.bin_for(&output.dest_root)?;
        let entry = crate::publish::bin::fresh_entry(&bin.dir, &name, self.core.clock.now_system())
            .ok_or_else(|| {
                PublishError::Cleanup(
                    format!(
                        "could not create a recycle bin entry for {}",
                        output.dest_rel
                    )
                    .into(),
                )
            })?;
        let recycle_to = entry.display().to_string();
        Ok(GeneratedOutput {
            dest_root: output.dest_root.clone(),
            dest_rel: output.dest_rel.clone(),
            sha256: sha256.to_owned(),
            size,
            kind: output.kind,
            replaces: Some(crate::publish::Replacement {
                sha256: output.sha256.clone(),
                track_id: None,
                recycle_to,
            }),
            put_back: true,
        })
    }
}

/// A generated file's root, rel and bytes, and the replaced bytes' hash
/// and size (`None` when they are no longer kept).
type ReplacedFiles = HashMap<(String, String, String), Option<(String, u64)>>;

/// The files a recorded run's generated files replaced.
fn replaced_files(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    source: &PlanBundle,
) -> Result<ReplacedFiles, PublishError> {
    let mut replaced = HashMap::new();
    for output in source.items.iter().flat_map(|item| &item.outputs) {
        let Some(old) = &output.replaces else {
            continue;
        };
        let size = blobs
            .fetch(conn, &old.sha256)?
            .map(|bytes| bytes.len() as u64);
        replaced.insert(
            (
                output.dest_root.clone(),
                output.dest_rel.clone(),
                output.sha256.clone(),
            ),
            size.map(|size| (old.sha256.clone(), size)),
        );
    }
    Ok(replaced)
}

/// Per-file undo blocks as a compact message.
fn undo_blocks(blocked: &[(String, UndoSkip)]) -> String {
    if blocked.is_empty() {
        return "the bundle holds no undoable snapshots".to_owned();
    }
    blocked
        .iter()
        .map(|(track_id, skip)| match skip {
            UndoSkip::Plan(block) => format!("{track_id} {}", undo_block_label(block)),
            UndoSkip::Gone => format!("{track_id} not_managed"),
            UndoSkip::CopyMissing => format!("{track_id} copy_missing"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn undo_block_label(block: &crate::publish::undo::UndoBlock) -> &'static str {
    match block {
        crate::publish::undo::UndoBlock::ExternallyChanged => "externally_changed",
        crate::publish::undo::UndoBlock::Moved => "moved",
        crate::publish::undo::UndoBlock::IdentityChanged => "identity_changed",
        crate::publish::undo::UndoBlock::OverrideChanged => "override_changed",
        crate::publish::undo::UndoBlock::SnapshotExpired => "snapshot_expired",
        crate::publish::undo::UndoBlock::RestoreOccupied => "restore_occupied",
    }
}
