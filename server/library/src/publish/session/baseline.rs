//! First-management baseline restoration over [`Publishing`].
//!
//! Plans and publishes restores back to each track's immutable original
//! baseline, including saved covers, sidecars, and raw audio headers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use super::{AppliedBundle, OpenPublish, PINNED_OVERRIDE, Publishing, UndoFile, publish_error};
use crate::identity::ReleaseIdentity;
use crate::publish::PublishError;
use crate::publish::planner::{
    Capability, FileFingerprint, GeneratedOutput, PlanItem, PlanKind, STAGED_HEADROOM_BYTES,
};
use crate::publish::publisher::locate;
use crate::publish::snapshots::BaselineStore;
use crate::publish::tags_seam::TagUpdates;
use crate::service::ServiceError;
use crate::tags::AudioFormat;

/// Why a baseline restore leaves one file alone.
#[derive(Debug, Clone)]
pub(crate) enum BaselineSkip {
    Plan(crate::publish::undo::BaselineBlock),
    /// The file is no longer in the library, unreadable, or unmatched.
    Gone,
    /// The saved copy of its original tags is missing or damaged.
    CopyMissing,
}

/// What restoring files to their originals would do.
#[derive(Debug, Clone, Default)]
pub(crate) struct BaselineFiles {
    pub eligible: Vec<UndoFile>,
    pub blocked: Vec<(String, BaselineSkip)>,
}

impl Publishing {
    /// Restore tracks to their immutable first-management baselines.
    /// Missing baselines, missing roots, changed files, and occupied
    /// originals 409 with per-file reasons. The write guards span
    /// the refresh plus the restoration publish. Blocking: handlers
    /// run this off the async runtime.
    pub fn baseline_restore(&self, track_ids: &[String]) -> Result<AppliedBundle, ServiceError> {
        if track_ids.is_empty() {
            return Err(ServiceError::InvalidInput {
                message: "Restore needs at least one track".to_owned(),
            });
        }
        let (plan_items, docs) = {
            let registry = self.core.live_registry();
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            let open = cell.open_ref().map_err(publish_error)?;
            let files = self.baseline_files_in(open, track_ids, &|_| PINNED_OVERRIDE)?;
            let held = files
                .blocked
                .iter()
                .any(|(_, skip)| !matches!(skip, BaselineSkip::CopyMissing));
            if held || files.eligible.is_empty() {
                return Err(ServiceError::Conflict {
                    message: format!(
                        "Baseline restore blocked: {}",
                        baseline_blocks(&files.blocked)
                    ),
                });
            }
            let mut plan_items = Vec::new();
            let mut docs = BTreeMap::new();
            let mut picture_pool = crate::publish::staging::PicturePool::new();
            for file in files.eligible {
                let read = Self::live_doc_for_write_with_pool(
                    &open.sandbox,
                    &file.plan.source_root,
                    &file.plan.source_rel,
                    &file.plan.managed_updates,
                    &mut picture_pool,
                );
                let doc = file.plan.before_state(read, true)?;
                docs.insert(file.plan.track_id.clone(), doc);
                plan_items.push(file.plan);
            }
            (plan_items, docs)
        };
        self.publish_restoration(plan_items, docs, false)
    }

    /// What restoring these tracks to their first-management baselines
    /// would do, file by file. Blocking.
    pub(crate) fn baseline_files(
        &self,
        track_ids: &[String],
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<BaselineFiles, ServiceError> {
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        self.baseline_files_in(open, track_ids, override_of)
    }

    /// [`baseline_files`](Self::baseline_files) under a publish cell the
    /// caller holds. A file that is gone or unreadable is blocked rather
    /// than failing the others.
    fn baseline_files_in(
        &self,
        open: &OpenPublish,
        track_ids: &[String],
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<BaselineFiles, ServiceError> {
        use crate::publish::undo::{BaselineInput, plan_baseline_restore};

        // Each track's baseline bytes and catalog place, in one read that
        // ends before any file is looked at.
        let sources = self
            .db
            .read_blocking("publish.baseline_sources", |conn| {
                let blobs = &self.core.blobs;
                let baselines = BaselineStore::new(conn);
                let mut cover_sizes: HashMap<String, Option<u64>> = HashMap::new();
                track_ids
                    .iter()
                    .map(|track_id| {
                        let bytes = match baselines.get(track_id)? {
                            Some((blob_sha, _, _)) => Some(blobs.fetch(conn, &blob_sha)?),
                            None => None,
                        };
                        let raw_header_present = match &bytes {
                            Some(Some(raw)) => {
                                match crate::publish::undo::BeforeState::from_bytes(raw) {
                                    Ok(before) => match &before.raw_header_blob {
                                        Some(snap) => {
                                            blobs.fetch(conn, &snap.blob_sha256)?.is_some()
                                        }
                                        None => true,
                                    },
                                    Err(_) => true,
                                }
                            }
                            _ => true,
                        };
                        let mut covers = HashMap::new();
                        for (root, rel, sha256) in baselines.covers(track_id)? {
                            let size = match cover_sizes.get(&sha256) {
                                Some(&size) => size,
                                None => {
                                    let size =
                                        blobs.fetch(conn, &sha256)?.map(|bytes| bytes.len() as u64);
                                    cover_sizes.insert(sha256.clone(), size);
                                    size
                                }
                            };
                            covers.insert((root, rel), size.map(|size| (sha256, size)));
                        }
                        let mut sidecars = Vec::new();
                        for sidecar in baselines.sidecars(track_id)? {
                            let blob_present = match &sidecar.blob_sha256 {
                                Some(sha) => blobs.fetch(conn, sha)?.is_some(),
                                None => true,
                            };
                            sidecars.push((sidecar, blob_present));
                        }
                        Ok((
                            bytes,
                            raw_header_present,
                            locate(conn, track_id)?,
                            covers,
                            sidecars,
                        ))
                    })
                    .collect::<Result<Vec<_>, PublishError>>()
            })
            .map_err(publish_error)?;
        let mut cover_originals: HashMap<String, CoverOriginals> = HashMap::new();
        let mut sidecar_originals: HashMap<
            String,
            Vec<(crate::publish::snapshots::SidecarBaseline, bool)>,
        > = HashMap::new();
        let mut files = BaselineFiles::default();
        let mut inputs = Vec::new();
        let mut current_locs: HashMap<String, (String, String)> = HashMap::new();
        let mut live: HashMap<String, (FileFingerprint, AudioFormat, ReleaseIdentity)> =
            HashMap::new();
        for (track_id, (bytes, raw_header_present, located, covers, sidecars)) in
            track_ids.iter().zip(sources)
        {
            cover_originals.insert(track_id.clone(), covers);
            sidecar_originals.insert(track_id.clone(), sidecars);
            if !raw_header_present {
                files
                    .blocked
                    .push((track_id.clone(), BaselineSkip::CopyMissing));
                continue;
            }
            let baseline = match bytes {
                Some(Some(bytes)) => match crate::publish::undo::BeforeState::from_bytes(&bytes) {
                    Ok(before) => Some(before),
                    Err(error) => {
                        tracing::error!(%error, track_id, "baseline snapshot unreadable");
                        files
                            .blocked
                            .push((track_id.clone(), BaselineSkip::CopyMissing));
                        continue;
                    }
                },
                Some(None) => {
                    files
                        .blocked
                        .push((track_id.clone(), BaselineSkip::CopyMissing));
                    continue;
                }
                None => None,
            };
            let state = match located {
                Some(crate::publish::publisher::Located {
                    root_id, rel_path, ..
                }) => {
                    match (
                        Self::live_fingerprint(&open.sandbox, &root_id, &rel_path),
                        Self::live_format(&rel_path),
                    ) {
                        (Ok(current), Ok(format)) => self
                            .live_identity(track_id)?
                            .map(|identity| (root_id, rel_path, current, format, identity)),
                        _ => None,
                    }
                }
                None => None,
            };
            let Some((root_id, rel_path, current, format, identity)) = state else {
                files.blocked.push((track_id.clone(), BaselineSkip::Gone));
                continue;
            };
            current_locs.insert(track_id.clone(), (root_id, rel_path));
            live.insert(
                track_id.clone(),
                (current.clone(), format, identity.clone()),
            );
            inputs.push(BaselineInput {
                track_id: track_id.clone(),
                baseline,
                current: current.clone(),
                pinned_current: current,
                identity: identity.clone(),
                pinned_identity: identity,
                format,
                pinned_format: format,
            });
        }
        let sandbox = open.sandbox.clone();
        let registry = self.core.live_registry();
        let live_paths: Vec<PathBuf> = current_locs
            .values()
            .filter_map(|(root, rel)| sandbox.resolve_no_symlink(root, rel).ok())
            .collect();
        // The original counts as occupied only when another file holds
        // it: a same-path, case-only, or intra-album swapped restore
        // reaches a file in this restore bundle, mirroring undo's
        // self-occupancy exemption.
        let plan = plan_baseline_restore(&inputs, &|root_id, rel_path| {
            registry.resolve(root_id)?;
            let path = match sandbox.resolve_no_symlink(root_id, rel_path) {
                Ok(path) => path,
                // An unresolvable original fails closed as occupied:
                // restore never writes through a symlink.
                Err(_) => return Some(true),
            };
            if path.symlink_metadata().is_err() {
                return Some(false);
            }
            let self_held = live_paths
                .iter()
                .any(|live| crate::publish::paths::same_file(live, &path));
            Some(!self_held)
        });
        files.blocked.extend(
            plan.blocked
                .into_iter()
                .map(|(track, block)| (track, BaselineSkip::Plan(block))),
        );
        let freed_sidecar_paths: HashSet<PathBuf> = plan
            .eligible
            .iter()
            .filter_map(|(track_id, _)| sidecar_originals.get(track_id))
            .flat_map(|rows| rows.iter())
            .filter_map(|(sidecar, blob_present)| {
                if !*blob_present {
                    return None;
                }
                let path = sandbox
                    .resolve_no_symlink(&sidecar.current_root, &sidecar.current_rel)
                    .ok()?;
                let valid = if sidecar.blob_sha256.is_some() {
                    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
                } else {
                    crate::publish::paths::holds(&path, &sidecar.original_sha256)
                };
                valid.then_some(path)
            })
            .collect();
        let mut claimed_sidecars: HashSet<crate::publish::paths::CollisionKey> = HashSet::new();
        let mut generated_by_track = self
            .db
            .read_blocking("publish.generated_for_tracks", |conn| {
                let mut map = HashMap::with_capacity(plan.eligible.len());
                for (track_id, _) in &plan.eligible {
                    map.insert(
                        track_id.clone(),
                        crate::publish::operations::generated_for_track(conn, track_id)?,
                    );
                }
                Ok::<_, PublishError>(map)
            })
            .map_err(publish_error)?;
        for (track_id, before) in plan.eligible {
            let (Some(live_loc), Some((fingerprint, format, identity))) =
                (current_locs.get(&track_id), live.get(&track_id))
            else {
                files.blocked.push((track_id, BaselineSkip::Gone));
                continue;
            };
            let already_original =
                !before.source_sha256.is_empty() && fingerprint.sha256 == before.source_sha256;
            let current = if already_original {
                before.doc.clone()
            } else {
                match Self::live_doc(&sandbox, &live_loc.0, &live_loc.1) {
                    Ok(doc) => doc,
                    Err(_) => {
                        files.blocked.push((track_id, BaselineSkip::Gone));
                        continue;
                    }
                }
            };
            let same_path = live_loc.0 == before.source_root && live_loc.1 == before.source_rel;
            let updates = if already_original {
                TagUpdates::new()
            } else {
                crate::publish::staging::restore_updates(&before.doc, &current, &live_loc.1)
            };
            // Files management generated for the track (a cover, an
            // `.lrc`) go too, while they still hold the bytes it wrote; a
            // cover file it replaced comes back over its own.
            let originals = cover_originals.remove(&track_id).unwrap_or_default();
            let mut removals = Vec::new();
            let mut put_back = Vec::new();
            let mut left = Vec::new();
            let generated = generated_by_track.remove(&track_id).unwrap_or_default();
            let mut settled = BTreeSet::new();
            for output in generated {
                let unchanged = sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                    .is_ok_and(|path| crate::publish::paths::holds(&path, &output.sha256));
                if !unchanged {
                    continue;
                }
                let place = (output.dest_root.clone(), output.dest_rel.clone());
                match originals.get(&place) {
                    None => removals.push(output),
                    Some(Some((sha256, size))) => {
                        put_back.push(
                            self.giving_back(&sandbox, &output, sha256, *size)
                                .map_err(publish_error)?,
                        );
                    }
                    // The original's bytes are gone: the cover stays.
                    Some(None) => left.push(output.dest_rel.clone()),
                }
                settled.insert(place);
            }
            // A kept original whose place holds no cover of ours (it moved
            // with the album, or someone removed or changed it) comes back
            // where nothing stands, and is listed where something else does.
            let mut unsettled: Vec<_> = originals
                .iter()
                .filter(|(place, _)| !settled.contains(*place))
                .collect();
            unsettled.sort();
            for ((root, rel), kept) in unsettled {
                let at = sandbox.resolve_no_symlink(root, rel);
                match (kept, at) {
                    (Some((sha256, _)), Ok(path))
                        if crate::publish::paths::holds(&path, sha256) => {}
                    (Some((sha256, size)), Ok(path))
                        if matches!(
                            std::fs::symlink_metadata(&path),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound
                        ) =>
                    {
                        put_back.push(GeneratedOutput {
                            dest_root: root.clone(),
                            dest_rel: rel.clone(),
                            sha256: sha256.clone(),
                            size: *size,
                            kind: crate::publish::OutputKind::Artwork,
                            replaces: None,
                            put_back: true,
                        });
                    }
                    _ => left.push(rel.clone()),
                }
            }
            // Restore sidecars recorded in `library_publish_sidecar_baselines`.
            let mut sidecars = Vec::new();
            for (sidecar, blob_present) in sidecar_originals.remove(&track_id).unwrap_or_default() {
                let src_key = crate::publish::paths::collision_key(
                    &sidecar.current_root,
                    &sidecar.current_rel,
                );
                if !claimed_sidecars.insert(src_key) {
                    continue;
                }
                let cur_path = sandbox
                    .resolve_no_symlink(&sidecar.current_root, &sidecar.current_rel)
                    .ok();
                let same_sidecar_path = sidecar.current_root == sidecar.original_root
                    && sidecar.current_rel == sidecar.original_rel;
                let dest_path = sandbox
                    .resolve_no_symlink(&sidecar.original_root, &sidecar.original_rel)
                    .ok();
                let free = dest_path.as_ref().is_some_and(|path| {
                    path.symlink_metadata().is_err()
                        || cur_path
                            .as_ref()
                            .is_some_and(|live| crate::publish::paths::same_file(live, path))
                        || freed_sidecar_paths.contains(path)
                        || freed_sidecar_paths
                            .iter()
                            .any(|freed| crate::publish::paths::same_file(freed, path))
                });
                match (&sidecar.blob_sha256, cur_path) {
                    (Some(blob_sha), Some(_)) if blob_present => {
                        let Ok(live_fp) = Self::live_fingerprint(
                            &sandbox,
                            &sidecar.current_root,
                            &sidecar.current_rel,
                        ) else {
                            left.push(sidecar.current_rel);
                            continue;
                        };
                        if same_sidecar_path && live_fp.sha256 == sidecar.original_sha256 {
                            continue;
                        }
                        if free {
                            sidecars.push(crate::publish::planner::SidecarPlan {
                                source_root: sidecar.current_root,
                                source_rel: sidecar.current_rel,
                                dest_root: sidecar.original_root,
                                dest_rel: sidecar.original_rel,
                                fingerprint: live_fp,
                                rewritten: Some(FileFingerprint {
                                    size: sidecar.original_size_bytes,
                                    sha256: blob_sha.clone(),
                                    stat: None,
                                }),
                            });
                        } else {
                            left.push(sidecar.current_rel);
                        }
                    }
                    (None, Some(path)) => {
                        if same_sidecar_path {
                            continue;
                        }
                        if crate::publish::paths::holds(&path, &sidecar.original_sha256) && free {
                            sidecars.push(crate::publish::planner::SidecarPlan {
                                source_root: sidecar.current_root,
                                source_rel: sidecar.current_rel,
                                dest_root: sidecar.original_root,
                                dest_rel: sidecar.original_rel,
                                fingerprint: FileFingerprint {
                                    size: sidecar.original_size_bytes,
                                    sha256: sidecar.original_sha256,
                                    stat: None,
                                },
                                rewritten: None,
                            });
                        } else {
                            left.push(sidecar.current_rel);
                        }
                    }
                    _ => left.push(sidecar.current_rel),
                }
            }
            let raw_header_restore = (!already_original)
                .then(|| before.raw_header_blob.clone())
                .flatten()
                .map(|snapshot| crate::publish::planner::RawHeaderRestore {
                    snapshot,
                    expected_source_sha256: before.source_sha256.clone(),
                });
            let mut capabilities = Vec::new();
            if !updates.is_empty() || raw_header_restore.is_some() {
                capabilities.push(Capability::Metadata);
            }
            if updates.pictures().is_some() {
                capabilities.push(Capability::Artwork);
            }
            if !sidecars.is_empty() {
                capabilities.push(Capability::Sidecars);
            }
            if !same_path {
                capabilities.push(if live_loc.0 == before.source_root {
                    Capability::SameRootMove
                } else {
                    Capability::CrossRootMove
                });
            }
            files.eligible.push(UndoFile {
                current: current.managed.named(),
                sidecars_left: left,
                plan: PlanItem {
                    track_id: track_id.clone(),
                    source_root: live_loc.0.clone(),
                    source_rel: live_loc.1.clone(),
                    dest_root: before.source_root.clone(),
                    dest_rel: before.source_rel.clone(),
                    kind: if same_path {
                        PlanKind::SamePath
                    } else {
                        PlanKind::Move
                    },
                    fingerprint: fingerprint.clone(),
                    identity: identity.clone(),
                    override_revision: override_of(&track_id),
                    capabilities,
                    format: *format,
                    managed_updates: updates,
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
        Ok(files)
    }
}

/// A track's kept original cover files by place (root, rel): the bytes'
/// hash and size, or `None` when the bytes are gone.
type CoverOriginals = HashMap<(String, String), Option<(String, u64)>>;

/// Per-file baseline blocks as a compact message.
fn baseline_blocks(blocked: &[(String, BaselineSkip)]) -> String {
    if blocked.is_empty() {
        return "no track has a saved original".to_owned();
    }
    blocked
        .iter()
        .map(|(track_id, skip)| match skip {
            BaselineSkip::Plan(block) => format!("{track_id} {}", baseline_block_label(block)),
            BaselineSkip::Gone => format!("{track_id} not_managed"),
            BaselineSkip::CopyMissing => format!("{track_id} copy_missing"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn baseline_block_label(block: &crate::publish::undo::BaselineBlock) -> &'static str {
    match block {
        crate::publish::undo::BaselineBlock::MissingBaseline => "missing_baseline",
        crate::publish::undo::BaselineBlock::MissingRoot => "missing_root",
        crate::publish::undo::BaselineBlock::FormatMismatch => "format_mismatch",
        crate::publish::undo::BaselineBlock::CurrentChanged => "current_changed",
        crate::publish::undo::BaselineBlock::IdentityChanged => "identity_changed",
        crate::publish::undo::BaselineBlock::OriginalOccupied => "original_occupied",
    }
}
