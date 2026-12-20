//! A file a preview could not place because another file already sits
//! at its destination. The administrator picks what to do: keep the
//! existing file (nothing moves), or put the incoming file at another
//! path next to it, or let one replace the other (the replaced file goes
//! to the recycle bin). Each is a small preview of its own, applied
//! (and undone) like any other. Files are never overwritten.

use std::path::Path;

use super::models::{
    DuplicateAction, DuplicateIntent, Eligibility, ItemDiff, ItemFilter, JobIntent, JobMode,
    ManagementError, Origin, PlannedItem, PreviewHandle, RecycleFirst, Selection, SelectionKind,
    Summary,
};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts};
use super::reasons::ItemReason;
use super::selection;
use super::service::{JobSpec, Management, Refused, expired_unapplied, stale};
use super::store::{self, Snapshot};
use crate::publish::planner::PlanKind;
use crate::removal::{MutationError, NO_RECYCLE_BIN, RECYCLE_BIN_UNKNOWN, REMOVAL_CHANGED};

/// A request to settle one blocked file.
pub struct DuplicateRequest {
    pub intent: DuplicateIntent,
    pub expected_source_row_revision: i64,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    pub idempotency_key: String,
}

fn duplicate_changed() -> ItemReason {
    ItemReason {
        code: "DUPLICATE_CHANGED".to_owned(),
        message: "The file or the one in its way changed since the preview.".to_owned(),
        action: "Make a new preview of the album, then settle the clash again.".to_owned(),
    }
}

fn case_only_clash() -> ItemReason {
    ItemReason {
        code: "CASE_ONLY_CLASH".to_owned(),
        message: "The file in the way has the same name in different letter case, so it cannot be replaced in place."
            .to_owned(),
        action: "Keep both files, or rename one of them yourself, then make a new preview of the album."
            .to_owned(),
    }
}

fn album_moves_too() -> ItemReason {
    ItemReason {
        code: "ALBUM_MOVES".to_owned(),
        message: "The rest of this album moves to a new folder too, and an album is never split between folders."
            .to_owned(),
        action: "Keep both files, or move the file in the way yourself, then make a new preview of the whole album."
            .to_owned(),
    }
}

/// The preview a clash came from was never applied and is past its
/// expiry, so its plan may be cleared.
const SOURCE_EXPIRED: &str = "The preview this file came from expired.";
const SOURCE_EXPIRED_ACTION: &str = "Make a new preview of the album, then settle the clash again.";

fn source_expired() -> ItemReason {
    ItemReason {
        code: "SOURCE_PREVIEW_EXPIRED".to_owned(),
        message: SOURCE_EXPIRED.to_owned(),
        action: SOURCE_EXPIRED_ACTION.to_owned(),
    }
}

fn nothing_to_place() -> ItemReason {
    ItemReason {
        code: "NO_CHANGE".to_owned(),
        message: "This file already sits where the profile wants it, so there is nothing to place."
            .to_owned(),
        action: "Keep both files, or make a new preview of the album.".to_owned(),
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
    /// Start a preview that settles one blocked file. Blocking.
    pub fn create_duplicate_preview(
        &self,
        request: DuplicateRequest,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        if request.idempotency_key.trim().is_empty() {
            return Err(ManagementError::Invalid(
                "A request key is required.".to_owned(),
            ));
        }
        let mut intent = request.intent;
        if intent.action == DuplicateAction::KeepIncomingAlternate {
            let raw = intent
                .alternate_relative_path
                .as_deref()
                .unwrap_or_default();
            intent.alternate_relative_path = Some(safe_relative(raw)?);
        }
        let source = self.snapshot(&intent.source_job_id)?;
        if !matches!(
            source.job.state.as_str(),
            "ready" | "succeeded" | "stopped" | "failed"
        ) {
            return Err(stale(
                "The preview this file came from is still running. Wait for it to finish.",
            ));
        }
        if expired_unapplied(&source, self.parts.clock.now_secs()) {
            return Err(stale(&format!("{SOURCE_EXPIRED} {SOURCE_EXPIRED_ACTION}")));
        }
        if source.job.row_revision != request.expected_source_row_revision {
            return Err(stale(
                "The preview this file came from changed since the page loaded. Reload the page and try again.",
            ));
        }
        let item = self.source_item(&source, intent.source_plan_item_ordinal)?;
        let track_id = item.track_id.clone().ok_or(ManagementError::NotFound(
            "That file is not in the preview.",
        ))?;
        let stored = self.settings()?;
        let registry = self.check_revisions(
            &stored,
            &request.expected_settings_revision,
            &request.expected_policy_revision,
        )?;
        if source.settings_revision != crate::management::settings::settings_revision(&stored) {
            return Err(stale(
                "Library Management settings changed since that preview. Make a new preview first.",
            ));
        }
        let pinned = Self::pinned(&source)?;
        let selection = Selection {
            kind: SelectionKind::Tracks,
            ids: vec![track_id],
            catalog_filter: None,
        };
        self.start_job(JobSpec {
            mode: JobMode::DuplicateResolution,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key: Some(&request.idempotency_key),
            revisions: profile::revisions(&stored, &pinned, registry.fingerprint()),
            selection_json: serde_json::to_string(&selection)?,
            pinned: &pinned,
            target_root_id: source.target_root_id.as_deref(),
            linked_job_id: Some(&source.job.id),
            intent: JobIntent {
                duplicate: Some(intent),
                ..JobIntent::default()
            },
            proposed_settings_revision: None,
            retention_hours: stored.preview_retention_hours,
        })
    }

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
    /// the recycle bin for the incoming file's root.
    pub(super) fn apply_recycle_incoming_plan(&self, item: &mut PlannedItem) {
        let bytes_needed = item
            .desired
            .plan
            .as_ref()
            .map_or(item.estimated_bytes, |plan| plan.fingerprint.size);
        match self.preflight_recycle_bin(&item.source_root, bytes_needed) {
            Ok(bin) => {
                item.desired.plan = None;
                item.desired.recycle_incoming = true;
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

    fn source_item(
        &self,
        source: &Snapshot,
        ordinal: i64,
    ) -> Result<super::models::PlannedItem, ManagementError> {
        let page = self
            .parts
            .db
            .read_blocking("management.source_item", |conn| {
                Ok::<_, ManagementError>(store::items_page(
                    conn,
                    &source.job.id,
                    ordinal - 1,
                    1,
                    &ItemFilter::default(),
                )?)
            })?;
        page.items
            .into_iter()
            .find(|item| item.ordinal == ordinal)
            .ok_or(ManagementError::NotFound(
                "That file is not in the preview.",
            ))
    }

    /// Whether the rest of the album of the source preview's item
    /// `ordinal` moves to a new folder.
    fn album_moves(&self, source: &Snapshot, ordinal: i64) -> Result<bool, ManagementError> {
        let blocked_one = self.source_item(source, ordinal)?;
        let siblings = self
            .parts
            .db
            .read_blocking("management.duplicate_siblings", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(
                    conn,
                    &source.job.id,
                    blocked_one.bundle_ordinal,
                )?)
            })?;
        Ok(siblings.iter().any(|sibling| {
            sibling.ordinal != blocked_one.ordinal
                && (sibling.diff.path_changed
                    || sibling
                        .dest_rel
                        .as_ref()
                        .is_some_and(|dest| dest != &sibling.source_rel))
        }))
    }

    /// Plan the settled file: fresh from the profile, then given the
    /// destination the chosen action asks for.
    pub(super) fn plan_duplicate(
        &self,
        snapshot: &Snapshot,
        worker: &str,
    ) -> Result<Option<Summary>, ManagementError> {
        let intent = snapshot
            .intent()
            .duplicate
            .ok_or_else(|| ManagementError::Store("duplicate job has no request".to_owned()))?;
        let selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
        let pinned = Self::pinned(snapshot)?;
        let scripts = CompiledScripts::new(&pinned);
        let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
            ManagementError::Conflict(format!("No library folder can be written: {error}"))
        })?;
        let registry = self.parts.core.live_registry();
        let ctx = PlanContext {
            parts: &self.parts,
            pinned: &pinned,
            scripts: &scripts,
            sandbox: &sandbox,
            registry: &registry,
            target_root: snapshot.target_root_id.as_deref(),
            manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
            tag_edit: None,
            job_id: &snapshot.job.id,
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            wide: false,
            activation_dry_run: false,
            live: super::enrich::LiveSources::ALL,
            persist_side_effects: true,
            hash_source_files: true,
            defer_unmanaged_hash: false,
            force_local_tags: false,
            persisted_blobs: std::sync::Mutex::default(),
            folders: std::sync::Mutex::default(),
        };
        let albums = self
            .parts
            .db
            .read_blocking("management.duplicate_albums", |conn| {
                selection::albums(conn, &selection)
            })?;
        let Some(scope) = albums.first() else {
            return Ok(Some(Summary::default()));
        };
        let tracks = self
            .parts
            .db
            .read_blocking("management.duplicate_tracks", |conn| {
                selection::tracks(conn, scope)
            })?;
        let Some(track) = tracks.first() else {
            return Ok(Some(Summary::default()));
        };
        let mut item = planner::plan_one(&ctx, scope, track, 0)?;
        let existing_there = sandbox
            .resolve_no_symlink(&intent.existing_root_id, &intent.existing_relative_path)
            .is_ok_and(|path| path.symlink_metadata().is_ok());
        let still_clashes = item.dest_root.as_deref() == Some(intent.existing_root_id.as_str())
            && item.dest_rel.as_deref().is_some_and(|rel| {
                crate::publish::collision_key(&intent.existing_root_id, rel)
                    == crate::publish::collision_key(
                        &intent.existing_root_id,
                        &intent.existing_relative_path,
                    )
            });
        if item.eligibility.writes() && (!existing_there || !still_clashes) {
            item.block(duplicate_changed());
        }
        // Placing this one file must not split its album: when the rest
        // of the album moves too, only keeping both (or recycling the new
        // file) is allowed here.
        let places_incoming = matches!(
            intent.action,
            DuplicateAction::KeepIncomingAlternate | DuplicateAction::RecycleExistingKeepIncoming
        );
        if item.eligibility.writes() && places_incoming {
            let source = self.snapshot(&intent.source_job_id)?;
            if expired_unapplied(&source, self.parts.clock.now_secs()) {
                // Its plan may be cleared, so whether the rest of the
                // album moves can no longer be told.
                item.block(source_expired());
            } else if self.album_moves(&source, intent.source_plan_item_ordinal)? {
                item.block(album_moves_too());
            }
        }
        if item.eligibility.writes() {
            match intent.action {
                DuplicateAction::KeepExisting => apply_keep_existing(&mut item),
                DuplicateAction::KeepIncomingAlternate => {
                    let alternate = intent.alternate_relative_path.clone().unwrap_or_default();
                    if let Err(reason) = check_alternate_extension(&alternate, &item.source_rel) {
                        item.block(reason);
                    } else if item.desired.plan.is_some() {
                        apply_alternate_destination(&ctx, &mut item, alternate);
                    } else {
                        item.block(nothing_to_place());
                    }
                }
                DuplicateAction::RecycleIncomingKeepExisting => {
                    self.apply_recycle_incoming_plan(&mut item);
                }
                DuplicateAction::RecycleExistingKeepIncoming => {
                    // The file in the way goes to the recycle bin first;
                    // this file then takes its place.
                    let existing = hash_existing_file(
                        &sandbox,
                        &intent.existing_root_id,
                        &intent.existing_relative_path,
                    );
                    let tracked =
                        self.parts
                            .db
                            .read_blocking("management.duplicate_tracked", |conn| {
                                Ok::<_, ManagementError>(store::lookup_track_at_path(
                                    conn,
                                    &intent.existing_root_id,
                                    &intent.existing_relative_path,
                                )?)
                            })?;
                    let named_other = intent
                        .existing_local_track_id
                        .as_ref()
                        .is_some_and(|expected| tracked.as_ref() != Some(expected));
                    // The new file takes the exact path of the one it
                    // replaces; a name that differs only in letter case
                    // is two files, settled by hand.
                    let same_name =
                        item.dest_rel.as_deref() == Some(intent.existing_relative_path.as_str());
                    match (item.desired.plan.is_some(), existing) {
                        (true, Some(_)) if !same_name => item.block(case_only_clash()),
                        (true, Some(hashed)) if !named_other => {
                            self.apply_recycle_existing_plan(
                                &mut item,
                                intent.existing_root_id.clone(),
                                intent.existing_relative_path.clone(),
                                hashed,
                                tracked,
                            );
                        }
                        (false, _) => item.block(nothing_to_place()),
                        _ => item.block(duplicate_changed()),
                    }
                }
            }
        }
        let mut summary = Summary {
            bundle_count: 1,
            selected_item_count: Some(1),
            expanded_track_count: 1,
            ..Summary::default()
        };
        summary.count(&item);
        if !self.keep_items(snapshot, worker, std::slice::from_ref(&item))? {
            return Ok(None);
        }
        Ok(Some(summary))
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
