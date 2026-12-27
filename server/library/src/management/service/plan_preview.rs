//! Chunked single-snapshot preview planning over album selections.

use std::collections::HashMap;

use droppedneedle_kernel::db::{CancelFlag, Lane};

use super::super::enrich::LiveSources;
use super::super::models::{
    AlbumBucket, Eligibility, JobIntent, ManagementError, Origin, Selection, SelectionKind,
    Summary, TagEditMode, TagScope, classify_album_bucket,
};
use super::super::organized::{self, AppliedScripts, FileAt, RecordMode};
use super::super::planner::{self, PlanContext};
use super::super::profile::{self, CompiledScripts};
use super::super::reasons::{self, ItemReason};
use super::super::selection;
use super::super::store::{self, Snapshot};
use super::super::takeover;
use super::{Management, RootOrganizedPins};
use crate::jobs;

/// Albums a preview leaves out as organized between two checks for a
/// pause or stop.
const ORGANIZED_CHECKPOINT: i64 = 100;

impl Management {
    pub(super) fn plan_preview(
        &self,
        snapshot: &Snapshot,
        worker: &str,
    ) -> Result<Option<Summary>, ManagementError> {
        const PROGRESS_ALBUM_BATCH: i64 = 5;
        const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

        let pinned = Self::pinned(snapshot)?;
        let intent = planning_intent(snapshot)?;
        let mut selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
        let is_activation_dry_run =
            intent.activation_root_id.is_some() || snapshot.proposed_settings_revision.is_some();
        let enforce_enabled = (selection.kind == SelectionKind::Roots
            || intent.enforce_enabled_roots)
            && !is_activation_dry_run;
        let live_settings = if enforce_enabled {
            self.readable_settings()
        } else {
            None
        };
        if selection.kind == SelectionKind::Roots
            && let Some(stored) = live_settings.as_ref()
        {
            selection
                .ids
                .retain(|root_id| profile::root_assignment(stored, root_id).enabled);
        }
        let default_scripts = CompiledScripts::new(&pinned);
        let root_scripts: std::collections::HashMap<String, CompiledScripts> = pinned
            .root_profiles
            .iter()
            .map(|(root_id, rp)| (root_id.clone(), CompiledScripts::new(rp)))
            .collect();
        let sandbox = self
            .parts
            .publishing
            .publish_sandbox()
            .map_err(reasons::sandbox_conflict)?;
        let registry = self.parts.core.live_registry();
        let prefer_local_cover_art = self.parts.settings.prefer_local_cover_art();
        let default_org_pins = RootOrganizedPins::from_pinned(&pinned, prefer_local_cover_art);
        let root_org_pins: std::collections::HashMap<String, RootOrganizedPins> = pinned
            .root_profiles
            .iter()
            .map(|(root_id, rp)| {
                (
                    root_id.clone(),
                    RootOrganizedPins::from_pinned(rp, prefer_local_cover_art),
                )
            })
            .collect();
        let stale = intent
            .stale_rules_only
            .then(|| self.stale_rules_album_ids())
            .transpose()?;
        let albums = self
            .parts
            .db
            .read_blocking("management.preview_albums", |conn| {
                let mut scopes = selection::albums(conn, &selection)?;
                if let Some(stale) = stale.as_ref() {
                    scopes.retain(|scope| stale.contains(&scope.album_id));
                }
                Ok::<_, ManagementError>(scopes)
            })?;
        let total_albums = albums.len() as i64;
        self.parts
            .db
            .write_blocking(Lane::Background, "management.planning_total", |tx| {
                jobs::set_planning_total(
                    tx,
                    &snapshot.job.id,
                    worker,
                    total_albums,
                    self.parts.clock.now_secs(),
                )?;
                Ok::<_, ManagementError>(())
            })?;
        let person = snapshot.origin == Origin::Manual.as_str();
        let is_tag_edit = intent.tag_edit.is_some();
        let live = if is_tag_edit {
            if intent.fetch_online {
                LiveSources::ALL
            } else {
                LiveSources::NONE
            }
        } else if !person || intent.fetch_online || intent.direct_apply {
            LiveSources::ALL
        } else {
            LiveSources::NONE
        };
        let mut ctx = PlanContext {
            parts: &self.parts,
            pinned: &pinned,
            scripts: &default_scripts,
            sandbox: &sandbox,
            registry: &registry,
            target_root: snapshot.target_root_id.as_deref(),
            manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
            tag_edit: intent.tag_edit.as_ref(),
            job_id: &snapshot.job.id,
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            // A folder, an artist or a filter is wide whatever it holds
            // today; albums or tracks are wide once they span two albums.
            // Direct organize always enforces wide safety gates even for one album.
            // Explicit tag edits never take wide hold gates (read-only roots are
            // skipped upfront when building multi-album genre edits).
            wide: !is_tag_edit
                && (intent.direct_apply
                    || albums
                        .iter()
                        .map(|scope| scope.album_id.as_str())
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        > 1
                    || matches!(
                        selection.kind,
                        SelectionKind::Roots | SelectionKind::Artists | SelectionKind::Filter
                    )),
            activation_dry_run: is_activation_dry_run,
            live,
            persist_side_effects: true,
            hash_source_files: true,
            defer_unmanaged_hash: true,
            force_local_tags: false,
            persisted_blobs: std::sync::Mutex::default(),
            folders: std::sync::Mutex::default(),
        };
        let album_tag_edit = intent.tag_edit.as_ref().is_some_and(|edit| {
            edit.fields
                .iter()
                .any(|field| field.subject_kind == TagScope::Album)
        });
        let picked: usize = albums
            .iter()
            .filter_map(|scope| scope.track_ids.as_ref().map(Vec::len))
            .sum();
        // A preview of one album always reads it, so previewing an album by
        // itself still writes over changes made outside the app.
        let skip_organized = intent.skip_organized && ctx.wide;
        let mut applied_scripts = AppliedScripts::default();
        let mut claimed = planner::ClaimedDestinations::default();
        let mut summary = Summary::default();
        let mut ordinal = 0;
        let mut planned_albums: i64 = 0;
        let mut flushed_albums: i64 = 0;
        let mut last_progress_flush = std::time::Instant::now();
        let has_disabled_track = |tracks: &[selection::CatalogTrack]| -> bool {
            live_settings.as_ref().is_some_and(|stored| {
                tracks
                    .iter()
                    .any(|track| !profile::root_assignment(stored, &track.root_id).enabled)
            })
        };
        const PREVIEW_CHUNK: usize = 250;
        let capture_before_plan =
            !is_activation_dry_run && !is_tag_edit && (skip_organized || intent.direct_apply);
        let held = ctx.wide && person;
        for (chunk_idx, scope_chunk) in albums.chunks(PREVIEW_CHUNK).enumerate() {
            let chunk_base = chunk_idx * PREVIEW_CHUNK;
            let chunk_album_ids: Vec<String> =
                scope_chunk.iter().map(|s| s.album_id.clone()).collect();
            let tracks_by_album = self.parts.db.read_long(
                "management.preview_tracks",
                &CancelFlag::never(),
                |conn| selection::tracks_for_albums(conn, &chunk_album_ids),
            )?;

            let mut resolved: Vec<(
                usize,
                &selection::AlbumScope,
                Option<selection::AlbumScope>,
                Vec<selection::CatalogTrack>,
            )> = Vec::with_capacity(scope_chunk.len());
            for (offset, scope) in scope_chunk.iter().enumerate() {
                let bundle_ordinal = chunk_base + offset;
                let all_album_tracks = tracks_by_album
                    .get(&scope.album_id)
                    .cloned()
                    .unwrap_or_default();
                let mut tracks = all_album_tracks.clone();
                if let Some(picked) = &scope.track_ids {
                    tracks.retain(|track| picked.contains(&track.id));
                }
                if tracks.is_empty() || has_disabled_track(&tracks) {
                    resolved.push((bundle_ordinal, scope, None, Vec::new()));
                    continue;
                }
                let album_root_id = &tracks[0].root_id;
                let album_pinned = pinned.for_root(album_root_id);
                let album_organizes = album_pinned.profile.organization.rename_enabled
                    || album_pinned.profile.organization.move_enabled
                    || snapshot.target_root_id.is_some()
                    || album_tag_edit;
                if album_organizes && scope.track_ids.is_some() {
                    if all_album_tracks.is_empty() || has_disabled_track(&all_album_tracks) {
                        resolved.push((bundle_ordinal, scope, None, Vec::new()));
                        continue;
                    }
                    let expanded = selection::AlbumScope {
                        album_id: scope.album_id.clone(),
                        album_revision: scope.album_revision,
                        track_ids: None,
                    };
                    resolved.push((bundle_ordinal, scope, Some(expanded), all_album_tracks));
                } else {
                    resolved.push((bundle_ordinal, scope, None, tracks));
                }
            }

            let active_album_ids: Vec<String> = resolved
                .iter()
                .filter(|(_, _, _, tracks)| !tracks.is_empty())
                .map(|(_, scope, expanded, _)| expanded.as_ref().unwrap_or(scope).album_id.clone())
                .collect();
            let active_track_ids: Vec<String> = resolved
                .iter()
                .flat_map(|(_, _, _, tracks)| tracks.iter().map(|t| t.id.clone()))
                .collect();

            type PreviewPreload = (
                Option<organized::PreloadedOrganized>,
                Option<organized::PreloadedBeforePlan>,
            );
            let (mut state_revs_by_album, preloaded_org): (
                HashMap<String, HashMap<String, i64>>,
                Vec<PreviewPreload>,
            ) = if (skip_organized || capture_before_plan || held) && !active_album_ids.is_empty() {
                self.parts.db.read_long(
                    "management.preview_organized",
                    &CancelFlag::never(),
                    |conn| {
                        let chunk_overrides = if skip_organized || capture_before_plan {
                            store::load_overrides_for_albums(
                                conn,
                                &active_album_ids,
                                &active_track_ids,
                            )?
                        } else {
                            store::OverridesBatch::default()
                        };
                        let state_revs = if capture_before_plan || held {
                            takeover::state_revisions_by_album(conn, &active_album_ids)?
                        } else {
                            HashMap::new()
                        };
                        let mut out = Vec::with_capacity(resolved.len());
                        for (_, scope, expanded, tracks) in &resolved {
                            if tracks.is_empty() {
                                out.push((None, None));
                                continue;
                            }
                            let eff = expanded.as_ref().unwrap_or(scope);
                            let at: Vec<FileAt<'_>> = tracks
                                .iter()
                                .map(|track| FileAt {
                                    track_id: &track.id,
                                    root_id: &track.root_id,
                                    relative_path: &track.relative_path,
                                })
                                .collect();
                            let album_org_pins = root_org_pins
                                .get(&tracks[0].root_id)
                                .unwrap_or(&default_org_pins)
                                .as_pins(snapshot.target_root_id.as_deref());
                            let org = if skip_organized {
                                organized::read_organized_on(
                                    conn,
                                    &eff.album_id,
                                    &at,
                                    &album_org_pins,
                                    &chunk_overrides,
                                    &mut applied_scripts,
                                    store::TrackState::last_run_succeeded,
                                )?
                            } else {
                                None
                            };
                            let before = if capture_before_plan {
                                let states =
                                    state_revs.get(&eff.album_id).cloned().unwrap_or_default();
                                Some(organized::read_before_plan_on(
                                    conn,
                                    &eff.album_id,
                                    &at,
                                    &chunk_overrides,
                                    states,
                                )?)
                            } else {
                                None
                            };
                            out.push((org, before));
                        }
                        Ok::<_, ManagementError>((state_revs, out))
                    },
                )?
            } else {
                (
                    HashMap::new(),
                    resolved.iter().map(|_| (None, None)).collect(),
                )
            };

            for ((bundle_ordinal, scope, expanded, tracks), (org_snap, preloaded_before)) in
                resolved.into_iter().zip(preloaded_org)
            {
                if tracks.is_empty() {
                    planned_albums += 1;
                    if planned_albums - flushed_albums >= PROGRESS_ALBUM_BATCH
                        || last_progress_flush.elapsed() >= PROGRESS_INTERVAL
                    {
                        self.flush_planning_progress(
                            &snapshot.job.id,
                            worker,
                            planned_albums,
                            &summary,
                        )?;
                        flushed_albums = planned_albums;
                        last_progress_flush = std::time::Instant::now();
                    }
                    continue;
                }
                let effective_scope = expanded.as_ref().unwrap_or(scope);
                let album_root_id = tracks[0].root_id.clone();
                let album_pinned = pinned.for_root(&album_root_id);
                let album_scripts = root_scripts.get(&album_root_id).unwrap_or(&default_scripts);
                let album_org_pins = root_org_pins
                    .get(&album_root_id)
                    .unwrap_or(&default_org_pins)
                    .as_pins(snapshot.target_root_id.as_deref());
                let at: Vec<FileAt<'_>> = tracks
                    .iter()
                    .map(|track| FileAt {
                        track_id: &track.id,
                        root_id: &track.root_id,
                        relative_path: &track.relative_path,
                    })
                    .collect();
                if skip_organized
                    && org_snap.as_ref().is_some_and(|snap| {
                        organized::eval_organized(
                            &at,
                            snap,
                            &album_org_pins,
                            &sandbox,
                            &applied_scripts,
                            store::TrackState::last_run_succeeded,
                        )
                        .is_some()
                    })
                {
                    summary.organized_album_count += 1;
                    summary.organized_file_count += tracks.len() as i64;
                    planned_albums += 1;
                    if planned_albums - flushed_albums >= PROGRESS_ALBUM_BATCH
                        || last_progress_flush.elapsed() >= PROGRESS_INTERVAL
                    {
                        self.flush_planning_progress(
                            &snapshot.job.id,
                            worker,
                            planned_albums,
                            &summary,
                        )?;
                        flushed_albums = planned_albums;
                        last_progress_flush = std::time::Instant::now();
                    }
                    // Albums left out store nothing, so pausing, stopping
                    // and the lease are seen to here.
                    if summary.organized_album_count % ORGANIZED_CHECKPOINT == 0
                        && (self.checkpoint(&snapshot.job.id, worker)?
                            || !self.heartbeat(&snapshot.job.id, worker)?)
                    {
                        return Ok(None);
                    }
                    continue;
                }
                let before_plan = preloaded_before
                    .map(|preloaded| organized::finish_before_plan(preloaded, &at, &sandbox));
                let before = if held {
                    before_plan
                        .as_ref()
                        .map(|bp| bp.states.clone())
                        .unwrap_or_else(|| {
                            state_revs_by_album
                                .remove(&effective_scope.album_id)
                                .unwrap_or_default()
                        })
                } else {
                    Default::default()
                };
                ctx.pinned = album_pinned;
                ctx.scripts = album_scripts;
                let mut items = planner::plan_album(
                    &ctx,
                    effective_scope,
                    &tracks,
                    bundle_ordinal as i64,
                    ordinal,
                    person,
                    intent.edition.as_ref(),
                )?;
                if is_tag_edit
                    && intent.tag_edit.as_ref().is_some_and(|edit| {
                        edit.mode == TagEditMode::ResetCanonical
                            && edit.fields.iter().any(|field| field.field_name == "genre")
                    })
                    && items.iter().any(|item| {
                        item.eligibility.writes()
                            && item
                                .diff
                                .deferred_sources
                                .iter()
                                .any(|source| source == "listenbrainz")
                    })
                {
                    let reason = ItemReason {
                        code: "SOURCES_DEFERRED".to_owned(),
                        message: "ListenBrainz genres could not be loaded right now, so the saved genre override was kept."
                            .to_owned(),
                        action: "Try again shortly or turn off ListenBrainz in your genre sources."
                            .to_owned(),
                    };
                    for item in &mut items {
                        if item.eligibility.writes() {
                            item.block(reason.clone());
                        }
                    }
                }
                if held {
                    self.hold_changed(
                        &effective_scope.album_id,
                        &snapshot.job.id,
                        &mut items,
                        &before,
                    )?;
                }
                planner::resolve_preview_collisions(
                    &mut claimed,
                    &album_pinned.profile.artwork.local_file_patterns,
                    &mut items,
                );
                claimed.seed_bundle(&album_pinned.profile.artwork.local_file_patterns, &items);
                // An album this plan leaves exactly as it is counts as organized
                // from now on, so files already right (organized before, by v2
                // or by another tool) are read once, not by every wide preview.
                // Unconfirmed activation dry runs preview proposed settings and
                // must never mark albums organized.
                if !is_activation_dry_run
                    && !is_tag_edit
                    && let Some(before_plan) = &before_plan
                {
                    let record_mode = if intent.direct_apply {
                        RecordMode::DirectApply
                    } else if intent.stale_rules_only {
                        RecordMode::Review
                    } else {
                        RecordMode::Preview
                    };
                    let recorded = self.record_organized(
                        &effective_scope.album_id,
                        &at,
                        &items,
                        before_plan,
                        &album_org_pins,
                        &snapshot.job.id,
                        &sandbox,
                        record_mode,
                    )?;
                    if !recorded {
                        self.advance_folder_artwork_hash(
                            &effective_scope.album_id,
                            &at,
                            &items,
                            before_plan,
                            &album_org_pins,
                        )?;
                    }
                }
                ordinal += items.len() as i64;
                summary.bundle_count += 1;
                let has_deferred = !items.iter().any(|item| {
                    matches!(item.eligibility, Eligibility::Blocked | Eligibility::Stale)
                }) && items
                    .iter()
                    .any(|item| !item.diff.deferred_sources.is_empty());
                match classify_album_bucket(&items) {
                    AlbumBucket::Ready => summary.ready_bundle_count += 1,
                    AlbumBucket::NeedsCall => summary.needs_call_bundle_count += 1,
                    AlbumBucket::Organized => {
                        summary.organized_bundle_count += 1;
                        if has_deferred {
                            summary.deferred_no_change_bundle_count += 1;
                        }
                    }
                }
                if has_deferred {
                    summary.deferred_bundle_count += 1;
                }
                for item in &items {
                    summary.count(item);
                }
                planned_albums += 1;
                let should_flush = planned_albums == total_albums
                    || planned_albums - flushed_albums >= PROGRESS_ALBUM_BATCH
                    || last_progress_flush.elapsed() >= PROGRESS_INTERVAL;
                let progress = should_flush.then_some((planned_albums, &summary));
                if !self.keep_items_with_progress(snapshot, worker, &items, progress)? {
                    return Ok(None);
                }
                if should_flush {
                    flushed_albums = planned_albums;
                    last_progress_flush = std::time::Instant::now();
                }
            }
        }
        if flushed_albums < planned_albums {
            self.flush_planning_progress(&snapshot.job.id, worker, planned_albums, &summary)?;
        }
        summary.selected_item_count = Some(if picked > 0 {
            picked as i64
        } else {
            summary.item_count
        });
        summary.expanded_track_count = summary.item_count;
        Ok(Some(summary))
    }
}

/// The intent a preview plans with. One that does not read is the
/// default, as v2 rows are, except for an edition's tag write: planning
/// that without its edition could write another one, so the job fails.
fn planning_intent(snapshot: &Snapshot) -> Result<JobIntent, ManagementError> {
    match serde_json::from_str(&snapshot.intent_json) {
        Ok(intent) => Ok(intent),
        Err(error) if snapshot.intent_json.contains("\"edition\"") => Err(ManagementError::Store(
            format!("edition tag write's intent unreadable: {error}"),
        )),
        Err(_) => Ok(JobIntent::default()),
    }
}
