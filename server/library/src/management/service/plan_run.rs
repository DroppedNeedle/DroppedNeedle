//! Job planning orchestration, automatic apply handoff, and item persistence.

use droppedneedle_kernel::db::Lane;

use super::super::models::{
    ApplySelection, JobMode, ManagementError, Origin, PlannedItem, Selection, Summary, TagEditMode,
};
use super::super::reasons;
use super::super::store::{self, Snapshot};
use super::super::takeover;
use super::{Management, PREVIEW_EXPIRED};
use crate::jobs::{self, ManagementPhase, OperationKind};

enum DirectPark {
    Off,
    Stale(Vec<String>),
}

enum DirectFinish {
    None,
    Applied,
    Unchanged(Vec<i64>),
    ParkedOff,
    ParkedStale(Vec<String>),
    ParkedExpired,
    ParkedBlocked,
}

impl Management {
    /// Plan every album of a job, then mark it ready. Planning starts over
    /// when a job comes back to it.
    pub(super) fn plan(&self, job_id: &str, worker: &str) -> Result<(), ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        let automatic = snapshot.origin != Origin::Manual.as_str();
        // Where the app's own bookkeeping stood before the files are read:
        // a file it writes while this plan is made is not someone else's
        // change (the plan is then stale and its apply is refused).
        let before = if automatic {
            let selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
            self.parts
                .db
                .read_blocking("management.state_revisions", |conn| {
                    Ok::<_, ManagementError>(takeover::state_revisions(conn, &selection.ids)?)
                })?
        } else {
            Default::default()
        };
        self.parts
            .db
            .write_blocking(Lane::Background, "management.clear_items", |conn| {
                Ok::<_, ManagementError>(store::clear_items(conn, job_id)?)
            })?;
        let planned = match snapshot.job_mode() {
            Some(JobMode::Undo) => self.plan_undo(&snapshot, worker)?,
            Some(JobMode::BaselineRestore) => self.plan_baseline_restore(&snapshot, worker)?,
            Some(JobMode::DuplicateResolution) => {
                return Err(ManagementError::Conflict(
                    "Standalone duplicate resolution jobs are no longer supported.".to_owned(),
                ));
            }
            _ => self.plan_preview(&snapshot, worker)?,
        };
        let Some(summary) = planned else {
            return Ok(());
        };
        let (albums, changed) = if automatic {
            self.changed_outside(job_id, &before)?
        } else {
            Default::default()
        };
        let takeover::Changed {
            counted: changed,
            accepted,
        } = changed;
        // For direct_apply jobs, prepare all non-write checks and read writable
        // bundles before entering the single `management.finish_planning` write
        // transaction so no transient `state = 'ready'` window is ever exposed.
        let direct_prep = if !automatic && snapshot.intent().direct_apply {
            if self.library_off() {
                Some(Err(DirectPark::Off))
            } else {
                let stale_reasons = self.stale_reasons(&snapshot);
                if !stale_reasons.is_empty() {
                    Some(Err(DirectPark::Stale(stale_reasons)))
                } else {
                    let writable = self
                        .parts
                        .db
                        .read_blocking("management.writable_bundles", |conn| {
                            Ok::<_, ManagementError>(store::writable_bundles(conn, job_id)?)
                        })?;
                    Some(Ok(writable))
                }
            }
        } else {
            None
        };
        let now = self.parts.clock.now_secs();
        let (finished, stepped_back, direct_finish) =
            self.parts
                .db
                .write_blocking(Lane::Background, "management.finish_planning", |tx| {
                    if !store::finish_planning(tx, job_id, worker, &summary, now)? {
                        return Ok::<_, ManagementError>((false, false, DirectFinish::None));
                    }
                    // An album marked after this run was queued (an undo, or a
                    // second run after a crash) is never written by it, nor one a
                    // scan stamped as followed across a retag that the worker has
                    // not marked yet.
                    for album in &albums {
                        if takeover::is_marked(tx, album)?
                            || takeover::mark_followed(tx, album, now)?
                        {
                            store::set_mode(tx, job_id, JobMode::AutomaticApply.as_str())?;
                            store::complete_without_work(tx, job_id, takeover::TAKEN_OVER, now)?;
                            return Ok((true, true, DirectFinish::None));
                        }
                    }
                    if changed.is_empty() {
                        // Changed only where the profile does not reach: those
                        // bytes are now as the app wants them, so this run's own
                        // write records what it places.
                        takeover::accept(tx, &accepted)?;
                        if let Some(prep) = direct_prep {
                            let finish = if snapshot.preview_expires_at.is_some_and(|at| at <= now)
                            {
                                DirectFinish::ParkedExpired
                            } else {
                                match prep {
                                    Err(DirectPark::Off) => DirectFinish::ParkedOff,
                                    Err(DirectPark::Stale(reasons)) => {
                                        DirectFinish::ParkedStale(reasons)
                                    }
                                    Ok(writable) if !writable.is_empty() => {
                                        let mut updated_intent = store::snapshot(tx, job_id)?
                                            .map(|s| s.intent())
                                            .unwrap_or_else(|| snapshot.intent());
                                        if let Some(edit) = updated_intent
                                            .tag_edit
                                            .as_ref()
                                            .filter(|edit| edit.mode != TagEditMode::WriteOnce)
                                        {
                                            // Commit overrides for clean unchanged albums in this
                                            // multi-album tag edit while writable albums queue.
                                            for album_id in
                                                store::unchanged_clean_albums(tx, job_id)?
                                            {
                                                store::save_tag_edit(
                                                    tx,
                                                    edit,
                                                    &album_id,
                                                    job_id,
                                                    snapshot.job.requested_by_user_id.as_deref(),
                                                    now,
                                                )?;
                                            }
                                        }
                                        updated_intent.applied_selection =
                                            Some(ApplySelection::default());
                                        store::set_intent(tx, job_id, &updated_intent, now)?;
                                        store::begin_apply(
                                            tx,
                                            job_id,
                                            JobMode::Apply.as_str(),
                                            ManagementPhase::Applying,
                                            &format!("direct-apply:{job_id}"),
                                            &writable,
                                            now,
                                        )?;
                                        DirectFinish::Applied
                                    }
                                    Ok(_) => {
                                        if summary.blocked_count == 0 && summary.stale_count == 0 {
                                            store::set_mode(tx, job_id, JobMode::Apply.as_str())?;
                                            if let Some(edit) = snapshot.intent().tag_edit.as_ref()
                                            {
                                                let code = if edit.mode != TagEditMode::WriteOnce {
                                                    for album_id in
                                                        store::unchanged_clean_albums(tx, job_id)?
                                                    {
                                                        store::save_tag_edit(
                                                            tx,
                                                            edit,
                                                            &album_id,
                                                            job_id,
                                                            snapshot
                                                                .job
                                                                .requested_by_user_id
                                                                .as_deref(),
                                                            now,
                                                        )?;
                                                    }
                                                    "TAG_EDIT_SAVED"
                                                } else {
                                                    "MANAGEMENT_UNCHANGED"
                                                };
                                                store::complete_without_work(
                                                    tx, job_id, code, now,
                                                )?;
                                                // Never mark tag-edit albums as profile-organized.
                                                DirectFinish::Unchanged(Vec::new())
                                            } else {
                                                store::complete_without_work(
                                                    tx,
                                                    job_id,
                                                    "MANAGEMENT_UNCHANGED",
                                                    now,
                                                )?;
                                                let ordinals = store::bundle_ordinals(tx, job_id)?;
                                                DirectFinish::Unchanged(ordinals)
                                            }
                                        } else {
                                            DirectFinish::ParkedBlocked
                                        }
                                    }
                                }
                            };
                            return Ok((true, false, finish));
                        }
                        return Ok((true, false, DirectFinish::None));
                    }
                    // A file the app wrote was changed outside it, and this run
                    // would write over that change. The run ends here with nothing
                    // written, in the transaction that would have made it ready,
                    // so it never waits for a person to apply it either.
                    store::set_mode(tx, job_id, JobMode::AutomaticApply.as_str())?;
                    store::complete_without_work(tx, job_id, takeover::FILES_CHANGED_OUTSIDE, now)?;
                    let mut albums: Vec<&str> =
                        changed.iter().map(|(album, _)| album.as_str()).collect();
                    albums.sort_unstable();
                    albums.dedup();
                    for album in albums {
                        let tracks: Vec<String> = changed
                            .iter()
                            .filter(|(of, _)| of == album)
                            .map(|(_, track)| track.clone())
                            .collect();
                        takeover::mark(
                            tx,
                            album,
                            takeover::Cause::FilesChanged,
                            &tracks,
                            Some(job_id),
                            now,
                        )?;
                    }
                    Ok((true, true, DirectFinish::None))
                })?;
        if stepped_back {
            tracing::info!(
                job_id,
                files = changed.len(),
                "automatic management stepped back from the album"
            );
        } else if finished && automatic && self.library_off() {
            // The automatic worker looks at the albums again once the
            // library is back on and applies the preview then.
            tracing::info!(
                job_id,
                "the library is switched off; the automatic preview waits for it"
            );
            for album in &albums {
                super::super::automatic::queue_automatic_management(
                    &self.parts.db,
                    &*self.parts.clock,
                    album,
                );
            }
        } else if finished && automatic {
            let again = match self.apply_automatic(job_id, &summary) {
                // A preview with no blockers that expired before its apply
                // began gets a new one; a blocked preview stays parked until
                // album/match/file/profile state changes.
                Ok(applied) => {
                    !applied
                        && summary.blocked_count == 0
                        && summary.stale_count == 0
                        && snapshot
                            .preview_expires_at
                            .is_some_and(|at| at <= self.parts.clock.now_secs())
                }
                // The automatic worker looks at the albums again and
                // applies the preview then.
                Err(error) => {
                    tracing::warn!(%error, job_id, "automatic management apply waits: the database is busy");
                    true
                }
            };
            if again {
                for album in &albums {
                    super::super::automatic::queue_automatic_management(
                        &self.parts.db,
                        &*self.parts.clock,
                        album,
                    );
                }
            }
        } else if finished {
            match direct_finish {
                DirectFinish::None => {}
                DirectFinish::Applied => {
                    jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
                    tracing::info!(job_id, "direct organize applies clean bundles");
                }
                DirectFinish::Unchanged(ordinals) => {
                    tracing::info!(job_id, "direct organize had nothing to write");
                    if let Err(error) = self.record_unchanged_bundles(job_id, &ordinals, true) {
                        tracing::warn!(%error, job_id, "unchanged direct organize run not recorded");
                    }
                }
                DirectFinish::ParkedOff => {
                    tracing::info!(
                        job_id,
                        "the library is switched off; direct organize waits for review"
                    );
                }
                DirectFinish::ParkedStale(reasons) => {
                    tracing::info!(
                        job_id,
                        ?reasons,
                        "direct organize plan became stale before apply; waiting for review"
                    );
                }
                DirectFinish::ParkedExpired => {
                    tracing::info!(
                        job_id,
                        "direct organize plan expired before apply; waiting for review"
                    );
                }
                DirectFinish::ParkedBlocked => {
                    tracing::info!(
                        job_id,
                        blocked = summary.blocked_count,
                        stale = summary.stale_count,
                        "direct organize left blocked bundles waiting for review"
                    );
                }
            }
        }
        Ok(())
    }

    /// The albums a planned job covers, and its files that were changed
    /// since the app wrote them. `before` is each track's state revision
    /// before planning.
    fn changed_outside(
        &self,
        job_id: &str,
        before: &std::collections::HashMap<String, i64>,
    ) -> Result<(Vec<String>, takeover::Changed), ManagementError> {
        self.parts
            .db
            .read_blocking("management.changed_outside", |conn| {
                let mut albums = Vec::new();
                let mut changed = takeover::Changed::default();
                for ordinal in store::bundle_ordinals(conn, job_id)? {
                    let items = store::bundle_items(conn, job_id, ordinal)?;
                    albums.extend(items.iter().map(|item| item.album_id.clone()));
                    let found = takeover::changed_outside(conn, &items, before)?;
                    changed.counted.extend(found.counted);
                    changed.accepted.extend(found.accepted);
                }
                albums.sort_unstable();
                albums.dedup();
                Ok((albums, changed))
            })
    }

    /// Apply a preview automatic management made, when nothing in it is
    /// blocked. A preview with a blocked file waits on the
    /// operations page with each file's reason, for an administrator.
    /// True when the run applies or had nothing to apply; `Busy` when the
    /// database was too busy to start it, and the preview waits.
    pub(in crate::management) fn apply_automatic(
        &self,
        job_id: &str,
        summary: &Summary,
    ) -> Result<bool, ManagementError> {
        if summary.blocked_count > 0 || summary.stale_count > 0 {
            tracing::info!(
                job_id,
                blocked = summary.blocked_count,
                "automatic management preview has blocked files; it waits for review"
            );
            return Ok(false);
        }
        if self.library_off() {
            tracing::info!(
                job_id,
                "the library is switched off; the automatic preview waits for review"
            );
            return Ok(false);
        }
        let outcome = self
            .parts
            .db
            .read_blocking("management.apply_automatic", |conn| {
                Ok(jobs::job(conn, job_id)?)
            })
            .and_then(|job| {
                let job = job.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))?;
                self.begin(
                    job_id,
                    JobMode::AutomaticApply,
                    job.row_revision,
                    &format!("automatic-apply:{job_id}"),
                    None,
                )
            });
        match outcome {
            Ok(_) => {
                tracing::info!(job_id, "automatic management applies");
                Ok(true)
            }
            // Nothing to write: the files already look the way the
            // profile wants them.
            Err(ManagementError::Conflict(reason)) => {
                tracing::info!(job_id, reason, "automatic management had nothing to apply");
                match self.finish_unchanged_as(job_id, JobMode::AutomaticApply, false) {
                    Err(error @ ManagementError::Busy(_)) => return Err(error),
                    Err(error) => {
                        tracing::warn!(%error, job_id, "unchanged automatic run not recorded");
                    }
                    Ok(()) => {}
                }
                Ok(true)
            }
            Err(error @ ManagementError::Busy(_)) => Err(error),
            // The preview expired before its apply began: it waits, and a
            // new one is made for the album.
            Err(ManagementError::Refused(reason)) if reason == PREVIEW_EXPIRED => {
                tracing::info!(
                    job_id,
                    "automatic management preview expired before it applied"
                );
                Ok(false)
            }
            Err(error) => {
                tracing::warn!(%error, job_id, "automatic management apply refused");
                Ok(false)
            }
        }
    }

    /// Finish a ready run whose files already look the way the profile wants:
    /// it ends as done and its bundles count as managed.
    fn finish_unchanged_as(
        &self,
        job_id: &str,
        mode: JobMode,
        skip_already_recorded: bool,
    ) -> Result<(), ManagementError> {
        let ordinals = self.parts.db.write_blocking(
            Lane::Background,
            "management.finish_unchanged",
            |tx| {
                store::set_mode(tx, job_id, mode.as_str())?;
                store::complete_without_work(
                    tx,
                    job_id,
                    "MANAGEMENT_UNCHANGED",
                    self.parts.clock.now_secs(),
                )?;
                Ok::<_, ManagementError>(store::bundle_ordinals(tx, job_id)?)
            },
        )?;
        self.record_unchanged_bundles(job_id, &ordinals, skip_already_recorded)
    }

    /// Run `after_album` on unchanged bundles of a completed run, optionally
    /// skipping bundles whose tracks were already recorded `'succeeded'` by
    /// `job_id` during planning.
    fn record_unchanged_bundles(
        &self,
        job_id: &str,
        ordinals: &[i64],
        skip_already_recorded: bool,
    ) -> Result<(), ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        for &ordinal in ordinals {
            if skip_already_recorded {
                let already_recorded = self.parts.db.read_blocking(
                    "management.unchanged_already_recorded",
                    |conn| {
                        let items = store::bundle_items(conn, job_id, ordinal)?;
                        if items.is_empty() {
                            return Ok::<_, ManagementError>(true);
                        }
                        for item in &items {
                            let Some(track_id) = item.track_id.as_deref() else {
                                return Ok(false);
                            };
                            let recorded =
                                store::track_state(conn, track_id)?.is_some_and(|state| {
                                    state.last_operation_job_id.as_deref() == Some(job_id)
                                        && state.last_run_succeeded()
                                });
                            if !recorded {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    },
                )?;
                if already_recorded {
                    continue;
                }
            }
            self.after_album(&snapshot, ordinal);
        }
        Ok(())
    }

    /// Store one album's items. False when the job was paused, stopped
    /// or taken away, so planning stops.
    pub(in crate::management) fn keep_items(
        &self,
        snapshot: &Snapshot,
        worker: &str,
        items: &[PlannedItem],
    ) -> Result<bool, ManagementError> {
        self.keep_items_with_progress(snapshot, worker, items, None)
    }

    pub(super) fn keep_items_with_progress(
        &self,
        snapshot: &Snapshot,
        worker: &str,
        items: &[PlannedItem],
        progress: Option<(i64, &Summary)>,
    ) -> Result<bool, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        let now = self.parts.clock.now_secs();
        if items.is_empty() {
            if let Some((completed, summary)) = progress {
                let held = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.keep_items",
                    |tx| {
                        if !jobs::holds(tx, job_id, worker)? {
                            return Ok::<_, ManagementError>(false);
                        }
                        jobs::update_planning_progress(tx, job_id, worker, completed, now)?;
                        store::update_snapshot_summary(tx, job_id, summary, now)?;
                        Ok(true)
                    },
                )?;
                if !held {
                    return Ok(false);
                }
            }
        } else {
            let chunks: Vec<&[PlannedItem]> = items.chunks(store::PLAN_ITEM_CHUNK_SIZE).collect();
            let last = chunks.len() - 1;
            for (idx, chunk) in chunks.into_iter().enumerate() {
                let chunk_progress = (idx == last).then_some(progress).flatten();
                let held = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.keep_items",
                    |tx| {
                        if !jobs::holds(tx, job_id, worker)? {
                            return Ok::<_, ManagementError>(false);
                        }
                        store::insert_items(tx, job_id, snapshot, chunk, now)?;
                        if let Some((completed, summary)) = chunk_progress {
                            jobs::update_planning_progress(tx, job_id, worker, completed, now)?;
                            store::update_snapshot_summary(tx, job_id, summary, now)?;
                        }
                        Ok(true)
                    },
                )?;
                if !held {
                    return Ok(false);
                }
                if idx < last
                    && (self.checkpoint(job_id, worker)? || !self.heartbeat(job_id, worker)?)
                {
                    return Ok(false);
                }
            }
        }
        if self.checkpoint(job_id, worker)? {
            return Ok(false);
        }
        self.heartbeat(job_id, worker)
    }

    pub(super) fn flush_planning_progress(
        &self,
        job_id: &str,
        worker: &str,
        completed: i64,
        summary: &Summary,
    ) -> Result<(), ManagementError> {
        let now = self.parts.clock.now_secs();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.planning_progress", |tx| {
                jobs::update_planning_progress(tx, job_id, worker, completed, now)?;
                store::update_snapshot_summary(tx, job_id, summary, now)?;
                Ok::<_, ManagementError>(())
            })
    }

    /// A person's preview of more than one album never writes over a file
    /// changed outside the app that automatic management has not looked at
    /// yet: the check it runs blocks the album here, and where the folder
    /// is managed automatically the album is marked as it would be.
    /// Previewing the album by itself overwrites the change.
    pub(in crate::management) fn hold_changed(
        &self,
        album_id: &str,
        job_id: &str,
        items: &mut [PlannedItem],
        before: &std::collections::HashMap<String, i64>,
    ) -> Result<(), ManagementError> {
        let changed = self
            .parts
            .db
            .read_blocking("management.hold_changed_changed_outside", |conn| {
                Ok::<_, ManagementError>(takeover::changed_outside(conn, items, before)?)
            })?
            .counted;
        if changed.is_empty() {
            return Ok(());
        }
        for item in items.iter_mut().filter(|item| item.eligibility.writes()) {
            let own = changed
                .iter()
                .any(|(_, track)| item.track_id.as_deref() == Some(track.as_str()));
            if own {
                item.block(takeover::changed_outside_reason());
            } else if item.diff.changes_anything() {
                item.block(reasons::bundle_blocked());
            }
        }
        if self.managed_automatically(album_id)? {
            let tracks: Vec<String> = changed.into_iter().map(|(_, track)| track).collect();
            let now = self.parts.clock.now_secs();
            self.parts
                .db
                .write_blocking(Lane::Background, "management.hold_changed", |tx| {
                    Ok::<_, ManagementError>(takeover::mark(
                        tx,
                        album_id,
                        takeover::Cause::FilesChanged,
                        &tracks,
                        Some(job_id),
                        now,
                    )?)
                })?;
        }
        Ok(())
    }
}
