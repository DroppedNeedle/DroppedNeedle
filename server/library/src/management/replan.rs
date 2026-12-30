//! Inline single-album re-planning inside an open ready preview.
//!
//! Replaces one album's bundle rows atomically under an optimistic CAS lock on
//! `library_operation_jobs.row_revision`, re-checking cross-bundle destination
//! collisions against all other writable bundles, assigning fresh ordinals from
//! `MAX(ordinal) + 1` while preserving `bundle_ordinal`, and delta-updating
//! `summary_json` in `O(album tracks)`.

use std::collections::HashSet;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy;

use super::duplicates::{
    apply_alternate_destination, apply_keep_existing, check_alternate_extension,
    hash_existing_file, safe_relative,
};
use super::enrich::LiveSources;
use super::models::{
    DuplicateAction, Eligibility, ItemDiff, JobIntent, JobMode, ManagementError, PinnedProfile,
    PlannedAlbum, PlannedItem, ReplanAction, Selection, SelectionKind, Summary,
    album_will_fetch_on_apply, classify_album_bucket, classify_album_risk,
};
use super::planner::{self, ClaimedDestinations, PlanContext};
use super::profile::CompiledScripts;
use super::reasons::{self, ItemReason};
use super::selection::{self, AlbumScope};
use super::service::{
    Management, ManagementParts, PREVIEW_EXPIRED, STALE_REVISION, expired_unapplied, stale,
};
use super::store::{self, Snapshot};
use super::takeover;
use crate::jobs::{self, ManagementPhase, OperationState};
use crate::publish::planner::{CollisionGate, PlanKind};
use crate::publish::{PublishError, Sandbox, collision_key};
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;

/// Outcome of an inline single-album re-plan.
#[derive(Debug, Clone)]
pub struct ReplanAlbumResult {
    pub album: PlannedAlbum,
    pub summary: Summary,
    pub operation_row_revision: i64,
}

/// What planning one album of a stored preview again owns: its folder's
/// pinned rules and their scripts, the publish sandbox and the live
/// folder registry. [`Self::context`] lends them to a plan.
pub(super) struct Replanner {
    pinned: PinnedProfile,
    scripts: CompiledScripts,
    sandbox: Sandbox,
    registry: RootRegistry,
}

impl Replanner {
    /// Plan as the stored preview did: its folder, tag edit and job, at
    /// `wide`, asking `live` sources live and hashing every file.
    pub(super) fn context<'a>(
        &'a self,
        parts: &'a ManagementParts,
        snapshot: &'a Snapshot,
        intent: &'a JobIntent,
        wide: bool,
        live: LiveSources,
    ) -> PlanContext<'a> {
        PlanContext {
            parts,
            pinned: &self.pinned,
            scripts: &self.scripts,
            sandbox: &self.sandbox,
            registry: &self.registry,
            target_root: snapshot.target_root_id.as_deref(),
            manage_unconfirmed: planner::manage_unconfirmed(parts),
            tag_edit: intent.tag_edit.as_ref(),
            job_id: &snapshot.job.id,
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            wide,
            activation_dry_run: false,
            live,
            persist_side_effects: true,
            hash_source_files: true,
            defer_unmanaged_hash: false,
            force_local_tags: false,
            persisted_blobs: std::sync::Mutex::default(),
            folders: std::sync::Mutex::default(),
        }
    }
}

/// Whether a stored preview was a wide one: more than one album, or a
/// folder, an artist or a filter whatever it held.
pub(super) fn preview_was_wide(snapshot: &Snapshot) -> Result<bool, ManagementError> {
    let selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
    let summary = snapshot.summary();
    Ok(snapshot.intent().direct_apply
        || matches!(
            selection.kind,
            SelectionKind::Roots | SelectionKind::Artists | SelectionKind::Filter
        )
        || (selection.kind == SelectionKind::Albums && selection.ids.len() > 1)
        || (summary.bundle_count + summary.organized_album_count) > 1)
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
        message: "Moving an incoming file to the recycle bin is only available when the album has a single track.".to_owned(),
        action: "Keep the existing file, pick an alternate path, or replace the existing file instead.".to_owned(),
    }
}

impl Management {
    pub(super) fn replanner(&self, pinned: PinnedProfile) -> Result<Replanner, ManagementError> {
        Ok(Replanner {
            scripts: CompiledScripts::new(&pinned),
            pinned,
            sandbox: self
                .parts
                .publishing
                .publish_sandbox()
                .map_err(super::reasons::sandbox_conflict)?,
            registry: self.parts.core.live_registry(),
        })
    }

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
        if snapshot.phase != ManagementPhase::Ready
            || snapshot.job.state != OperationState::Ready
            || snapshot.staging_cursor.is_some()
        {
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
        let preview_was_wide = preview_was_wide(&snapshot)?;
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

                let replanner = self.replanner(pinned)?;
                let live = if intent.fetch_online {
                    LiveSources::ALL
                } else {
                    LiveSources::NONE
                };
                let override_external_edit = matches!(action, ReplanAction::OverrideExternalEdit);
                let ctx = PlanContext {
                    target_root: if matches!(action, ReplanAction::NormalizeTags) {
                        None
                    } else {
                        snapshot.target_root_id.as_deref()
                    },
                    force_local_tags,
                    ..replanner.context(&self.parts, &snapshot, &intent, wide, live)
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

        let prepare_replan =
            |tx: &rusqlite::Transaction<'_>,
             new_items: &mut [PlannedItem]|
             -> Result<(store::Snapshot, Vec<PlannedItem>, i64), ManagementError> {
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
                    || current_snapshot.staging_cursor.is_some()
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
                    planner::resolve_preview_collisions(&mut claimed, &cover_patterns, new_items);
                }
                let next_ordinal = store::max_plan_ordinal(tx, job_id)? + 1;
                for (idx, item) in new_items.iter_mut().enumerate() {
                    item.ordinal = next_ordinal + idx as i64;
                    item.bundle_ordinal = bundle_ordinal;
                }
                Ok((current_snapshot, old_items, next_ordinal))
            };
        let apply_summary_items = |current_snapshot: &store::Snapshot,
                                   old_items: &[PlannedItem],
                                   new_items: &[PlannedItem]| {
            let mut summary = current_snapshot.summary();
            for old in old_items {
                summary.uncount(old);
            }
            for new in new_items {
                summary.count(new);
            }
            let delta = new_items.len() as i64 - old_items.len() as i64;
            summary.expanded_track_count = (summary.expanded_track_count + delta).max(0);
            summary
        };
        let write_summary_buckets = |tx: &rusqlite::Transaction<'_>,
                                     mut summary: Summary|
         -> Result<
            (Summary, i64, Option<store::AlbumDisplayMeta>),
            ManagementError,
        > {
            let buckets = store::preview_album_bucket_counts(tx, job_id)?;
            summary.ready_bundle_count = buckets.ready;
            summary.needs_call_bundle_count = buckets.needs_call;
            summary.organized_bundle_count = buckets.organized;
            summary.deferred_bundle_count = buckets.deferred;
            summary.deferred_no_change_bundle_count = buckets.deferred_no_change;
            store::update_snapshot_summary(tx, job_id, &summary, commit_now)?;
            store::bump_plan_changed(tx, job_id)?;
            let updated_job = jobs::job(tx, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))?;
            let meta = store::album_display_meta(tx, album_id)?;
            Ok((summary, updated_job.row_revision, meta))
        };

        let single_tx_out = if new_items.len() * 2 <= store::PLAN_ITEM_CHUNK_SIZE {
            self.parts.db.write_blocking(
                Lane::Foreground,
                "management.replan_preview_album",
                |tx| {
                    let (current_snapshot, old_items, _) = prepare_replan(tx, &mut new_items)?;
                    if old_items.len() + new_items.len() > store::PLAN_ITEM_CHUNK_SIZE {
                        return Ok::<_, ManagementError>(None);
                    }
                    store::delete_bundle_items(tx, job_id, bundle_ordinal)?;
                    store::insert_items(tx, job_id, &current_snapshot, &new_items, commit_now)?;
                    let summary = apply_summary_items(&current_snapshot, &old_items, &new_items);
                    write_summary_buckets(tx, summary).map(Some)
                },
            )?
        } else {
            None
        };

        let (summary, operation_row_revision, meta, committed_items) = if let Some((
            summary,
            row_revision,
            meta,
        )) = single_tx_out
        {
            (summary, row_revision, meta, new_items)
        } else {
            // Two-phase out-of-band staging on Lane::Background while holding
            // the preview in `state = 'queued', phase = 'ready'` with a bumped
            // `row_revision`: phase 1 (`replan:`) inserts replacement rows at
            // `ordinal >= next_ordinal`; phase 2 (`replan_swap:`) deletes old
            // rows `< next_ordinal` in `<= 500`-row chunks and restores `Ready`
            // on the final delete transaction.
            let mut active_guard = self.parts.active_staged.enter(job_id);
            let (staged_snap, old_items, next_ordinal, held_revision, stage_cursor) = self
                .parts
                .db
                .write_blocking(Lane::Background, "management.replan_preview_album", |tx| {
                    let (current_snapshot, old_items, next_ordinal) =
                        prepare_replan(tx, &mut new_items)?;
                    if !jobs::hold_ready_for_replan(tx, job_id, commit_now)? {
                        return Err(stale("This preview is not ready to re-plan."));
                    }
                    let held_revision = jobs::job(tx, job_id)?
                        .ok_or(ManagementError::NotFound(
                            "This management job does not exist.",
                        ))?
                        .row_revision;
                    let stage_cursor = store::replan_staging_cursor(
                        &self.parts.boot_id,
                        bundle_ordinal,
                        next_ordinal,
                    );
                    store::set_staging_cursor(tx, job_id, Some(&stage_cursor))?;
                    let first_end = store::PLAN_ITEM_CHUNK_SIZE.min(new_items.len());
                    store::insert_items(
                        tx,
                        job_id,
                        &current_snapshot,
                        &new_items[..first_end],
                        commit_now,
                    )?;
                    Ok::<_, ManagementError>((
                        current_snapshot,
                        old_items,
                        next_ordinal,
                        held_revision,
                        stage_cursor,
                    ))
                })?;

            let rollback_stage = |db: &droppedneedle_kernel::db::Db| -> bool {
                loop {
                    let deleted = db.write_blocking(
                        Lane::Background,
                        "management.replan_preview_rollback",
                        |tx| {
                            if !store::has_replan_hold(tx, job_id, held_revision, &stage_cursor)? {
                                return Ok::<_, ManagementError>(0);
                            }
                            Ok(store::delete_bundle_items_from_chunk(
                                tx,
                                job_id,
                                bundle_ordinal,
                                next_ordinal,
                                store::PLAN_ITEM_CHUNK_SIZE,
                                &stage_cursor,
                            )?)
                        },
                    );
                    match deleted {
                        Ok(count) if count < store::PLAN_ITEM_CHUNK_SIZE => break,
                        Ok(_) => {}
                        Err(error) => {
                            tracing::warn!(%error, job_id, bundle_ordinal, "failed to delete staged replan chunk during rollback");
                            return false;
                        }
                    }
                }
                if let Err(error) = db.write_blocking(
                    Lane::Background,
                    "management.replan_preview_rollback_restore",
                    |tx| {
                        if store::has_replan_hold(tx, job_id, held_revision, &stage_cursor)?
                            && jobs::restore_ready_after_replan(
                                tx,
                                job_id,
                                &stage_cursor,
                                commit_now,
                            )?
                        {
                            store::swap_staging_cursor(tx, job_id, &stage_cursor, None)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                ) {
                    tracing::warn!(%error, job_id, bundle_ordinal, "failed to roll back staged preview replan");
                    return false;
                }
                true
            };

            for start in
                (store::PLAN_ITEM_CHUNK_SIZE..new_items.len()).step_by(store::PLAN_ITEM_CHUNK_SIZE)
            {
                let end = (start + store::PLAN_ITEM_CHUNK_SIZE).min(new_items.len());
                let chunk = &new_items[start..end];
                let step = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.replan_preview_album",
                    |tx| {
                        if !store::has_replan_hold(tx, job_id, held_revision, &stage_cursor)? {
                            return Ok::<_, ManagementError>(false);
                        }
                        store::insert_items(tx, job_id, &staged_snap, chunk, commit_now)?;
                        Ok(true)
                    },
                );
                match step {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(stale("This preview changed while re-planning."));
                    }
                    Err(error) => {
                        if !rollback_stage(&self.parts.db) {
                            active_guard.mark_unsettled();
                        }
                        return Err(error);
                    }
                }
            }

            let swap_cursor =
                store::replan_swap_cursor(&self.parts.boot_id, bundle_ordinal, next_ordinal);
            let swapped_summary = apply_summary_items(&staged_snap, &old_items, &new_items);
            let mut started_swap = false;
            let final_out = loop {
                let first_swap = !started_swap;
                let step = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.replan_preview_swap",
                    |tx| {
                        let expected_cursor = if first_swap {
                            stage_cursor.as_str()
                        } else {
                            swap_cursor.as_str()
                        };
                        if !store::has_replan_hold(tx, job_id, held_revision, expected_cursor)? {
                            return Ok::<_, ManagementError>(Err(stale(
                                "This preview changed while re-planning.",
                            )));
                        }
                        if first_swap {
                            if !store::swap_staging_cursor(
                                tx,
                                job_id,
                                &stage_cursor,
                                Some(&swap_cursor),
                            )? {
                                return Ok(Err(stale("This preview changed while re-planning.")));
                            }
                            store::update_snapshot_summary(
                                tx,
                                job_id,
                                &swapped_summary,
                                commit_now,
                            )?;
                        }
                        store::delete_bundle_items_before_chunk(
                            tx,
                            job_id,
                            bundle_ordinal,
                            next_ordinal,
                            store::PLAN_ITEM_CHUNK_SIZE,
                            &swap_cursor,
                        )?;
                        if store::has_bundle_items_before(tx, job_id, bundle_ordinal, next_ordinal)?
                        {
                            return Ok(Ok(None));
                        }
                        if !jobs::restore_ready_after_replan(tx, job_id, &swap_cursor, commit_now)?
                        {
                            return Ok(Err(stale("This preview changed while re-planning.")));
                        }
                        store::swap_staging_cursor(tx, job_id, &swap_cursor, None)?;
                        let done = write_summary_buckets(tx, swapped_summary.clone())?;
                        Ok(Ok(Some(done)))
                    },
                );
                match step {
                    Ok(Ok(Some(done))) => break done,
                    Ok(Ok(None)) => started_swap = true,
                    Ok(Err(err)) => return Err(err),
                    Err(error) => {
                        if !first_swap || !rollback_stage(&self.parts.db) {
                            active_guard.mark_unsettled();
                        }
                        return Err(error);
                    }
                }
            };
            (final_out.0, final_out.1, final_out.2, new_items)
        };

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
                item.block(reasons::position_collision(Some(&plan.dest_rel)));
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
                Err(PublishError::Collision(detail)) => {
                    if let Some(folder) = &detail.folder_case {
                        item.block(reasons::folder_case_collision(
                            &folder.wanted,
                            &folder.existing,
                        ));
                    } else {
                        collided_indices.push(idx);
                    }
                }
                Err(error) => item.block(planner::path_reason_for(&error, Some(&plan.dest_rel))),
            }
        }

        let total_items = items.len();
        let multi_collide = collided_indices.len() > 1;
        for idx in collided_indices {
            let item = &mut items[idx];
            match action {
                DuplicateAction::KeepExisting => apply_keep_existing(item),
                DuplicateAction::KeepIncomingAlternate => {
                    if multi_collide {
                        let dest_rel = item.dest_rel.clone();
                        item.block(reasons::position_collision(dest_rel.as_deref()));
                        continue;
                    }
                    let alternate = alternate_relative_path.unwrap_or_default().to_owned();
                    if let Err(reason) = check_alternate_extension(&alternate, &item.source_rel) {
                        item.block(reason);
                    } else if let Some(plan) = item.desired.plan.as_ref() {
                        let old_key = collision_key(&plan.dest_root, &plan.dest_rel);
                        let new_key = collision_key(&plan.dest_root, &alternate);
                        let changed_key = new_key != old_key;
                        if changed_key && !seen.insert(new_key) {
                            item.block(reasons::position_collision(Some(&alternate)));
                        } else {
                            if changed_key {
                                seen.remove(&old_key);
                            }
                            apply_alternate_destination(ctx, item, alternate);
                        }
                    }
                }
                DuplicateAction::RecycleIncomingKeepExisting => {
                    if total_items > 1 {
                        item.block(multi_track_recycle_incoming_reason());
                        continue;
                    }
                    let kept = item
                        .desired
                        .plan
                        .as_ref()
                        .map(|plan| (plan.dest_root.clone(), plan.dest_rel.clone()));
                    self.apply_recycle_incoming_plan(item, kept);
                }
                DuplicateAction::RecycleExistingKeepIncoming => {
                    let Some(plan) = item.desired.plan.as_ref() else {
                        continue;
                    };
                    let dest_root = plan.dest_root.clone();
                    let dest_rel = plan.dest_rel.clone();
                    let Some(hashed) = hash_existing_file(ctx.sandbox, &dest_root, &dest_rel)
                    else {
                        item.block(reasons::path_collision(false, Some(&dest_rel)));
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
                    self.apply_recycle_existing_plan(item, dest_root, dest_rel, hashed, tracked);
                }
            }
        }
        Ok(())
    }
}
