//! Inline single-album re-planning inside an open ready preview.
//!
//! Replaces one album's bundle rows atomically under an optimistic CAS lock on
//! `library_operation_jobs.row_revision`, re-checking cross-bundle destination
//! collisions against all other writable bundles, assigning fresh ordinals from
//! `MAX(ordinal) + 1` while preserving `bundle_ordinal`, and delta-updating
//! `summary_json` in `O(album tracks)`.

use std::collections::HashSet;
use std::path::Path;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy;

use super::duplicates::safe_relative;
use super::enrich::PlanEnrichmentMode;
use super::models::{
    DuplicateAction, Eligibility, ItemDiff, JobMode, ManagementError, PlannedAlbum, PlannedItem,
    RecycleFirst, ReplanAction, Selection, SelectionKind, Summary, album_will_fetch_on_apply,
    classify_album_bucket, classify_album_risk,
};
use super::planner::{self, ClaimedDestinations, PlanContext};
use super::profile::CompiledScripts;
use super::reasons::{self, ItemReason};
use super::selection::{self, AlbumScope};
use super::service::{Management, PREVIEW_EXPIRED, STALE_REVISION, expired_unapplied, stale};
use super::store;
use super::takeover;
use crate::jobs::{self, ManagementPhase, OperationState};
use crate::publish::planner::{CollisionGate, PlanKind};
use crate::publish::{PublishError, collision_key};
use crate::scan::models::EffectivePolicy;

/// Outcome of an inline single-album re-plan.
#[derive(Debug, Clone)]
pub struct ReplanAlbumResult {
    pub album: PlannedAlbum,
    pub summary: Summary,
    pub operation_row_revision: i64,
}

fn skipped_by_user_reason() -> ItemReason {
    ItemReason {
        code: "SKIPPED_BY_USER".to_owned(),
        message: "Skipped for this preview.".to_owned(),
        action: "Re-plan this album if you want to include it again.".to_owned(),
    }
}

fn multi_track_recycle_incoming_reason() -> ItemReason {
    ItemReason {
        code: "ALBUM_HAS_OTHER_TRACKS".to_owned(),
        message: "Recycling one file of a multi-track album is handled from per-track duplicate resolution.".to_owned(),
        action: "Use per-track duplicate resolution for that file, or pick another option.".to_owned(),
    }
}

impl Management {
    /// Re-plan a single album in place inside a ready preview job. Blocking.
    pub fn replan_preview_album(
        &self,
        job_id: &str,
        album_id: &str,
        expected_row_revision: i64,
        action: ReplanAction,
    ) -> Result<ReplanAlbumResult, ManagementError> {
        self.refuse_while_off()?;
        let validated_alternate = match &action {
            ReplanAction::CollisionResolution {
                action: DuplicateAction::KeepIncomingAlternate,
                alternate_relative_path,
            } => Some(safe_relative(
                alternate_relative_path.as_deref().unwrap_or_default(),
            )?),
            _ => None,
        };

        let snapshot = self.snapshot(job_id)?;
        let now = self.parts.clock.now_secs();
        if snapshot.job.row_revision != expected_row_revision {
            return Err(ManagementError::Refused(STALE_REVISION));
        }
        if snapshot.job_mode() != Some(JobMode::Preview) {
            return Err(stale("Only management previews can be edited inline."));
        }
        if snapshot.phase != ManagementPhase::Ready || snapshot.job.state != OperationState::Ready {
            return Err(stale("This preview is not ready to re-plan."));
        }
        if expired_unapplied(&snapshot, now) {
            return Err(ManagementError::Refused(PREVIEW_EXPIRED));
        }
        if snapshot.proposed_settings_revision.is_some() {
            return Err(stale(
                "Activation dry-run previews cannot be edited inline.",
            ));
        }

        let bundle_ordinal = self
            .parts
            .db
            .read_blocking("management.replan_find_bundle", |conn| {
                Ok::<_, ManagementError>(store::find_album_bundle(conn, job_id, album_id)?)
            })?
            .ok_or(ManagementError::NotFound(
                "That album is not in this preview.",
            ))?;

        let pinned_base = Self::pinned(&snapshot)?;
        let intent = snapshot.intent();
        let selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
        let snapshot_summary = snapshot.summary();
        let preview_was_wide = intent.direct_apply
            || matches!(
                selection.kind,
                SelectionKind::Roots | SelectionKind::Artists | SelectionKind::Filter
            )
            || (selection.kind == SelectionKind::Albums && selection.ids.len() > 1)
            || (snapshot_summary.bundle_count + snapshot_summary.organized_album_count) > 1;
        let skip_cross_bundle_collisions = matches!(action, ReplanAction::SkipAlbum);

        let mut new_items = match action {
            ReplanAction::SkipAlbum => {
                let existing =
                    self.parts
                        .db
                        .read_blocking("management.replan_skip_existing", |conn| {
                            Ok::<_, ManagementError>(store::bundle_items(
                                conn,
                                job_id,
                                bundle_ordinal,
                            )?)
                        })?;
                if existing.is_empty() {
                    return Err(ManagementError::NotFound(
                        "That album is not in this preview.",
                    ));
                }
                existing
                    .into_iter()
                    .map(|mut item| {
                        item.desired.plan = None;
                        item.desired.recycle_first = None;
                        item.desired.recycle_incoming = false;
                        item.dest_root = Some(item.source_root.clone());
                        item.dest_rel = Some(item.source_rel.clone());
                        item.eligibility = Eligibility::Eligible;
                        item.diff = ItemDiff::default();
                        item.facts.warnings.clear();
                        item.facts.blockers.clear();
                        item.facts.reason = Some(skipped_by_user_reason());
                        item.estimated_bytes = 0;
                        item
                    })
                    .collect()
            }
            ReplanAction::ReplanCurrentIdentity
            | ReplanAction::UseLocalTags
            | ReplanAction::OverrideExternalEdit
            | ReplanAction::NormalizeTags
            | ReplanAction::CollisionResolution { .. } => {
                let (scope, tracks) =
                    self.parts
                        .db
                        .read_blocking("management.replan_live_album", |conn| {
                            let (found_id, album_revision) = store::album_by_id_if_live(
                                conn, album_id,
                            )?
                            .ok_or(ManagementError::NotFound(
                                "That album is no longer in the library.",
                            ))?;
                            let scope = AlbumScope {
                                album_id: found_id,
                                album_revision,
                                track_ids: None,
                            };
                            let tracks = selection::tracks(conn, &scope)?;
                            Ok::<_, ManagementError>((scope, tracks))
                        })?;
                if tracks.is_empty() {
                    return Err(ManagementError::NotFound(
                        "That album has no indexed tracks.",
                    ));
                }

                let album_root_id = tracks[0].root_id.as_str();
                let mut pinned = pinned_base.for_root(album_root_id).clone();
                let mut wide = preview_was_wide;
                let mut force_local_tags = false;
                let mut run_hold_changed = false;
                let collision_action = match &action {
                    ReplanAction::ReplanCurrentIdentity => {
                        run_hold_changed = wide;
                        None
                    }
                    ReplanAction::UseLocalTags => {
                        pinned.profile.identity.unmatched_albums = UnmatchedAlbumsPolicy::LocalTags;
                        force_local_tags = true;
                        wide = false;
                        None
                    }
                    ReplanAction::OverrideExternalEdit => {
                        wide = false;
                        None
                    }
                    ReplanAction::NormalizeTags => {
                        pinned.profile.metadata.enabled = true;
                        pinned.profile.metadata.normalize_tags = true;
                        pinned.profile.organization.rename_enabled = false;
                        pinned.profile.organization.move_enabled = false;
                        pinned.profile.organization.move_sidecars = false;
                        wide = false;
                        None
                    }
                    ReplanAction::CollisionResolution { action, .. } => {
                        wide = false;
                        Some(*action)
                    }
                    ReplanAction::SkipAlbum => None,
                };

                let scripts = CompiledScripts::new(&pinned);
                let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
                    ManagementError::Conflict(format!("No library folder can be written: {error}"))
                })?;
                let registry = self.parts.core.live_registry();
                let enrichment_mode = if intent.fetch_online {
                    PlanEnrichmentMode::LiveFetch
                } else {
                    PlanEnrichmentMode::LocalCacheOnly
                };
                let override_external_edit = matches!(action, ReplanAction::OverrideExternalEdit);
                let target_root = if matches!(action, ReplanAction::NormalizeTags) {
                    None
                } else {
                    snapshot.target_root_id.as_deref()
                };
                let ctx = PlanContext {
                    parts: &self.parts,
                    pinned: &pinned,
                    scripts: &scripts,
                    sandbox: &sandbox,
                    registry: &registry,
                    target_root,
                    manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
                    tag_edit: intent.tag_edit.as_ref(),
                    job_id,
                    analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
                    wide,
                    activation_dry_run: false,
                    enrichment_mode,
                    persist_side_effects: true,
                    hash_source_files: true,
                    defer_unmanaged_hash: false,
                    force_local_tags,
                    persisted_blobs: std::sync::Mutex::default(),
                };

                if let Some(dup_action) = collision_action {
                    let mut items = planner::plan_album_raw(
                        &ctx,
                        &scope,
                        &tracks,
                        bundle_ordinal,
                        0,
                        true,
                        intent.edition.as_ref(),
                    )?;
                    if items.is_empty()
                        || !items
                            .iter()
                            .all(|item| item.eligibility == Eligibility::Blocked)
                    {
                        self.apply_inline_collision_resolution(
                            &ctx,
                            &mut items,
                            dup_action,
                            validated_alternate.as_deref(),
                        )?;
                        planner::finalize_album_plan(&ctx, album_id, &mut items)?;
                    }
                    items
                } else {
                    let before = if run_hold_changed {
                        self.parts.db.read_blocking(
                            "management.replan_state_revisions",
                            |conn| {
                                Ok::<_, ManagementError>(takeover::state_revisions(
                                    conn,
                                    std::slice::from_ref(&scope.album_id),
                                )?)
                            },
                        )?
                    } else {
                        Default::default()
                    };
                    let mut items = planner::plan_album(
                        &ctx,
                        &scope,
                        &tracks,
                        bundle_ordinal,
                        0,
                        true,
                        intent.edition.as_ref(),
                    )?;
                    if run_hold_changed {
                        self.hold_changed(album_id, job_id, &mut items, &before)?;
                    }
                    if override_external_edit {
                        for item in &mut items {
                            if item.eligibility.writes() {
                                if !item
                                    .facts
                                    .warnings
                                    .iter()
                                    .any(|w| w == reasons::TAKEN_OVER_WARNING)
                                {
                                    item.facts.warnings.push(
                                        "Applying this album will overwrite changes made outside DroppedNeedle."
                                            .to_owned(),
                                    );
                                }
                                if item.eligibility == Eligibility::Eligible {
                                    item.eligibility = Eligibility::Warning;
                                }
                            }
                        }
                    }
                    items
                }
            }
        };

        let cover_patterns = new_items
            .first()
            .map(|item| {
                pinned_base
                    .for_root(&item.source_root)
                    .profile
                    .artwork
                    .local_file_patterns
                    .clone()
            })
            .unwrap_or_else(|| pinned_base.profile.artwork.local_file_patterns.clone());
        let commit_now = self.parts.clock.now_secs();

        let (summary, operation_row_revision, meta, committed_items) = self
            .parts
            .db
            .write_blocking(Lane::Foreground, "management.replan_preview_album", |tx| {
                let current_snapshot = store::snapshot(tx, job_id)?.ok_or(
                    ManagementError::NotFound("This management job does not exist."),
                )?;
                if current_snapshot.job.row_revision != expected_row_revision {
                    return Err(ManagementError::Refused(STALE_REVISION));
                }
                if current_snapshot.job_mode() != Some(JobMode::Preview) {
                    return Err(stale("Only management previews can be edited inline."));
                }
                if current_snapshot.phase != ManagementPhase::Ready
                    || current_snapshot.job.state != OperationState::Ready
                {
                    return Err(stale("This preview is not ready to re-plan."));
                }
                if expired_unapplied(&current_snapshot, commit_now) {
                    return Err(ManagementError::Refused(PREVIEW_EXPIRED));
                }
                if current_snapshot.proposed_settings_revision.is_some() {
                    return Err(stale(
                        "Activation dry-run previews cannot be edited inline.",
                    ));
                }

                let old_items = store::bundle_items(tx, job_id, bundle_ordinal)?;
                if old_items.is_empty() {
                    return Err(ManagementError::NotFound(
                        "That album is not in this preview.",
                    ));
                }

                if !skip_cross_bundle_collisions {
                    let other_bundles =
                        store::other_writable_bundle_items(tx, job_id, bundle_ordinal)?;
                    let mut claimed = ClaimedDestinations::default();
                    for bundle_items in &other_bundles {
                        let other_patterns = bundle_items
                            .first()
                            .map(|item| {
                                &pinned_base
                                    .for_root(&item.source_root)
                                    .profile
                                    .artwork
                                    .local_file_patterns
                            })
                            .unwrap_or(&cover_patterns);
                        claimed.seed_bundle(other_patterns, bundle_items);
                    }
                    planner::resolve_preview_collisions(
                        &mut claimed,
                        &cover_patterns,
                        &mut new_items,
                    );
                }

                let next_ordinal = store::max_plan_ordinal(tx, job_id)? + 1;
                for (idx, item) in new_items.iter_mut().enumerate() {
                    item.ordinal = next_ordinal + idx as i64;
                    item.bundle_ordinal = bundle_ordinal;
                }

                store::delete_bundle_items(tx, job_id, bundle_ordinal)?;
                store::insert_items(tx, job_id, &current_snapshot, &new_items, commit_now)?;

                let mut summary = current_snapshot.summary();
                for old in &old_items {
                    summary.uncount(old);
                }
                for new in &new_items {
                    summary.count(new);
                }
                let delta = new_items.len() as i64 - old_items.len() as i64;
                summary.expanded_track_count = (summary.expanded_track_count + delta).max(0);
                let buckets = store::preview_album_bucket_counts(tx, job_id)?;
                summary.ready_bundle_count = buckets.ready;
                summary.needs_call_bundle_count = buckets.needs_call;
                summary.organized_bundle_count = buckets.organized;
                store::update_snapshot_summary(tx, job_id, &summary, commit_now)?;
                store::bump_plan_changed(tx, job_id)?;

                let updated_job = jobs::job(tx, job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))?;
                let meta = store::album_display_meta(tx, album_id)?;
                Ok::<_, ManagementError>((summary, updated_job.row_revision, meta, new_items))
            })?;

        let (title, album_artist_name, year, has_cover) = match meta {
            Some(meta) => (
                meta.title,
                meta.album_artist_name,
                meta.year,
                meta.has_cover,
            ),
            None => {
                let fallback = committed_items
                    .first()
                    .map(|item| item.source_rel.clone())
                    .unwrap_or_else(|| album_id.to_owned());
                (fallback, None, None, false)
            }
        };
        let bucket = classify_album_bucket(&committed_items);
        let risk = classify_album_risk(&committed_items);
        let will_fetch_on_apply = album_will_fetch_on_apply(&committed_items);

        Ok(ReplanAlbumResult {
            album: PlannedAlbum {
                bundle_ordinal,
                local_album_id: Some(album_id.to_owned()),
                title,
                album_artist_name,
                year,
                has_cover,
                bucket,
                risk,
                will_fetch_on_apply,
                items: committed_items,
            },
            summary,
            operation_row_revision,
        })
    }

    fn apply_inline_collision_resolution(
        &self,
        ctx: &PlanContext<'_>,
        items: &mut [PlannedItem],
        action: DuplicateAction,
        alternate_relative_path: Option<&str>,
    ) -> Result<(), ManagementError> {
        let all_plans: Vec<_> = items
            .iter()
            .filter_map(|item| item.desired.plan.clone())
            .collect();
        let freed = CollisionGate::collect_freed(ctx.sandbox, &all_plans, None);
        let mut seen = HashSet::new();
        let mut collided_indices: Vec<usize> = Vec::new();

        for (idx, item) in items.iter_mut().enumerate() {
            let Some(plan) = item.desired.plan.clone() else {
                if let (Some(root), Some(rel)) = (&item.dest_root, &item.dest_rel) {
                    seen.insert(collision_key(root, rel));
                }
                continue;
            };
            if !seen.insert(collision_key(&plan.dest_root, &plan.dest_rel)) {
                item.block(reasons::position_collision());
                continue;
            }
            if plan.kind == PlanKind::SamePath
                && plan.outputs.is_empty()
                && plan.sidecars.is_empty()
            {
                continue;
            }
            if plan.kind != PlanKind::SamePath {
                let excluded = ctx.registry.resolve(&plan.dest_root).is_none_or(|root| {
                    root.policy_for(&root.path.join(&plan.dest_rel)) == EffectivePolicy::Excluded
                });
                if excluded {
                    item.block(reasons::root_read_only());
                    continue;
                }
            }
            match CollisionGate::check_item_with_freed(ctx.sandbox, &plan, &freed) {
                Ok(()) => {}
                Err(PublishError::Collision(_)) => {
                    collided_indices.push(idx);
                }
                Err(error) => item.block(planner::path_reason_for(&error)),
            }
        }

        let total_items = items.len();
        let multi_collide = collided_indices.len() > 1;
        for idx in collided_indices {
            let item = &mut items[idx];
            match action {
                DuplicateAction::KeepExisting => {
                    item.desired.plan = None;
                    item.dest_root = Some(item.source_root.clone());
                    item.dest_rel = Some(item.source_rel.clone());
                    item.diff = ItemDiff::default();
                    item.facts
                        .warnings
                        .push("Both files stay where they are; nothing is written.".to_owned());
                    item.eligibility = Eligibility::Warning;
                }
                DuplicateAction::KeepIncomingAlternate => {
                    if multi_collide {
                        item.block(reasons::position_collision());
                        continue;
                    }
                    let alternate = alternate_relative_path.unwrap_or_default().to_owned();
                    let same_extension = Path::new(&alternate)
                        .extension()
                        .map(|ext| ext.to_ascii_lowercase())
                        == Path::new(&item.source_rel)
                            .extension()
                            .map(|ext| ext.to_ascii_lowercase());
                    if !same_extension {
                        item.block(ItemReason {
                            code: "PATH_INVALID".to_owned(),
                            message: "The other path must keep the file's extension.".to_owned(),
                            action: "Pick a name that ends like the file does.".to_owned(),
                        });
                    } else if let Some(plan) = item.desired.plan.as_mut() {
                        let old_key = collision_key(&plan.dest_root, &plan.dest_rel);
                        let new_key = collision_key(&plan.dest_root, &alternate);
                        let changed_key = new_key != old_key;
                        if changed_key && !seen.insert(new_key) {
                            item.block(reasons::position_collision());
                        } else {
                            if changed_key {
                                seen.remove(&old_key);
                            }
                            plan.dest_rel = alternate.clone();
                            plan.kind = if plan.source_root == plan.dest_root
                                && plan.source_rel == plan.dest_rel
                            {
                                PlanKind::SamePath
                            } else {
                                PlanKind::Move
                            };
                            item.dest_rel = Some(alternate);
                            item.diff.path_changed = plan.kind == PlanKind::Move;
                            planner::check_destination(ctx, item);
                        }
                    }
                }
                DuplicateAction::RecycleIncomingKeepExisting => {
                    if total_items > 1 {
                        item.block(multi_track_recycle_incoming_reason());
                        continue;
                    }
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
                DuplicateAction::RecycleExistingKeepIncoming => {
                    let Some(plan) = item.desired.plan.as_ref() else {
                        continue;
                    };
                    let dest_root = plan.dest_root.clone();
                    let dest_rel = plan.dest_rel.clone();
                    let existing = ctx
                        .sandbox
                        .resolve_no_symlink(&dest_root, &dest_rel)
                        .ok()
                        .and_then(|path| crate::publish::paths::hash_regular_file(&path).ok());
                    let Some(hashed) = existing else {
                        item.block(reasons::path_collision(false));
                        continue;
                    };
                    let tracked = self.parts.db.read_blocking(
                        "management.replan_collision_tracked",
                        |conn| {
                            Ok::<_, ManagementError>(store::lookup_track_at_path(
                                conn, &dest_root, &dest_rel,
                            )?)
                        },
                    )?;
                    match self.preflight_recycle_bin(&dest_root, hashed.size) {
                        Ok(bin) => {
                            item.desired.recycle_first = Some(RecycleFirst {
                                root_id: dest_root,
                                relative_path: dest_rel.clone(),
                                sha256: hashed.sha256,
                                local_track_id: tracked,
                            });
                            item.facts.warnings.push(format!(
                                "This file takes the place of {dest_rel}, which moves to the recycle bin at {} once this file is in place.",
                                bin.display()
                            ));
                            item.eligibility = Eligibility::Warning;
                        }
                        Err(reason) => item.block(reason),
                    }
                }
            }
        }
        Ok(())
    }
}
