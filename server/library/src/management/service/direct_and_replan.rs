//! Manual preview apply, subset replanning, and chunked direct organize.

use droppedneedle_kernel::db::{CancelFlag, Lane};

use super::super::models::{
    ApplySelection, JobIntent, JobMode, MAX_SELECTION_IDS, ManagementError, Origin, PreviewHandle,
    Selection, SelectionKind, TagEditMode,
};
use super::super::organized::{self, AppliedScripts, FileAt};
use super::super::profile;
use super::super::reasons;
use super::super::selection;
use super::super::store;
use super::{
    ApplyRequest, DirectOrganizeHandle, DirectOrganizeRequest, JobSpec, Management,
    PREVIEW_EXPIRED, RootOrganizedPins, filter_enabled_roots, refuse_activation, stale,
};
use crate::jobs::{self, ManagementPhase, OperationJob, OperationKind, OperationState};

/// Which subset of albums to carry into a fresh preview from an existing job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplanSubsetKind {
    Failed,
    Blocked,
}

impl ReplanSubsetKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }
}

impl Management {
    /// Queue a ready preview's albums for writing, for the person who
    /// asked for the preview, with its token. Blocking.
    pub fn apply(
        &self,
        job_id: &str,
        request: ApplyRequest,
        actor: &str,
    ) -> Result<OperationJob, ManagementError> {
        if !request.confirmation {
            return Err(ManagementError::Invalid(
                "Confirm that you want these files changed before applying.".to_owned(),
            ));
        }
        if request.idempotency_key.trim().is_empty() {
            return Err(ManagementError::Invalid(
                "An apply request key is required.".to_owned(),
            ));
        }
        let normalized_selection = request.selection.unwrap_or_default().normalize()?;
        self.refuse_while_off()?;
        let snapshot = self.snapshot(job_id)?;
        self.check_token(&snapshot, actor, &request.preview_token)?;
        refuse_activation(&snapshot)?;
        // The same apply sent again answers with the job as it is now, provided
        // the selection matches the original apply request.
        if self
            .parts
            .db
            .read_blocking("management.apply_key", |conn| {
                Ok::<_, ManagementError>(store::apply_key(conn, job_id)?)
            })?
            .as_deref()
            == Some(request.idempotency_key.as_str())
        {
            let recorded = snapshot.intent().applied_selection.unwrap_or_default();
            if recorded != normalized_selection {
                return Err(stale(
                    "This apply request key was already used with a different album selection.",
                ));
            }
            return self.parts.db.read_blocking("management.apply_job", |conn| {
                jobs::job(conn, job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))
            });
        }
        let detail = self.detail(job_id)?;
        if detail.expired {
            return Err(stale("This preview expired. Make a new preview."));
        }
        if let Some(reason) = detail.stale_reasons.first() {
            return Err(ManagementError::Conflict(format!(
                "{reason} Make a new preview."
            )));
        }
        if !detail.ready_for_confirmation {
            return Err(stale("This preview is not ready to apply."));
        }
        if snapshot.job_mode() == Some(JobMode::DuplicateResolution) {
            return Err(stale(
                "Standalone duplicate resolution previews are no longer supported. Make a new preview.",
            ));
        }
        let mode = match snapshot.job_mode() {
            Some(mode @ (JobMode::Undo | JobMode::BaselineRestore)) => mode,
            _ => JobMode::Apply,
        };
        self.begin(
            job_id,
            mode,
            request.expected_row_revision,
            &request.idempotency_key,
            Some(normalized_selection),
        )
    }

    /// Turn a ready job into queued apply work, one row per album.
    pub(super) fn begin(
        &self,
        job_id: &str,
        mode: JobMode,
        expected_row_revision: i64,
        idempotency_key: &str,
        selection: Option<ApplySelection>,
    ) -> Result<OperationJob, ManagementError> {
        let selection = selection.unwrap_or_default().normalize()?;
        let phase = match mode {
            JobMode::Undo => ManagementPhase::Undoing,
            JobMode::BaselineRestore => ManagementPhase::Restoring,
            _ => ManagementPhase::Applying,
        };
        let now = self.parts.clock.now_secs();
        // An automatic apply is the worker's; anything else is a request.
        let lane = if mode == JobMode::AutomaticApply {
            Lane::Background
        } else {
            Lane::Foreground
        };
        // Read on the pool, outside the write. Plan items change only while
        // the job's row revision moves, so the bundles stand when the
        // revision read with them and the one checked inside the write are
        // both the one the caller saw.
        let read = self
            .parts
            .db
            .read_blocking("management.writable_bundles", |conn| {
                let revision = jobs::job(conn, job_id)?.map(|job| job.row_revision);
                if revision != Some(expected_row_revision) {
                    return Ok::<_, ManagementError>(None);
                }
                let writable = store::writable_bundles(conn, job_id)?;
                let all_ordinals: std::collections::HashSet<i64> =
                    store::bundle_ordinals(conn, job_id)?.into_iter().collect();
                Ok(Some((writable, all_ordinals)))
            })?;
        let filtered_bundles = match read {
            None => None,
            Some((writable, all_ordinals)) => {
                let selected = match &selection {
                    ApplySelection::AllWritable {
                        exclude_bundle_ordinals,
                    } => {
                        let excluded: std::collections::HashSet<i64> =
                            exclude_bundle_ordinals.iter().copied().collect();
                        writable
                            .into_iter()
                            .filter(|(ordinal, _, _)| !excluded.contains(ordinal))
                            .collect::<Vec<_>>()
                    }
                    ApplySelection::SelectedBundles { bundle_ordinals } => {
                        let by_ordinal: std::collections::HashMap<i64, (i64, String, i64)> =
                            writable.into_iter().map(|entry| (entry.0, entry)).collect();
                        let mut chosen = Vec::with_capacity(bundle_ordinals.len());
                        for ordinal in bundle_ordinals {
                            if !all_ordinals.contains(ordinal) {
                                return Err(ManagementError::Invalid(format!(
                                    "Bundle {ordinal} does not exist in this preview."
                                )));
                            }
                            let Some(entry) = by_ordinal.get(ordinal) else {
                                return Err(ManagementError::Conflict(format!(
                                    "Bundle {ordinal} is blocked or has nothing to write and cannot be selected for apply."
                                )));
                            };
                            chosen.push(entry.clone());
                        }
                        chosen
                    }
                };
                Some(selected)
            }
        };
        let is_default_all = matches!(
            &selection,
            ApplySelection::AllWritable {
                exclude_bundle_ordinals
            } if exclude_bundle_ordinals.is_empty()
        );
        let job = self.parts.db.write_blocking(lane, "management.begin", |tx| {
            let current = jobs::job(tx, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))?;
            let Some(bundles) =
                filtered_bundles.filter(|_| current.row_revision == expected_row_revision)
            else {
                return Err(stale(
                    "This preview changed since the page loaded. Reload the page and try again.",
                ));
            };
            let snapshot = store::snapshot(tx, job_id)?;
            if current.state != OperationState::Ready {
                return Err(stale(
                    "This preview is not ready to apply. Reload the page and try again.",
                ));
            }
            if let Some(snapshot) = &snapshot {
                if snapshot.phase != ManagementPhase::Ready || snapshot.staging_cursor.is_some() {
                    return Err(stale(
                        "This preview is not ready to apply. Reload the page and try again.",
                    ));
                }
                refuse_activation(snapshot)?;
                // Past its expiry the preview's plan may be cleared, so no
                // apply begins on it.
                if snapshot.preview_expires_at.is_some_and(|at| at <= now) {
                    return Err(ManagementError::Refused(PREVIEW_EXPIRED));
                }
            }
            let edit = snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.intent().tag_edit);
            if bundles.is_empty()
                && is_default_all
                && let Some(edit) = edit.filter(|edit| edit.mode != TagEditMode::WriteOnce)
            {
                // The files already hold these values: only the kept
                // override changes.
                if edit.album_snapshots.is_empty() {
                    store::save_tag_edit(
                        tx,
                        &edit,
                        &edit.local_album_id,
                        job_id,
                        current.requested_by_user_id.as_deref(),
                        now,
                    )?;
                } else {
                    for album_id in store::unchanged_clean_albums(tx, job_id)? {
                        store::save_tag_edit(
                            tx,
                            &edit,
                            &album_id,
                            job_id,
                            current.requested_by_user_id.as_deref(),
                            now,
                        )?;
                    }
                }
                store::complete_without_work(tx, job_id, "TAG_EDIT_SAVED", now)?;
                store::record_apply_key(tx, job_id, idempotency_key)?;
                return jobs::job(tx, job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ));
            }
            if bundles.is_empty() {
                return Err(ManagementError::Conflict(
                    "Nothing in this preview can be written: every selected file is unchanged, excluded, or blocked. \
                     See each file's reason."
                        .to_owned(),
                ));
            }
            if let Some(snapshot) = &snapshot {
                let mut updated_intent = snapshot.intent();
                updated_intent.applied_selection = Some(selection.clone());
                store::set_intent(tx, job_id, &updated_intent, now)?;
            }
            store::begin_apply(
                tx,
                job_id,
                mode.as_str(),
                phase,
                idempotency_key,
                &bundles,
                now,
            )
            .map_err(|error| match error {
                rusqlite::Error::SqliteFailure(failure, _)
                    if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    stale("This preview is already applying.")
                }
                other => other.into(),
            })?;
            jobs::job(tx, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))
        })?;
        jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
        Ok(job)
    }

    /// Spawn a fresh preview containing only the live albums whose work row
    /// failed in completed job `job_id`. Blocking.
    pub fn replan_failed(
        &self,
        job_id: &str,
        idempotency_key: &str,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        self.replan_subset(job_id, ReplanSubsetKind::Failed, idempotency_key, actor)
    }

    /// Spawn a fresh editable preview containing only the live albums that were
    /// blocked or stale in job `job_id`. Blocking.
    pub fn replan_blocked(
        &self,
        job_id: &str,
        idempotency_key: &str,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        self.replan_subset(job_id, ReplanSubsetKind::Blocked, idempotency_key, actor)
    }

    fn replan_subset(
        &self,
        job_id: &str,
        kind: ReplanSubsetKind,
        idempotency_key: &str,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        if idempotency_key.trim().is_empty() {
            return Err(ManagementError::Invalid(
                "A request key is required.".to_owned(),
            ));
        }
        self.refuse_while_off()?;
        let source = self.snapshot(job_id)?;
        if source.job_mode().is_some_and(JobMode::restores) {
            return Err(stale(
                "Undo and restore jobs cannot be re-planned as profile previews.",
            ));
        }
        let phase_ok = match kind {
            ReplanSubsetKind::Failed => source.phase == ManagementPhase::Complete,
            ReplanSubsetKind::Blocked => {
                matches!(
                    source.phase,
                    ManagementPhase::Complete | ManagementPhase::Ready
                )
            }
        };
        if !phase_ok {
            let label = match kind {
                ReplanSubsetKind::Failed => "failed",
                ReplanSubsetKind::Blocked => "blocked",
            };
            return Err(stale(&format!(
                "Wait for this job to finish before re-planning its {label} albums."
            )));
        }
        // Idempotent replay before re-querying subset albums or current settings.
        if let Some(existing_id) = self
            .parts
            .db
            .read_blocking("management.replan_subset_key", |conn| {
                Ok::<_, ManagementError>(store::job_for_key(conn, idempotency_key)?)
            })?
        {
            let existing = self.snapshot(&existing_id)?;
            if existing.mode != JobMode::Preview.as_str()
                || existing.linked_job_id.as_deref() != Some(job_id)
                || existing.job.requested_by_user_id.as_deref() != Some(actor)
                || existing.intent().replan_subset_kind.as_deref() != Some(kind.as_str())
            {
                return Err(stale(
                    "This request key was already used for a different preview. Make the preview again.",
                ));
            }
            let expires_at = existing
                .preview_expires_at
                .unwrap_or(existing.job.created_at);
            return Ok(PreviewHandle {
                preview_token: self.issue_token(&existing_id, Some(actor), expires_at),
                job_id: existing_id,
                created_at: existing
                    .preview_created_at
                    .unwrap_or(existing.job.created_at),
                expires_at,
                existing: true,
            });
        }
        let album_ids = self
            .parts
            .db
            .read_blocking("management.replan_subset_albums", |conn| match kind {
                ReplanSubsetKind::Failed => {
                    Ok::<_, ManagementError>(store::failed_live_albums(conn, job_id)?)
                }
                ReplanSubsetKind::Blocked => {
                    Ok::<_, ManagementError>(store::blocked_live_albums(conn, job_id)?)
                }
            })?;
        let label = match kind {
            ReplanSubsetKind::Failed => "failed",
            ReplanSubsetKind::Blocked => "blocked",
        };
        if album_ids.is_empty() {
            return Err(ManagementError::Conflict(format!(
                "No {label} live albums remain in this job to re-plan."
            )));
        }
        if album_ids.len() > MAX_SELECTION_IDS {
            return Err(ManagementError::Conflict(format!(
                "Too many {label} albums ({}) to re-plan in one preview (maximum {MAX_SELECTION_IDS}).",
                album_ids.len()
            )));
        }
        let stored = self.settings()?;
        let registry = self.parts.core.live_registry();
        let old_pinned = Self::pinned(&source)?;
        let source_intent = source.intent();
        let selection = Selection {
            kind: SelectionKind::Albums,
            ids: album_ids,
            catalog_filter: None,
        };
        let (pinned, use_root_assignments) =
            if source_intent.use_root_assignments || old_pinned.has_root_profiles() {
                self.resolve_request_pins(
                    &stored,
                    &selection,
                    None,
                    source_intent.request_overrides.clone(),
                )?
            } else {
                (
                    profile::pin(&stored, &old_pinned.profile.id, old_pinned.overrides)?,
                    false,
                )
            };
        self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key: Some(idempotency_key),
            revisions: profile::revisions(&stored, &pinned, registry.fingerprint()),
            selection_json: serde_json::to_string(&selection)?,
            pinned: &pinned,
            target_root_id: source.target_root_id.as_deref(),
            linked_job_id: Some(job_id),
            intent: JobIntent {
                skip_organized: false,
                fetch_online: source_intent.fetch_online,
                use_root_assignments,
                request_overrides: if use_root_assignments {
                    source_intent.request_overrides
                } else {
                    None
                },
                replan_subset_kind: Some(kind.as_str().to_owned()),
                ..JobIntent::default()
            },
            proposed_settings_revision: None,
            retention_hours: stored.preview_retention_hours,
        })
    }

    /// Select up to `request.limit` clean confirmed albums from `request.selection`,
    /// plan them with full automatic safety gates (`wide = true`, external-edit
    /// hold, collision checks, disk preflight, `LiveFetch`), and automatically
    /// apply all clean writable bundles through the publish journal with undo.
    /// Blocking.
    pub fn direct_organize(
        &self,
        request: DirectOrganizeRequest,
        actor: &str,
    ) -> Result<DirectOrganizeHandle, ManagementError> {
        if request.idempotency_key.trim().is_empty() {
            return Err(ManagementError::Invalid(
                "A request key is required.".to_owned(),
            ));
        }
        if let Some(limit) = request.limit
            && (limit == 0 || limit > MAX_SELECTION_IDS)
        {
            return Err(ManagementError::Invalid(format!(
                "Limit must be between 1 and {MAX_SELECTION_IDS}."
            )));
        }
        self.refuse_while_off()?;
        let stored = self.settings()?;
        let registry = self.parts.core.live_registry();
        let selection = filter_enabled_roots(&stored, selection::normalize(request.selection)?)?;
        let (pinned, use_root_assignments) = self.resolve_request_pins(
            &stored,
            &selection,
            request.profile_id.as_deref(),
            request.overrides.clone(),
        )?;
        if let Some(target) = request.target_root_id.as_deref() {
            if registry
                .resolve(target)
                .is_none_or(|root| root.policy == crate::scan::models::EffectivePolicy::Excluded)
            {
                return Err(ManagementError::Invalid(
                    "The destination library folder does not exist or is excluded.".to_owned(),
                ));
            }
            if !pinned
                .all_effective()
                .iter()
                .all(|p| p.profile.organization.move_enabled)
            {
                return Err(ManagementError::Invalid(
                    "Moving files to another library folder needs file moving turned on in the profile."
                        .to_owned(),
                ));
            }
            if selection.kind == SelectionKind::Roots && selection.ids.iter().any(|id| id == target)
            {
                return Err(ManagementError::Invalid(
                    "The destination folder must differ from every selected folder.".to_owned(),
                ));
            }
        }

        // Idempotent replay before recomputing candidates.
        if let Some(existing_id) = self
            .parts
            .db
            .read_blocking("management.direct_organize_key", |conn| {
                Ok::<_, ManagementError>(store::job_for_key(conn, &request.idempotency_key)?)
            })?
        {
            let snapshot = self.snapshot(&existing_id)?;
            let existing_intent = snapshot.intent();
            let existing_pinned = Self::pinned(&snapshot).ok();
            let same_profile = if use_root_assignments {
                existing_intent.use_root_assignments
                    && existing_intent.request_overrides == request.overrides
            } else {
                !existing_intent.use_root_assignments
                    && existing_pinned.as_ref().is_some_and(|existing| {
                        existing.profile.id == pinned.profile.id
                            && existing.overrides == pinned.overrides
                    })
            };
            if !existing_intent.direct_apply
                || snapshot.job.requested_by_user_id.as_deref() != Some(actor)
                || existing_intent.album_limit != request.limit
                || snapshot.target_root_id.as_deref() != request.target_root_id.as_deref()
                || existing_intent.enforce_enabled_roots != (selection.kind == SelectionKind::Roots)
                || !same_profile
            {
                return Err(stale(
                    "This request key was already used for a different operation.",
                ));
            }
            let selected_album_count = serde_json::from_str::<Selection>(&snapshot.selection_json)
                .map(|s| s.ids.len())
                .unwrap_or(0);
            return Ok(DirectOrganizeHandle {
                job_id: existing_id,
                selected_album_count,
                created_at: snapshot.job.created_at,
                existing: true,
                job: snapshot.job,
            });
        }

        let sandbox = self
            .parts
            .publishing
            .publish_sandbox()
            .map_err(reasons::sandbox_conflict)?;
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
        let all_scopes = self
            .parts
            .db
            .read_blocking("management.direct_organize_scopes", |conn| {
                selection::albums(conn, &selection)
            })?;
        let cap = request
            .limit
            .unwrap_or(MAX_SELECTION_IDS)
            .min(MAX_SELECTION_IDS);
        let mut applied_scripts = AppliedScripts::default();
        let mut candidate_ids: Vec<String> = Vec::new();
        let filter_disabled_tracks = selection.kind == SelectionKind::Roots;
        const DIRECT_ORGANIZE_CHUNK: usize = 250;

        for scope_chunk in all_scopes.chunks(DIRECT_ORGANIZE_CHUNK) {
            if candidate_ids.len() >= cap {
                break;
            }
            let chunk_album_ids: Vec<String> =
                scope_chunk.iter().map(|s| s.album_id.clone()).collect();
            let (clean_map, held_set, tracks_by_album) = self.parts.db.read_long(
                "management.direct_organize_candidates",
                &CancelFlag::never(),
                |conn| {
                    let clean_map = store::albums_clean_confirmed(conn, &chunk_album_ids)?;
                    let clean_ids: Vec<String> = clean_map.keys().cloned().collect();
                    let held_set =
                        crate::scan::sqlite_store::albums_holding_new_files(conn, &clean_ids)?;
                    let surviving_ids: Vec<String> = clean_ids
                        .into_iter()
                        .filter(|id| !held_set.contains(id))
                        .collect();
                    let tracks_by_album = selection::tracks_for_albums(conn, &surviving_ids)?;
                    Ok::<_, ManagementError>((clean_map, held_set, tracks_by_album))
                },
            )?;
            let mut eligible: Vec<(&selection::AlbumScope, bool, Vec<selection::CatalogTrack>)> =
                Vec::new();
            for scope in scope_chunk {
                let Some(&has_deferred_retry) = clean_map.get(&scope.album_id) else {
                    continue;
                };
                if held_set.contains(&scope.album_id) {
                    continue;
                }
                let mut tracks = tracks_by_album
                    .get(&scope.album_id)
                    .cloned()
                    .unwrap_or_default();
                if let Some(picked) = &scope.track_ids {
                    tracks.retain(|track| picked.contains(&track.id));
                }
                if tracks.is_empty() {
                    continue;
                }
                if filter_disabled_tracks
                    && tracks
                        .iter()
                        .any(|track| !profile::root_assignment(&stored, &track.root_id).enabled)
                {
                    continue;
                }
                let disallowed_policy = tracks.iter().any(|track| {
                    registry.resolve(&track.root_id).is_none_or(|root| {
                        matches!(
                            root.policy_for(&root.path.join(&track.relative_path)),
                            crate::scan::models::EffectivePolicy::Excluded
                                | crate::scan::models::EffectivePolicy::LocalMetadata
                        )
                    })
                });
                if disallowed_policy {
                    continue;
                }
                eligible.push((scope, has_deferred_retry, tracks));
            }
            if eligible.is_empty() {
                continue;
            }
            let eligible_album_ids: Vec<String> = eligible
                .iter()
                .map(|(scope, _, _)| scope.album_id.clone())
                .collect();
            let eligible_track_ids: Vec<String> = eligible
                .iter()
                .flat_map(|(_, _, tracks)| tracks.iter().map(|t| t.id.clone()))
                .collect();
            let preloaded: Vec<(
                Option<organized::PreloadedOrganized>,
                Option<organized::PreloadedOrganized>,
            )> = self.parts.db.read_long(
                "management.direct_organize_organized",
                &CancelFlag::never(),
                |conn| {
                    let chunk_overrides = store::load_overrides_for_albums(
                        conn,
                        &eligible_album_ids,
                        &eligible_track_ids,
                    )?;
                    let mut out = Vec::with_capacity(eligible.len());
                    for (scope, has_deferred_retry, tracks) in &eligible {
                        let at: Vec<FileAt<'_>> = tracks
                            .iter()
                            .map(|track| FileAt {
                                track_id: &track.id,
                                root_id: &track.root_id,
                                relative_path: &track.relative_path,
                            })
                            .collect();
                        let album_pins = root_org_pins
                            .get(&tracks[0].root_id)
                            .unwrap_or(&default_org_pins)
                            .as_pins(request.target_root_id.as_deref());
                        let succeeded = organized::read_organized_on(
                            conn,
                            &scope.album_id,
                            &at,
                            &album_pins,
                            &chunk_overrides,
                            &mut applied_scripts,
                            store::TrackState::last_run_succeeded,
                        )?;
                        let wrote = if *has_deferred_retry && succeeded.is_none() {
                            organized::read_organized_on(
                                conn,
                                &scope.album_id,
                                &at,
                                &album_pins,
                                &chunk_overrides,
                                &mut applied_scripts,
                                store::TrackState::last_run_wrote,
                            )?
                        } else {
                            None
                        };
                        out.push((succeeded, wrote));
                    }
                    Ok::<_, ManagementError>(out)
                },
            )?;
            for ((scope, has_deferred_retry, tracks), (succeeded, wrote)) in
                eligible.into_iter().zip(preloaded)
            {
                if candidate_ids.len() >= cap {
                    break;
                }
                let at: Vec<FileAt<'_>> = tracks
                    .iter()
                    .map(|track| FileAt {
                        track_id: &track.id,
                        root_id: &track.root_id,
                        relative_path: &track.relative_path,
                    })
                    .collect();
                let album_pins = root_org_pins
                    .get(&tracks[0].root_id)
                    .unwrap_or(&default_org_pins)
                    .as_pins(request.target_root_id.as_deref());
                if succeeded.as_ref().is_some_and(|snap| {
                    organized::eval_organized(
                        &at,
                        snap,
                        &album_pins,
                        &sandbox,
                        &applied_scripts,
                        store::TrackState::last_run_succeeded,
                    )
                    .is_some()
                }) {
                    continue;
                }
                if has_deferred_retry
                    && wrote.as_ref().is_some_and(|snap| {
                        organized::eval_organized(
                            &at,
                            snap,
                            &album_pins,
                            &sandbox,
                            &applied_scripts,
                            store::TrackState::last_run_wrote,
                        )
                        .is_some()
                    })
                {
                    continue;
                }
                candidate_ids.push(scope.album_id.clone());
            }
        }

        if candidate_ids.is_empty() {
            return Err(ManagementError::Conflict(
                "No clean confirmed albums are waiting to be organized in this selection."
                    .to_owned(),
            ));
        }

        let selected_album_count = candidate_ids.len();
        let narrowed = Selection {
            kind: SelectionKind::Albums,
            ids: candidate_ids,
            catalog_filter: None,
        };
        let (final_pinned, _) = if use_root_assignments {
            self.resolve_request_pins(&stored, &narrowed, None, request.overrides.clone())?
        } else {
            (pinned, false)
        };
        let revisions = profile::revisions(&stored, &final_pinned, registry.fingerprint());
        let handle = self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key: Some(&request.idempotency_key),
            revisions,
            selection_json: serde_json::to_string(&narrowed)?,
            pinned: &final_pinned,
            target_root_id: request.target_root_id.as_deref(),
            linked_job_id: None,
            intent: JobIntent {
                skip_organized: false,
                fetch_online: true,
                direct_apply: true,
                album_limit: request.limit,
                use_root_assignments,
                request_overrides: if use_root_assignments {
                    request.overrides
                } else {
                    None
                },
                enforce_enabled_roots: selection.kind == SelectionKind::Roots,
                ..JobIntent::default()
            },
            proposed_settings_revision: None,
            retention_hours: stored.preview_retention_hours,
        })?;
        let job = self
            .parts
            .db
            .read_blocking("management.direct_job", |conn| {
                jobs::job(conn, &handle.job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))
            })?;
        Ok(DirectOrganizeHandle {
            job_id: handle.job_id,
            selected_album_count,
            created_at: handle.created_at,
            existing: handle.existing,
            job,
        })
    }
}
