//! Collision-resolution primitives used by inline preview re-planning
//! ([`super::replan`]) and apply. When a planned destination is already
//! occupied, the administrator picks what to do: keep the existing file
//! (nothing moves), place the incoming file at an alternate path, or move
//! one file to the recycle bin. Files are never overwritten.

use std::path::Path;

use super::models::{Eligibility, ItemDiff, ManagementError, PlannedItem, RecycleFirst};
use super::planner::{self, PlanContext};
use super::reasons::ItemReason;
use super::service::{Management, Refused};
use super::store::Snapshot;
use crate::publish::planner::PlanKind;
use crate::removal::{MutationError, NO_RECYCLE_BIN, RECYCLE_BIN_UNKNOWN, REMOVAL_CHANGED};

fn duplicate_changed() -> ItemReason {
    ItemReason {
        code: "DUPLICATE_CHANGED".to_owned(),
        message: "The file or the one in its way changed since the preview.".to_owned(),
        action: "Make a new preview of the album, then settle the clash again.".to_owned(),
    }
}

/// A recycle-bin refusal during apply as a worker refusal, keeping busy
/// and unknown-bin conditions retryable.
fn apply_recycle_refused(error: MutationError) -> Refused {
    match error {
        MutationError::Conflict(reason) if reason.code == REMOVAL_CHANGED.code => {
            Refused::Reason(duplicate_changed())
        }
        MutationError::Conflict(reason) if reason.code == RECYCLE_BIN_UNKNOWN => {
            Refused::Busy(ManagementError::BinsUnknown(reason))
        }
        MutationError::Conflict(reason) | MutationError::Files(reason) => {
            Refused::Reason(ItemReason {
                code: reason.code.to_owned(),
                message: reason.message.to_owned(),
                action: reason.action.to_owned(),
            })
        }
        MutationError::NotFound(_) => Refused::Reason(duplicate_changed()),
        MutationError::Busy(cause) => Refused::Busy(ManagementError::Busy(cause)),
        MutationError::Store(cause) => {
            tracing::error!(%cause, "duplicate recycle failed");
            Refused::Reason(ItemReason {
                code: "RECYCLE_FAILED".to_owned(),
                message: "The file could not be moved to the recycle bin.".to_owned(),
                action: "Try again later.".to_owned(),
            })
        }
    }
}

fn no_recycle_bin_reason(root_id: &str) -> ItemReason {
    ItemReason {
        code: NO_RECYCLE_BIN.code.to_owned(),
        message: format!(
            "Library folder '{root_id}' has no usable recycle bin, so files cannot be moved to the bin."
        ),
        action: NO_RECYCLE_BIN.action.to_owned(),
    }
}

/// A plain relative path inside a library folder, or why not.
pub(super) fn safe_relative(raw: &str) -> Result<String, ManagementError> {
    let trimmed = raw.trim().trim_start_matches('/');
    let bad = trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(ManagementError::Invalid(
            "The other path must be a plain path inside the library folder.".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Apply `DuplicateAction::KeepExisting`: leave both files in place.
pub(super) fn apply_keep_existing(item: &mut PlannedItem) {
    item.desired.plan = None;
    item.dest_root = Some(item.source_root.clone());
    item.dest_rel = Some(item.source_rel.clone());
    item.diff = ItemDiff::default();
    item.facts
        .warnings
        .push("Both files stay where they are; nothing is written.".to_owned());
    item.eligibility = Eligibility::Warning;
}

/// Check that `alternate` keeps the file extension of `source_rel` (ASCII
/// case-insensitive), returning the user-facing refusal reason otherwise.
pub(super) fn check_alternate_extension(
    alternate: &str,
    source_rel: &str,
) -> Result<(), ItemReason> {
    let same_extension = Path::new(alternate)
        .extension()
        .map(|ext| ext.to_ascii_lowercase())
        == Path::new(source_rel)
            .extension()
            .map(|ext| ext.to_ascii_lowercase());
    if same_extension {
        Ok(())
    } else {
        Err(ItemReason {
            code: "PATH_INVALID".to_owned(),
            message: "The other path must keep the file's extension.".to_owned(),
            action: "Pick a name that ends like the file does.".to_owned(),
        })
    }
}

/// Retarget an item's plan to `alternate` and run the destination checks.
pub(super) fn apply_alternate_destination(
    ctx: &PlanContext<'_>,
    item: &mut PlannedItem,
    alternate: String,
) {
    if let Some(plan) = item.desired.plan.as_mut() {
        plan.dest_rel = alternate.clone();
        plan.kind = if plan.source_root == plan.dest_root && plan.source_rel == plan.dest_rel {
            PlanKind::SamePath
        } else {
            PlanKind::Move
        };
        item.dest_rel = Some(alternate);
        item.diff.path_changed = plan.kind == PlanKind::Move;
        planner::check_destination(ctx, item);
    }
}

/// Hash the existing regular file at `(root_id, rel)` without following symlinks.
pub(super) fn hash_existing_file(
    sandbox: &crate::publish::Sandbox,
    root_id: &str,
    rel: &str,
) -> Option<crate::publish::paths::Hashed> {
    sandbox
        .resolve_no_symlink(root_id, rel)
        .ok()
        .and_then(|path| crate::publish::paths::hash_regular_file(&path).ok())
}

impl Management {
    /// Apply `RecycleIncomingKeepExisting` inside the management worker by
    /// publishing a removal bundle under `bundle_id` (with full scan
    /// exclusion, durable journal, crash recovery, and idempotency).
    pub(super) fn apply_recycle_incoming(
        &self,
        snapshot: &Snapshot,
        items: &[super::models::PlannedItem],
        bundle_id: &str,
    ) -> Result<crate::publish::session::AppliedBundle, Refused> {
        let [item] = items else {
            return Err(super::reasons::not_scheduled().into());
        };
        if !item.desired.recycle_incoming {
            return Err(super::reasons::not_scheduled().into());
        }
        let Some(track_id) = item.track_id.as_deref() else {
            return Err(duplicate_changed().into());
        };
        let actor = snapshot
            .job
            .requested_by_user_id
            .clone()
            .unwrap_or_default();
        self.parts
            .mutations
            .recycle_duplicate_bundle(
                track_id,
                (&item.source_root, &item.source_rel),
                &item.fingerprint,
                &actor,
                bundle_id,
            )
            .map_err(apply_recycle_refused)?;
        if let Some((root_id, relative_path)) = &item.desired.kept_in_place {
            self.parts
                .mutations
                .holders_follow_copy(track_id, (root_id, relative_path))
                .map_err(apply_recycle_refused)?;
        }
        Ok(crate::publish::session::AppliedBundle {
            bundle_id: bundle_id.to_owned(),
            outcome: crate::publish::PublishOutcome::Committed,
            files: Vec::new(),
        })
    }

    /// Verify that `root_id` has a usable recycle bin with enough free space
    /// (including 64 MiB headroom) for `bytes_needed`. Walks ancestors without
    /// stepping past broken symlinks or non-directory blockers.
    pub(super) fn preflight_recycle_bin(
        &self,
        root_id: &str,
        bytes_needed: u64,
    ) -> Result<std::path::PathBuf, ItemReason> {
        let bin = self
            .parts
            .mutations
            .bin_for(root_id)
            .ok_or_else(|| no_recycle_bin_reason(root_id))?;
        let mut probe_dir = None;
        for ancestor in bin.ancestors() {
            match std::fs::symlink_metadata(ancestor) {
                Ok(meta) if meta.file_type().is_dir() => {
                    probe_dir = Some(ancestor.to_path_buf());
                    break;
                }
                Ok(meta)
                    if meta.file_type().is_symlink()
                        && std::fs::metadata(ancestor).is_ok_and(|target| target.is_dir()) =>
                {
                    probe_dir = Some(ancestor.to_path_buf());
                    break;
                }
                Ok(_) => return Err(no_recycle_bin_reason(root_id)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(no_recycle_bin_reason(root_id)),
            }
        }
        let probe_dir = probe_dir.ok_or_else(|| no_recycle_bin_reason(root_id))?;
        let free = crate::adapters::free_bytes_for(&probe_dir)
            .map_err(|_| no_recycle_bin_reason(root_id))?;
        let required = bytes_needed.saturating_add(droppedneedle_kernel::disk::DISK_FULL_BELOW);
        if free < required {
            return Err(super::reasons::insufficient_space());
        }
        Ok(bin)
    }

    /// Plan `DuplicateAction::RecycleIncomingKeepExisting` after preflighting
    /// the recycle bin for the incoming file's root. `kept` is the root and
    /// path of the file in its way.
    pub(super) fn apply_recycle_incoming_plan(
        &self,
        item: &mut PlannedItem,
        kept: Option<(String, String)>,
    ) {
        let bytes_needed = item
            .desired
            .plan
            .as_ref()
            .map_or(item.estimated_bytes, |plan| plan.fingerprint.size);
        match self.preflight_recycle_bin(&item.source_root, bytes_needed) {
            Ok(bin) => {
                item.desired.plan = None;
                item.desired.recycle_incoming = true;
                item.desired.kept_in_place = kept;
                item.dest_root = None;
                item.dest_rel = None;
                item.diff = ItemDiff::default();
                item.diff.path_changed = true;
                item.facts.warnings.push(format!(
                    "This file moves to the recycle bin at {}; the file in its way stays.",
                    bin.display()
                ));
                item.eligibility = Eligibility::Warning;
            }
            Err(reason) => item.block(reason),
        }
    }

    /// Plan `DuplicateAction::RecycleExistingKeepIncoming` after the existing
    /// file has been hashed and its tracked row looked up.
    pub(super) fn apply_recycle_existing_plan(
        &self,
        item: &mut PlannedItem,
        existing_root_id: String,
        existing_relative_path: String,
        hashed: crate::publish::paths::Hashed,
        tracked: Option<String>,
    ) {
        match self.preflight_recycle_bin(&existing_root_id, hashed.size) {
            Ok(bin) => {
                item.facts.warnings.push(format!(
                    "This file takes the place of {existing_relative_path}, which moves to the recycle bin at {} once this file is in place.",
                    bin.display()
                ));
                item.desired.recycle_first = Some(RecycleFirst {
                    root_id: existing_root_id,
                    relative_path: existing_relative_path,
                    sha256: hashed.sha256,
                    local_track_id: tracked,
                });
                item.eligibility = Eligibility::Warning;
            }
            Err(reason) => item.block(reason),
        }
    }

    /// Give the publisher the file a duplicate resolution replaces: it
    /// is set aside under the publish journal, recycled to a fresh bin
    /// entry after commit, and put back if the publish unwinds.
    /// While no bin is known (Library Management's settings or a download
    /// folder's cannot be read, or the configured bin cannot be reached)
    /// the job waits as it does for a busy database.
    pub(super) fn plan_replacements(
        &self,
        items: &[super::models::PlannedItem],
        plans: &mut [crate::publish::PlanItem],
    ) -> Result<(), Refused> {
        let mutations = &self.parts.mutations;
        for item in items {
            let Some(first) = &item.desired.recycle_first else {
                continue;
            };
            let Some(track_id) = item.track_id.as_deref() else {
                continue;
            };
            let recycle_to = bin_entry(mutations, &first.root_id, &first.relative_path)?;
            for plan in plans.iter_mut().filter(|plan| plan.track_id == track_id) {
                plan.replaces = Some(crate::publish::Replacement {
                    sha256: first.sha256.clone(),
                    track_id: first.local_track_id.clone(),
                    recycle_to: recycle_to.display().to_string(),
                });
            }
        }
        Ok(())
    }

    /// Give each generated file that replaces one (a cover the edition's
    /// archive cover replaces, or Undo bringing the old one back) a fresh
    /// bin entry for the file it replaces, in every kind of run. It waits
    /// and refuses as a duplicate's replacement does.
    pub(super) fn plan_output_bins(
        &self,
        plans: &mut [crate::publish::PlanItem],
    ) -> Result<(), Refused> {
        let mutations = &self.parts.mutations;
        for plan in plans.iter_mut() {
            for output in &mut plan.outputs {
                let Some(replaced) = output.replaces.as_mut() else {
                    continue;
                };
                replaced.recycle_to = bin_entry(mutations, &output.dest_root, &output.dest_rel)?
                    .display()
                    .to_string();
            }
        }
        Ok(())
    }
}

/// A fresh recycle-bin entry for the file at `rel` in library folder
/// `root_id`. While no bin is known the job waits; a folder with no usable
/// bin refuses only its own album, and the job moves on.
fn bin_entry(
    mutations: &crate::removal::Mutations,
    root_id: &str,
    rel: &str,
) -> Result<std::path::PathBuf, Refused> {
    let name = Path::new(rel)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match mutations.recycle_entry(root_id, &name) {
        Ok(entry) => entry,
        Err(MutationError::Conflict(reason)) if reason.code == NO_RECYCLE_BIN.code => {
            return Err(Refused::Reason(ItemReason {
                code: "RECYCLE_FAILED".to_owned(),
                message: format!(
                    "{rel}'s library folder has no usable recycle bin, so it cannot be replaced."
                ),
                action: "Make the folder's .recycle a plain folder, or keep both files.".to_owned(),
            }));
        }
        Err(MutationError::Conflict(reason)) if reason.code == RECYCLE_BIN_UNKNOWN => {
            return Err(Refused::Busy(ManagementError::BinsUnknown(reason)));
        }
        Err(MutationError::Conflict(reason)) => {
            return Err(Refused::Busy(ManagementError::Busy(
                reason.message.to_owned(),
            )));
        }
        Err(error) => return Err(Refused::Busy(ManagementError::Busy(error.to_string()))),
    }
    .ok_or_else(|| {
        Refused::Reason(ItemReason {
            code: "RECYCLE_FAILED".to_owned(),
            message: format!("No recycle bin is available for {rel}, so it cannot be replaced."),
            action: "Set a recycle bin in Library Management, or keep both files.".to_owned(),
        })
    })
}
