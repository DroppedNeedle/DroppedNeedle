//! Direct and preview undo, undo planning, replay, and operation history.

use droppedneedle_kernel::db::{CancelFlag, Lane};

use super::super::models::{
    HistoryFilter, HistoryItem, JobIntent, JobMode, MAX_SELECTION_IDS, ManagementError, Origin,
    PlannedItem, PreviewHandle, Summary, UndoBlockedBundle, UndoCleanBundle, UndoMode, UndoOutcome,
    UndoRequest,
};
use super::super::profile;
use super::super::reasons::{self, ItemReason};
use super::super::store::{self, NewJob, Snapshot};
use super::{HISTORY_MAX, Management, UNDO_COPY_MISSING, put_back_files, removed_files, stale};
use crate::jobs::{self, ManagementPhase, OperationJob, OperationKind, OperationState};
use droppedneedle_kernel::page::TimeKey;

impl Management {
    /// Plan putting an applied job back, as a new preview. Blocking.
    pub fn undo_preview(
        &self,
        job_id: &str,
        expected_row_revision: i64,
        idempotency_key: &str,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        match self.undo(
            job_id,
            UndoRequest {
                expected_row_revision,
                idempotency_key: idempotency_key.to_owned(),
                mode: UndoMode::Preview,
                bundle_ordinals: None,
            },
            actor,
        )? {
            UndoOutcome::Preview { handle, .. } => Ok(handle),
            _ => Err(ManagementError::Store(
                "undo preview returned unexpected outcome".to_owned(),
            )),
        }
    }

    /// Undo an applied job directly when every requested remaining bundle is
    /// clean, return a `NeedsReview` breakdown when any bundle is blocked
    /// (without creating a job or consuming `idempotency_key`), or queue a
    /// standard undo preview when `mode == UndoMode::Preview`. Blocking.
    pub fn undo(
        &self,
        job_id: &str,
        request: UndoRequest,
        actor: &str,
    ) -> Result<UndoOutcome, ManagementError> {
        if request.idempotency_key.trim().is_empty() {
            return Err(ManagementError::Invalid(
                "A request key is required.".to_owned(),
            ));
        }
        let normalized_ordinals = match request.bundle_ordinals {
            Some(mut ordinals) => {
                ordinals.sort_unstable();
                ordinals.dedup();
                if ordinals.is_empty() {
                    return Err(ManagementError::Invalid(
                        "Pick at least one album to undo.".to_owned(),
                    ));
                }
                if ordinals.len() > MAX_SELECTION_IDS {
                    return Err(ManagementError::Invalid(format!(
                        "At most {MAX_SELECTION_IDS} albums can be undone in one request."
                    )));
                }
                Some(ordinals)
            }
            None => None,
        };
        self.refuse_while_off()?;
        let source = self.snapshot(job_id)?;
        if source.job.row_revision != request.expected_row_revision {
            return Err(stale(
                "This operation changed since the page loaded. Reload the page and try again.",
            ));
        }
        if !matches!(
            source.job_mode(),
            Some(JobMode::Apply | JobMode::AutomaticApply)
        ) || source.phase != ManagementPhase::Complete
        {
            return Err(stale("Only a finished apply can be undone."));
        }

        // Check idempotency key replay upfront before evaluating live disk
        // state or live undos, so retrying a completed/queued direct undo
        // succeeds idempotently.
        if let Some(existing_id) = self
            .parts
            .db
            .read_blocking("management.undo_job_for_key", |conn| {
                Ok::<_, ManagementError>(store::job_for_key(conn, &request.idempotency_key)?)
            })?
        {
            return self.replay_undo_job(
                job_id,
                &existing_id,
                request.mode,
                &normalized_ordinals,
                actor,
            );
        }

        let now = self.parts.clock.now_secs();
        let (applied, undone, undos) =
            self.parts
                .db
                .read_blocking("management.undo_state", |conn| {
                    // Single snapshot so applied bundles, already-undone
                    // ordinals, and in-flight undo jobs agree.
                    Ok::<_, ManagementError>((
                        store::applied_bundles(conn, job_id)?,
                        store::undone_ordinals(conn, job_id)?,
                        store::live_undos(conn, job_id, now)?,
                    ))
                })?;
        if applied.is_empty() {
            return Err(stale(
                "This operation wrote nothing, so there is nothing to undo.",
            ));
        }
        if let Some(requested) = &normalized_ordinals {
            for ordinal in requested {
                if !applied
                    .iter()
                    .any(|(applied_ord, _)| applied_ord == ordinal)
                {
                    return Err(ManagementError::Invalid(format!(
                        "Bundle {ordinal} was not applied in this operation."
                    )));
                }
            }
        }
        let has_in_flight = |undos: &[(OperationState, ManagementPhase)]| {
            undos.iter().any(|(state, _)| {
                matches!(
                    state,
                    OperationState::Queued
                        | OperationState::Running
                        | OperationState::Paused
                        | OperationState::Ready
                )
            })
        };
        if has_in_flight(&undos) {
            return Err(stale(
                "An undo for this operation is already waiting or running. Open it from the history.",
            ));
        }
        if let Some(requested) = &normalized_ordinals {
            for ordinal in requested {
                if undone.contains(ordinal) {
                    return Err(stale(&format!("Bundle {ordinal} was already undone.")));
                }
            }
        }
        let remaining: Vec<(i64, String)> = applied
            .into_iter()
            .filter(|(ordinal, _)| !undone.contains(ordinal))
            .filter(|(ordinal, _)| {
                normalized_ordinals
                    .as_ref()
                    .is_none_or(|requested| requested.contains(ordinal))
            })
            .collect();
        if remaining.is_empty() {
            return Err(stale(
                "This operation was already undone, so there is nothing left to undo.",
            ));
        }

        let stored = self.settings()?;
        let expires_at = now + stored.preview_retention_hours.max(1) as f64 * 3600.0;
        let revisions = super::super::models::Revisions {
            profile: source.profile_revision.clone(),
            settings: source.settings_revision.clone(),
            naming: source.naming_revision.clone(),
            policy: source.policy_revision.clone(),
            overrides: String::new(),
        };

        if request.mode == UndoMode::Preview {
            let new_id = self.parts.ids.new_id();
            let summary = Summary {
                bundle_count: remaining.len() as i64,
                ..Summary::default()
            };
            let intent = JobIntent {
                undo_bundle_ordinals: normalized_ordinals.clone(),
                ..JobIntent::default()
            };
            enum UndoPreviewCommit {
                Existing(String),
                Created(OperationJob, usize),
            }
            let committed = self.parts.db.write_blocking(
                Lane::Foreground,
                "management.undo_preview_insert_job",
                |tx| {
                    if let Some(existing_id) = store::job_for_key(tx, &request.idempotency_key)? {
                        return Ok(UndoPreviewCommit::Existing(existing_id));
                    }
                    let live = store::live_undos(tx, job_id, now)?;
                    if has_in_flight(&live) {
                        return Err(stale(
                            "An undo for this operation is already waiting or running. Open it from the history.",
                        ));
                    }
                    let tx_undone = store::undone_ordinals(tx, job_id)?;
                    if let Some(requested) = &normalized_ordinals {
                        for ordinal in requested {
                            if tx_undone.contains(ordinal) {
                                return Err(stale(&format!(
                                    "Bundle {ordinal} was already undone."
                                )));
                            }
                        }
                    }
                    let tx_remaining_count = remaining
                        .iter()
                        .filter(|(ordinal, _)| !tx_undone.contains(ordinal))
                        .count();
                    if tx_remaining_count == 0 {
                        return Err(stale(
                            "This operation was already undone, so there is nothing left to undo.",
                        ));
                    }
                    let tx_summary = Summary {
                        bundle_count: tx_remaining_count as i64,
                        ..summary.clone()
                    };
                    store::insert_job(
                        tx,
                        &NewJob {
                            id: &new_id,
                            requested_by: Some(actor),
                            idempotency_key: Some(&request.idempotency_key),
                            mode: JobMode::Undo.as_str(),
                            selection_json: &source.selection_json,
                            profile_snapshot_json: &source.profile_snapshot_json,
                            revisions: &revisions,
                            catalog_revision: source.catalog_revision,
                            now,
                            expires_at,
                            target_root_id: source.target_root_id.as_deref(),
                            linked_job_id: Some(job_id),
                            summary: &tx_summary,
                            origin: Origin::Manual,
                            intent: &intent,
                            proposed_settings_revision: None,
                        },
                    )?;
                    let job = jobs::job(tx, &new_id)?.ok_or(ManagementError::NotFound(
                        "This management job does not exist.",
                    ))?;
                    Ok(UndoPreviewCommit::Created(job, tx_remaining_count))
                },
            )?;
            return match committed {
                UndoPreviewCommit::Existing(existing_id) => self.replay_undo_job(
                    job_id,
                    &existing_id,
                    request.mode,
                    &normalized_ordinals,
                    actor,
                ),
                UndoPreviewCommit::Created(job, bundle_count) => {
                    jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
                    Ok(UndoOutcome::Preview {
                        handle: PreviewHandle {
                            preview_token: self.issue_token(&new_id, Some(actor), expires_at),
                            job_id: new_id,
                            created_at: now,
                            expires_at,
                            existing: false,
                        },
                        operation_row_revision: job.row_revision,
                        bundle_count,
                    })
                }
            };
        }

        // Direct undo: synchronously evaluate every requested remaining bundle.
        let mut clean_bundles = Vec::new();
        let mut blocked_bundles = Vec::new();
        let mut all_items = Vec::new();
        const UNDO_CHUNK: usize = 250;
        let mut summary = Summary::default();
        let mut next_ordinal = 0i64;

        for bundle_chunk in remaining.chunks(UNDO_CHUNK) {
            let chunk_ordinals: Vec<i64> = bundle_chunk.iter().map(|(ord, _)| *ord).collect();
            let (mut items_by_ordinal, mut saved_by_ordinal, chunk_overrides) =
                self.parts.db.read_long(
                    "management.direct_undo_bundles",
                    &CancelFlag::never(),
                    |conn| {
                        let items_by_ordinal =
                            store::bundle_items_for_ordinals(conn, job_id, &chunk_ordinals)?;
                        let saved_by_ordinal = store::edit_override_revisions_for_ordinals(
                            conn,
                            job_id,
                            &chunk_ordinals,
                        )?;
                        let album_ids: Vec<String> = items_by_ordinal
                            .values()
                            .filter_map(|items| items.first().map(|i| i.album_id.clone()))
                            .collect();
                        let track_ids: Vec<String> = items_by_ordinal
                            .values()
                            .flat_map(|items| items.iter().filter_map(|i| i.track_id.clone()))
                            .collect();
                        let overrides =
                            store::load_overrides_for_albums(conn, &album_ids, &track_ids)?;
                        Ok::<_, ManagementError>((items_by_ordinal, saved_by_ordinal, overrides))
                    },
                )?;
            for (bundle_ordinal, bundle_id) in bundle_chunk {
                let source_items = items_by_ordinal.remove(bundle_ordinal).unwrap_or_default();
                let Some(first) = source_items.first().cloned() else {
                    let reason = reasons::undo_nothing();
                    blocked_bundles.push(UndoBlockedBundle {
                        bundle_ordinal: *bundle_ordinal,
                        local_album_id: String::new(),
                        album_title: format!("Bundle {bundle_ordinal}"),
                        artist_name: None,
                        reason_code: reason.code,
                        reason_detail: reason.message,
                    });
                    continue;
                };
                let saved = saved_by_ordinal.remove(bundle_ordinal).unwrap_or_default();
                let items = self.plan_undo_bundle(
                    bundle_id,
                    *bundle_ordinal,
                    next_ordinal,
                    &first,
                    &source_items,
                    &saved,
                    &chunk_overrides,
                )?;
                let meta =
                    self.parts
                        .db
                        .read_blocking("management.direct_undo_album_meta", |conn| {
                            Ok::<_, ManagementError>(store::album_display_meta(
                                conn,
                                &first.album_id,
                            )?)
                        })?;
                let album_title = meta
                    .as_ref()
                    .map(|m| m.title.clone())
                    .or_else(|| first.facts.catalog_album_title.clone())
                    .unwrap_or_else(|| first.album_id.clone());
                let artist_name = meta
                    .and_then(|m| m.album_artist_name)
                    .or_else(|| first.facts.catalog_artist_name.clone());

                // In direct undo, ANY non-writable item (external edit, collision,
                // identity changed, or UNDO_COPY_MISSING) blocks the bundle - never
                // silently skip.
                let blocking_item = items
                    .iter()
                    .find(|item| {
                        !item.eligibility.writes()
                            && item
                                .reason()
                                .is_none_or(|reason| reason.code != "BUNDLE_BLOCKED")
                    })
                    .or_else(|| items.iter().find(|item| !item.eligibility.writes()));
                let has_writable_plan = items
                    .iter()
                    .any(|item| item.eligibility.writes() && item.desired.plan.is_some());

                if let Some(blocker) = blocking_item {
                    let (reason_code, reason_detail) = blocker
                        .reason()
                        .map(|reason| (reason.code.clone(), reason.message.clone()))
                        .unwrap_or_else(|| {
                            (
                                "UNDO_BLOCKED".to_owned(),
                                "One or more files in this album cannot be undone cleanly."
                                    .to_owned(),
                            )
                        });
                    blocked_bundles.push(UndoBlockedBundle {
                        bundle_ordinal: *bundle_ordinal,
                        local_album_id: first.album_id.clone(),
                        album_title,
                        artist_name,
                        reason_code,
                        reason_detail,
                    });
                } else if !has_writable_plan {
                    let reason = reasons::undo_nothing();
                    blocked_bundles.push(UndoBlockedBundle {
                        bundle_ordinal: *bundle_ordinal,
                        local_album_id: first.album_id.clone(),
                        album_title,
                        artist_name,
                        reason_code: reason.code,
                        reason_detail: reason.message,
                    });
                } else {
                    clean_bundles.push(UndoCleanBundle {
                        bundle_ordinal: *bundle_ordinal,
                        local_album_id: first.album_id.clone(),
                        album_title,
                        artist_name,
                    });
                    next_ordinal += items.len() as i64;
                    summary.bundle_count += 1;
                    for item in &items {
                        summary.count(item);
                    }
                    all_items.extend(items);
                }
            }
        }

        if !blocked_bundles.is_empty() || clean_bundles.is_empty() {
            return Ok(UndoOutcome::NeedsReview {
                clean_bundles,
                blocked_bundles,
            });
        }

        summary.selected_item_count = Some(summary.item_count);
        summary.expanded_track_count = summary.item_count;
        let new_id = self.parts.ids.new_id();
        let intent = JobIntent {
            direct_apply: true,
            undo_bundle_ordinals: normalized_ordinals.clone(),
            ..JobIntent::default()
        };
        let apply_key = format!("direct-undo:{}", request.idempotency_key);
        let mut bundles: Vec<(i64, String, i64)> = Vec::new();
        for item in &all_items {
            if item.eligibility.writes()
                && item.desired.plan.is_some()
                && !bundles
                    .iter()
                    .any(|(ordinal, _, _)| *ordinal == item.bundle_ordinal)
            {
                bundles.push((
                    item.bundle_ordinal,
                    item.album_id.clone(),
                    item.album_revision,
                ));
            }
        }
        enum DirectUndoCommit {
            Existing(String),
            Queued(OperationJob),
        }
        let committed = self.parts.db.write_blocking(
            Lane::Foreground,
            "management.direct_undo_commit",
            |tx| {
                if let Some(existing_id) = store::job_for_key(tx, &request.idempotency_key)? {
                    return Ok(DirectUndoCommit::Existing(existing_id));
                }
                let live = store::live_undos(tx, job_id, now)?;
                if has_in_flight(&live) {
                    return Err(stale(
                        "An undo for this operation is already waiting or running. Open it from the history.",
                    ));
                }
                let tx_undone = store::undone_ordinals(tx, job_id)?;
                if let Some(requested) = &normalized_ordinals {
                    for ordinal in requested {
                        if tx_undone.contains(ordinal) {
                            return Err(stale(&format!("Bundle {ordinal} was already undone.")));
                        }
                    }
                }
                if clean_bundles
                    .iter()
                    .any(|bundle| tx_undone.contains(&bundle.bundle_ordinal))
                {
                    return Err(stale(
                        "One or more albums in this operation were already undone.",
                    ));
                }
                store::insert_ready_job(
                    tx,
                    &NewJob {
                        id: &new_id,
                        requested_by: Some(actor),
                        idempotency_key: Some(&request.idempotency_key),
                        mode: JobMode::Undo.as_str(),
                        selection_json: &source.selection_json,
                        profile_snapshot_json: &source.profile_snapshot_json,
                        revisions: &revisions,
                        catalog_revision: source.catalog_revision,
                        now,
                        expires_at,
                        target_root_id: source.target_root_id.as_deref(),
                        linked_job_id: Some(job_id),
                        summary: &summary,
                        origin: Origin::Manual,
                        intent: &intent,
                        proposed_settings_revision: None,
                    },
                    &all_items,
                )?;
                store::begin_apply(
                    tx,
                    &new_id,
                    JobMode::Undo.as_str(),
                    ManagementPhase::Undoing,
                    &apply_key,
                    &bundles,
                    now,
                )?;
                let job = jobs::job(tx, &new_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))?;
                Ok(DirectUndoCommit::Queued(job))
            },
        )?;
        match committed {
            DirectUndoCommit::Existing(existing_id) => self.replay_undo_job(
                job_id,
                &existing_id,
                request.mode,
                &normalized_ordinals,
                actor,
            ),
            DirectUndoCommit::Queued(job) => {
                jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
                Ok(UndoOutcome::Queued {
                    job_id: new_id,
                    operation_row_revision: job.row_revision,
                    bundle_count: clean_bundles.len(),
                    existing: false,
                })
            }
        }
    }

    /// Verify and return an idempotent replay for an existing undo job.
    fn replay_undo_job(
        &self,
        job_id: &str,
        existing_id: &str,
        mode: UndoMode,
        normalized_ordinals: &Option<Vec<i64>>,
        actor: &str,
    ) -> Result<UndoOutcome, ManagementError> {
        let snapshot = self.snapshot(existing_id)?;
        let existing_intent = snapshot.intent();
        let same_mode = existing_intent.direct_apply == (mode == UndoMode::Direct);
        if snapshot.linked_job_id.as_deref() != Some(job_id)
            || snapshot.mode != JobMode::Undo.as_str()
            || snapshot.job.requested_by_user_id.as_deref() != Some(actor)
            || &existing_intent.undo_bundle_ordinals != normalized_ordinals
            || !same_mode
        {
            return Err(stale(
                "This request key was already used for something else.",
            ));
        }
        let bundle_count = usize::try_from(snapshot.summary().bundle_count.max(0))
            .unwrap_or(0)
            .max(usize::try_from(snapshot.job.expected_work_count.max(0)).unwrap_or(0));
        match mode {
            UndoMode::Direct => Ok(UndoOutcome::Queued {
                job_id: existing_id.to_owned(),
                operation_row_revision: snapshot.job.row_revision,
                bundle_count,
                existing: true,
            }),
            UndoMode::Preview => {
                let expires_at = snapshot
                    .preview_expires_at
                    .unwrap_or(snapshot.job.created_at);
                Ok(UndoOutcome::Preview {
                    handle: PreviewHandle {
                        preview_token: self.issue_token(existing_id, Some(actor), expires_at),
                        job_id: existing_id.to_owned(),
                        created_at: snapshot
                            .preview_created_at
                            .unwrap_or(snapshot.job.created_at),
                        expires_at,
                        existing: true,
                    },
                    operation_row_revision: snapshot.job.row_revision,
                    bundle_count,
                })
            }
        }
    }

    /// Management history, newest first. Blocking.
    pub fn history(
        &self,
        mut filter: HistoryFilter,
    ) -> Result<(Vec<HistoryItem>, Option<TimeKey>), ManagementError> {
        // No limit means a full page.
        filter.limit = if filter.limit <= 0 {
            HISTORY_MAX
        } else {
            filter.limit.min(HISTORY_MAX)
        };
        let today = self.parts.clock.today_day();
        self.parts.db.read_blocking("management.history", |conn| {
            Ok(store::history(conn, &filter, today)?)
        })
    }

    /// Plan putting each album of the linked apply back.
    pub(super) fn plan_undo(
        &self,
        snapshot: &Snapshot,
        worker: &str,
    ) -> Result<Option<Summary>, ManagementError> {
        let source_id = snapshot
            .linked_job_id
            .clone()
            .ok_or_else(|| ManagementError::Store("undo job has no source operation".to_owned()))?;
        let bundles = self
            .parts
            .db
            .read_blocking("management.plan_undo_applied_bundles", |conn| {
                Ok::<_, ManagementError>(store::applied_bundles(conn, &source_id)?)
            })?;
        // A partly successful earlier undo: only what it left is retried.
        let undone = self
            .parts
            .db
            .read_blocking("management.undone_ordinals", |conn| {
                Ok::<_, ManagementError>(store::undone_ordinals(conn, &source_id)?)
            })?;
        let requested = snapshot.intent().undo_bundle_ordinals;
        let bundles: Vec<_> = bundles
            .into_iter()
            .filter(|(ordinal, _)| !undone.contains(ordinal))
            .filter(|(ordinal, _)| {
                requested
                    .as_ref()
                    .is_none_or(|wanted| wanted.contains(ordinal))
            })
            .collect();
        const UNDO_CHUNK: usize = 250;
        let mut summary = Summary::default();
        let mut ordinal = 0;
        for bundle_chunk in bundles.chunks(UNDO_CHUNK) {
            let chunk_ordinals: Vec<i64> = bundle_chunk.iter().map(|(ord, _)| *ord).collect();
            let (mut items_by_ordinal, mut saved_by_ordinal, chunk_overrides) = self
                .parts
                .db
                .read_long("management.undo_bundles", &CancelFlag::never(), |conn| {
                    let items_by_ordinal =
                        store::bundle_items_for_ordinals(conn, &source_id, &chunk_ordinals)?;
                    let saved_by_ordinal = store::edit_override_revisions_for_ordinals(
                        conn,
                        &source_id,
                        &chunk_ordinals,
                    )?;
                    let album_ids: Vec<String> = items_by_ordinal
                        .values()
                        .filter_map(|items| items.first().map(|i| i.album_id.clone()))
                        .collect();
                    let track_ids: Vec<String> = items_by_ordinal
                        .values()
                        .flat_map(|items| items.iter().filter_map(|i| i.track_id.clone()))
                        .collect();
                    let overrides = store::load_overrides_for_albums(conn, &album_ids, &track_ids)?;
                    Ok::<_, ManagementError>((items_by_ordinal, saved_by_ordinal, overrides))
                })?;
            for (bundle_ordinal, bundle_id) in bundle_chunk {
                let source_items = items_by_ordinal.remove(bundle_ordinal).unwrap_or_default();
                let Some(first) = source_items.first().cloned() else {
                    continue;
                };
                let saved = saved_by_ordinal.remove(bundle_ordinal).unwrap_or_default();
                let items = self.plan_undo_bundle(
                    bundle_id,
                    *bundle_ordinal,
                    ordinal,
                    &first,
                    &source_items,
                    &saved,
                    &chunk_overrides,
                )?;
                ordinal += items.len() as i64;
                summary.bundle_count += 1;
                for item in &items {
                    summary.count(item);
                }
                if !self.keep_items(snapshot, worker, &items)? {
                    return Ok(None);
                }
            }
        }
        summary.selected_item_count = Some(summary.item_count);
        summary.expanded_track_count = summary.item_count;
        Ok(Some(summary))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_undo_bundle(
        &self,
        bundle_id: &str,
        bundle_ordinal: i64,
        first_ordinal: i64,
        first: &PlannedItem,
        source_items: &[PlannedItem],
        saved: &std::collections::HashMap<String, (u64, u64)>,
        overrides: &store::OverridesBatch,
    ) -> Result<Vec<PlannedItem>, ManagementError> {
        let album_id = first.album_id.clone();
        let override_of = |track_id: &str| {
            let live = overrides.revision_for(&album_id, track_id);
            match saved.get(track_id) {
                Some((after, before)) if *after == live => *before,
                _ => live,
            }
        };
        let files = match self.parts.publishing.undo_files(bundle_id, &override_of) {
            Ok(files) => files,
            Err(crate::service::ServiceError::NotFound) => Default::default(),
            Err(crate::service::ServiceError::Conflict { message }) => {
                return Err(ManagementError::Conflict(message));
            }
            Err(error) => return Err(ManagementError::Store(format!("{error:?}"))),
        };
        let source_of = |track_id: &str| {
            source_items
                .iter()
                .find(|item| item.track_id.as_deref() == Some(track_id))
        };
        let mut items = Vec::new();
        let template = |track_id: &str, ordinal: i64| -> PlannedItem {
            let mut item = source_of(track_id)
                .cloned()
                .unwrap_or_else(|| first.clone());
            item.ordinal = ordinal;
            item.bundle_ordinal = bundle_ordinal;
            item.track_id = Some(track_id.to_owned());
            item.eligibility = super::super::models::Eligibility::Eligible;
            item.desired = Default::default();
            item.diff = Default::default();
            item.facts.reason = None;
            item.facts.warnings.clear();
            item.facts.blockers.clear();
            item
        };
        for file in files.eligible {
            let mut item = template(&file.plan.track_id, first_ordinal + items.len() as i64);
            item.source_root = file.plan.source_root.clone();
            item.source_rel = file.plan.source_rel.clone();
            item.dest_root = Some(file.plan.dest_root.clone());
            item.dest_rel = Some(file.plan.dest_rel.clone());
            item.fingerprint = file.plan.fingerprint.sha256.clone();
            item.estimated_bytes = file.plan.staged_bytes_estimate;
            item.diff.path_changed = file.plan.source_root != file.plan.dest_root
                || file.plan.source_rel != file.plan.dest_rel;
            for (name, after) in &file.plan.managed_updates.named() {
                let before = file.current.get(name).cloned().unwrap_or_default();
                if &before == after {
                    continue;
                }
                item.diff
                    .field_mutations
                    .push(super::super::models::FieldMutation {
                        name: name.clone(),
                        operation: if after.is_empty() { "clear" } else { "set" }.to_owned(),
                        before: profile::json_value(&before),
                        after: profile::json_value(after),
                    });
            }
            item.diff.tags_changed = !item.diff.field_mutations.is_empty();
            item.diff.artwork_changed = file.plan.managed_updates.pictures().is_some();
            item.desired.fields = file
                .plan
                .managed_updates
                .named()
                .into_iter()
                .filter(|(_, values)| !values.is_empty())
                .map(|(name, values)| super::super::models::DesiredField {
                    name,
                    value: profile::json_value(&values),
                })
                .collect();
            item.diff.sidecars = file
                .plan
                .sidecars
                .iter()
                .map(|sidecar| super::super::models::SidecarMove {
                    source_relative_path: sidecar.source_rel.clone(),
                    destination_relative_path: sidecar.dest_rel.clone(),
                })
                .collect();
            item.diff.generated = put_back_files(&file.plan);
            item.diff.removed_generated = removed_files(&file.plan);
            for left in &file.sidecars_left {
                item.facts.warnings.push(format!(
                    "{left} changed or its old place is taken, so it stays where it is."
                ));
            }
            if !item.facts.warnings.is_empty() {
                item.eligibility = super::super::models::Eligibility::Warning;
            }
            item.desired.plan = Some(file.plan);
            items.push(item);
        }
        for (track_id, skip) in &files.blocked {
            let mut item = template(track_id, first_ordinal + items.len() as i64);
            item.block(match skip {
                crate::publish::session::UndoSkip::Plan(block) => reasons::undo_block(block),
                crate::publish::session::UndoSkip::Gone => ItemReason {
                    code: "FILE_CHANGED".to_owned(),
                    message:
                        "This file is no longer where the change left it, or no longer matched."
                            .to_owned(),
                    action: "Rescan the library, then make a new undo preview.".to_owned(),
                },
                crate::publish::session::UndoSkip::CopyMissing => ItemReason {
                    code: UNDO_COPY_MISSING.to_owned(),
                    message: "The saved copy of this file's earlier tags is missing.".to_owned(),
                    action: "This file stays as it is.".to_owned(),
                },
            });
            items.push(item);
        }
        if items.is_empty() {
            let mut item = template(first.track_id.as_deref().unwrap_or_default(), first_ordinal);
            item.block(reasons::undo_nothing());
            items.push(item);
        }
        for left in &files.outputs_left {
            let target_idx = items
                .iter()
                .position(|item| item.track_id.as_deref() == Some(left.track_id.as_str()))
                .or_else(|| items.iter().position(|item| !item.eligibility.writes()))
                .unwrap_or(0);
            if let Some(target) = items.get_mut(target_idx) {
                target.facts.warnings.push(format!(
                    "{} was left as it is because the track it belongs to is missing or blocked.",
                    left.dest_rel
                ));
                if target.eligibility == super::super::models::Eligibility::Eligible {
                    target.eligibility = super::super::models::Eligibility::Warning;
                }
            }
        }
        // A file whose saved copy is gone cannot be undone at all, now or
        // later, so it does not hold the rest of the bundle back.
        let holds_back = |item: &PlannedItem| {
            !item.eligibility.writes()
                && item
                    .reason()
                    .is_none_or(|reason| reason.code != UNDO_COPY_MISSING)
        };
        if items.iter().any(holds_back) {
            for item in items.iter_mut().filter(|item| item.eligibility.writes()) {
                item.block(reasons::bundle_blocked());
            }
        }
        Ok(items)
    }
}
