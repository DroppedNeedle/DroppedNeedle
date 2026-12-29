//! Preview creation, staleness inspection, paging, discard, and cleanup.

use droppedneedle_kernel::db::Lane;

use super::super::fill_in;
use super::super::models::{
    AlbumFilter, AlbumPage, ItemFilter, ItemPage, ItemScope, JobDetail, JobIntent, JobMode,
    ManagementError, Origin, PinnedProfile, PreviewHandle, ResultPage, Selection, SelectionKind,
    Summary, TagEditMode,
};
use super::super::profile;
use super::super::selection;
use super::super::store::{self, NewJob, Snapshot};
use super::{
    ALBUM_PAGE_MAX, JobSpec, Management, PAGE_MAX, PreviewCleanup, PreviewRequest,
    expired_unapplied, filter_enabled_roots, refuse_activation, stale,
};
use crate::jobs::{self, ManagementPhase, OperationKind, OperationState};
use crate::publish::publisher::read_revision;
use crate::scan::roots::RootRegistry;

/// How many plan items of a preview that is done with one write removes.
const CLEANUP_CHUNK: usize = 200;

impl Management {
    /// Start a preview: pin the profile and revisions, and queue the
    /// planning. A retried request with the same idempotency key returns
    /// the same job with a fresh token. Blocking.
    pub fn create_preview(
        &self,
        request: PreviewRequest,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        let stored = self.settings()?;
        let registry = self.check_revisions(
            &stored,
            &request.expected_settings_revision,
            &request.expected_policy_revision,
        )?;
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
            if selection.kind == super::super::models::SelectionKind::Roots
                && selection.ids.iter().any(|id| id == target)
            {
                return Err(ManagementError::Invalid(
                    "The destination folder must differ from every selected folder.".to_owned(),
                ));
            }
        }
        self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key: request.idempotency_key.as_deref(),
            revisions: profile::revisions(&stored, &pinned, registry.fingerprint()),
            selection_json: serde_json::to_string(&selection)?,
            pinned: &pinned,
            target_root_id: request.target_root_id.as_deref(),
            linked_job_id: None,
            intent: JobIntent {
                skip_organized: !request.include_organized || request.stale_rules_only,
                fetch_online: request.fetch_online,
                stale_rules_only: request.stale_rules_only,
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
        })
    }

    /// Compute per-root policy revisions (`root_id -> scan_root_revision`) for
    /// the roots touched by `selection` and optional `target_root_id`.
    pub(in crate::management) fn touched_root_revisions(
        &self,
        registry: &RootRegistry,
        selection: &Selection,
        target_root_id: Option<&str>,
    ) -> Result<std::collections::BTreeMap<String, String>, ManagementError> {
        let mut root_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        if selection.kind == SelectionKind::Roots {
            root_ids.extend(selection.ids.iter().cloned());
        } else {
            let roots = self
                .parts
                .db
                .read_blocking("management.touched_roots", |conn| {
                    let albums = selection::albums(conn, selection)?;
                    let album_ids: Vec<String> =
                        albums.into_iter().map(|scope| scope.album_id).collect();
                    Ok::<_, ManagementError>(store::distinct_roots_of_albums(conn, &album_ids)?)
                })?;
            root_ids.extend(roots);
        }
        if let Some(target) = target_root_id.filter(|id| !id.is_empty()) {
            root_ids.insert(target.to_owned());
        }
        let mut revisions = std::collections::BTreeMap::new();
        for root_id in root_ids {
            if let Some(root) = registry.resolve(&root_id) {
                revisions.insert(root_id, crate::policy::scan_root_revision(root));
            }
        }
        Ok(revisions)
    }

    /// Queue a new job, or hand back the one an earlier request with the
    /// same idempotency key made (with a fresh token) when it asked for
    /// the same thing. Blocking.
    pub(in crate::management) fn start_job(
        &self,
        mut spec: JobSpec<'_>,
    ) -> Result<PreviewHandle, ManagementError> {
        self.refuse_while_off()?;
        if spec.intent.tagging_revision.is_empty() {
            spec.intent.tagging_revision = profile::pinned_tagging_revision(spec.pinned);
        }
        if spec.intent.touched_root_policy_revisions.is_empty()
            && !spec.mode.restores()
            && spec.proposed_settings_revision.is_none()
            && let Ok(selection) = serde_json::from_str::<Selection>(&spec.selection_json)
        {
            let registry = self.parts.core.live_registry();
            spec.intent.touched_root_policy_revisions =
                self.touched_root_revisions(&registry, &selection, spec.target_root_id)?;
        }
        let profile_json = serde_json::to_string(spec.pinned)?;
        let now = self.parts.clock.now_secs();
        // A job no person asked for is the automatic worker's.
        let lane = if spec.actor.is_some() {
            Lane::Foreground
        } else {
            Lane::Background
        };
        if let Some(key) = spec.idempotency_key
            && let Some(existing) = self
                .parts
                .db
                .read_blocking("management.job_for_key", |conn| {
                    Ok::<_, ManagementError>(store::job_for_key(conn, key)?)
                })?
        {
            let snapshot = self.snapshot(&existing)?;
            let existing_intent = snapshot.intent();
            let same_tag_edit = match (&existing_intent.tag_edit, &spec.intent.tag_edit) {
                (Some(a), Some(b)) => a.same_caller_edit(b),
                (None, None) => true,
                _ => false,
            };
            let same = snapshot.mode == spec.mode.as_str()
                && snapshot.selection_json == spec.selection_json
                && snapshot.profile_revision == spec.revisions.profile
                && snapshot.settings_revision == spec.revisions.settings
                && snapshot.target_root_id.as_deref() == spec.target_root_id
                && snapshot.linked_job_id.as_deref() == spec.linked_job_id
                && same_tag_edit
                && existing_intent.edition == spec.intent.edition
                && existing_intent.skip_organized == spec.intent.skip_organized
                && existing_intent.fetch_online == spec.intent.fetch_online
                && existing_intent.stale_rules_only == spec.intent.stale_rules_only
                && existing_intent.direct_apply == spec.intent.direct_apply
                && existing_intent.album_limit == spec.intent.album_limit
                && existing_intent.use_root_assignments == spec.intent.use_root_assignments
                && existing_intent.request_overrides == spec.intent.request_overrides
                && existing_intent.enforce_enabled_roots == spec.intent.enforce_enabled_roots
                && snapshot.job.requested_by_user_id.as_deref() == spec.actor;
            if !same {
                return Err(stale(
                    "This request key was already used for a different preview. Make the preview again.",
                ));
            }
            let expires_at = snapshot
                .preview_expires_at
                .unwrap_or(snapshot.job.created_at);
            return Ok(PreviewHandle {
                preview_token: self.issue_token(&existing, spec.actor, expires_at),
                job_id: existing,
                created_at: snapshot
                    .preview_created_at
                    .unwrap_or(snapshot.job.created_at),
                expires_at,
                existing: true,
            });
        }
        let catalog_revision = self
            .parts
            .db
            .read_blocking("management.catalog_revision", |conn| {
                read_revision(conn).map_err(|error| ManagementError::Store(error.to_string()))
            })?;
        let expires_at = now + spec.retention_hours.max(1) as f64 * 3600.0;
        let job_id = self.parts.ids.new_id();
        let summary = Summary::default();
        self.parts
            .db
            .write_blocking(lane, "management.insert_job", |tx| {
                store::insert_job(
                    tx,
                    &NewJob {
                        id: &job_id,
                        requested_by: spec.actor,
                        idempotency_key: spec.idempotency_key,
                        mode: spec.mode.as_str(),
                        selection_json: &spec.selection_json,
                        profile_snapshot_json: &profile_json,
                        revisions: &spec.revisions,
                        catalog_revision: i64::try_from(catalog_revision).unwrap_or(i64::MAX),
                        now,
                        expires_at,
                        target_root_id: spec.target_root_id,
                        linked_job_id: spec.linked_job_id,
                        summary: &summary,
                        origin: spec.origin,
                        intent: &spec.intent,
                        proposed_settings_revision: spec.proposed_settings_revision,
                    },
                )
            })?;
        jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
        Ok(PreviewHandle {
            preview_token: self.issue_token(&job_id, spec.actor, expires_at),
            job_id,
            created_at: now,
            expires_at,
            existing: false,
        })
    }

    /// Why a ready job can no longer be applied as planned.
    /// Scoped to ONLY the pinned profile/naming/tagging revisions and touched
    /// roots' policy revisions, so editing unrelated roots, profiles, scripts,
    /// or retention never stales active previews or aborts in-flight applies.
    pub(in crate::management) fn stale_reasons(&self, snapshot: &Snapshot) -> Vec<String> {
        if snapshot.job_mode().is_some_and(JobMode::restores) {
            return Vec::new();
        }
        // Activation dry runs prove a specific full settings snapshot.
        if snapshot.proposed_settings_revision.is_some() {
            let mut found = Vec::new();
            match self.readable_settings() {
                Some(stored) => {
                    if crate::management::settings::settings_revision(&stored)
                        != snapshot.settings_revision
                    {
                        found.push(
                            "Library Management settings changed after this preview was made."
                                .to_owned(),
                        );
                    }
                }
                None => found.push("Library Management settings could not be read.".to_owned()),
            }
            if self.parts.core.live_registry().fingerprint() != snapshot.policy_revision {
                found.push(
                    "The library folders or their rules changed after this preview was made."
                        .to_owned(),
                );
            }
            return found;
        }
        let intent = snapshot.intent();
        let registry = self.parts.core.live_registry();
        let mut found = Vec::new();

        // Tag-edit jobs check touched root policy revisions (which catches
        // root removal, policy change, or new Excluded path rules under the
        // touched root without staling on unrelated roots). When ResetCanonical
        // re-projects genres from profile rules, also check the pinned
        // genre-reset profile revisions against live settings.
        if let Some(edit) = intent.tag_edit.as_ref() {
            if !intent.touched_root_policy_revisions.is_empty() {
                let root_changed =
                    intent
                        .touched_root_policy_revisions
                        .iter()
                        .any(|(root_id, expected_rev)| {
                            registry.resolve(root_id).is_none_or(|root| {
                                root.policy == crate::scan::models::EffectivePolicy::Excluded
                                    || crate::policy::scan_root_revision(root) != *expected_rev
                            })
                        });
                if root_changed {
                    found.push(
                        "A library folder or rule used by this tag edit changed after the preview was made."
                            .to_owned(),
                    );
                }
            } else if registry.fingerprint() != snapshot.policy_revision {
                found.push(
                    "The library folders or their rules changed after this preview was made."
                        .to_owned(),
                );
            }
            if edit.mode == TagEditMode::ResetCanonical
                && edit.fields.iter().any(|field| field.field_name == "genre")
            {
                match self.readable_settings() {
                    Some(raw_stored) => {
                        let stored = profile::effective_settings(&raw_stored);
                        match Self::pinned(snapshot) {
                            Ok(pinned) if pinned.has_root_profiles() => {
                                let changed =
                                    pinned.root_profiles.iter().any(|(root_id, expected)| {
                                        profile::genre_reset_profile(&stored, root_id).map_or(
                                            true,
                                            |live| {
                                                live.profile.id != expected.profile.id
                                                    || live.profile.revision
                                                        != expected.profile.revision
                                            },
                                        )
                                    });
                                if changed {
                                    found.push(
                                        "The management profile changed after this preview was made."
                                            .to_owned(),
                                    );
                                }
                            }
                            Ok(pinned) if pinned.profile.genres.enabled => {
                                let roots: Vec<&String> =
                                    intent.touched_root_policy_revisions.keys().collect();
                                let changed = roots.iter().any(|root_id| {
                                    profile::genre_reset_profile(&stored, root_id).map_or(
                                        true,
                                        |live| {
                                            live.profile.id != pinned.profile.id
                                                || live.profile.revision != pinned.profile.revision
                                        },
                                    )
                                });
                                if changed {
                                    found.push(
                                        "The management profile changed after this preview was made."
                                            .to_owned(),
                                    );
                                }
                            }
                            Ok(_) => {}
                            Err(_) => found.push(
                                "The management profile snapshot could not be read.".to_owned(),
                            ),
                        }
                    }
                    None => found.push("Library Management settings could not be read.".to_owned()),
                }
            }
            return found;
        }

        // Profile/naming/tagging revisions scoped to the pinned profile(s) only.
        let push_unique = |list: &mut Vec<String>, message: &str| {
            if !list.iter().any(|existing| existing == message) {
                list.push(message.to_owned());
            }
        };
        match self.readable_settings() {
            Some(stored) => match Self::pinned(snapshot) {
                Ok(pinned) => {
                    let parsed_selection =
                        serde_json::from_str::<Selection>(&snapshot.selection_json).ok();
                    if snapshot.origin != Origin::Manual.as_str() {
                        let disabled = intent
                            .touched_root_policy_revisions
                            .keys()
                            .any(|root_id| !profile::root_assignment(&stored, root_id).enabled);
                        if disabled {
                            push_unique(
                                &mut found,
                                "Automatic management was turned off for this library folder.",
                            );
                        }
                    } else if parsed_selection
                        .as_ref()
                        .is_some_and(|selection| selection.kind == SelectionKind::Roots)
                        || intent.enforce_enabled_roots
                    {
                        let disabled = match parsed_selection.as_ref() {
                            Some(selection) if selection.kind == SelectionKind::Roots => selection
                                .ids
                                .iter()
                                .any(|root_id| !profile::root_assignment(&stored, root_id).enabled),
                            _ => intent
                                .touched_root_policy_revisions
                                .keys()
                                .filter(|root_id| {
                                    intent.touched_root_policy_revisions.len() == 1
                                        || snapshot.target_root_id.as_deref()
                                            != Some(root_id.as_str())
                                })
                                .any(|root_id| !profile::root_assignment(&stored, root_id).enabled),
                        };
                        if disabled {
                            push_unique(
                                &mut found,
                                "Library management was turned off for a library folder in this preview.",
                            );
                        }
                    }
                    if pinned.has_root_profiles() {
                        for (root_id, expected_pinned) in &pinned.root_profiles {
                            match profile::pin_root_with_overrides(
                                &stored,
                                root_id,
                                intent.request_overrides.as_ref(),
                            ) {
                                Ok(live_pinned) => {
                                    if live_pinned.profile.id != expected_pinned.profile.id
                                        || live_pinned.profile.revision
                                            != expected_pinned.profile.revision
                                    {
                                        push_unique(
                                            &mut found,
                                            "The management profile changed after this preview was made.",
                                        );
                                    }
                                    let live_naming =
                                        crate::management::settings::naming_policy_revision(
                                            &live_pinned.naming_script,
                                            live_pinned.multi_disc_naming_script.as_ref(),
                                        );
                                    let expected_naming =
                                        crate::management::settings::naming_policy_revision(
                                            &expected_pinned.naming_script,
                                            expected_pinned.multi_disc_naming_script.as_ref(),
                                        );
                                    if live_naming != expected_naming {
                                        push_unique(
                                            &mut found,
                                            "The naming script changed after this preview was made.",
                                        );
                                    }
                                    if profile::tagging_scripts_revision(
                                        &live_pinned.tagging_scripts,
                                    ) != profile::tagging_scripts_revision(
                                        &expected_pinned.tagging_scripts,
                                    ) {
                                        push_unique(
                                            &mut found,
                                            "The tagging scripts changed after this preview was made.",
                                        );
                                    }
                                }
                                Err(_) => push_unique(
                                    &mut found,
                                    "The management profile or one of its scripts was removed after this preview was made.",
                                ),
                            }
                        }
                    } else if intent.use_root_assignments
                        && intent.edition.is_none()
                        && snapshot.origin == Origin::Manual.as_str()
                    {
                        let source_roots: Vec<String> = match parsed_selection.as_ref() {
                            Some(selection) if selection.kind == SelectionKind::Roots => {
                                selection.ids.clone()
                            }
                            _ => intent
                                .touched_root_policy_revisions
                                .keys()
                                .filter(|root_id| {
                                    intent.touched_root_policy_revisions.len() == 1
                                        || snapshot.target_root_id.as_deref()
                                            != Some(root_id.as_str())
                                })
                                .cloned()
                                .collect(),
                        };
                        let lives: Vec<Result<PinnedProfile, ManagementError>> =
                            if source_roots.is_empty() {
                                vec![profile::pin(
                                    &stored,
                                    &stored.default_profile_id,
                                    intent.request_overrides.clone(),
                                )]
                            } else {
                                source_roots
                                    .iter()
                                    .map(|root_id| {
                                        profile::pin_root_with_overrides(
                                            &stored,
                                            root_id,
                                            intent.request_overrides.as_ref(),
                                        )
                                    })
                                    .collect()
                            };
                        for live in lives {
                            match live {
                                Ok(live_pinned) => {
                                    if live_pinned.profile.id != pinned.profile.id
                                        || live_pinned.profile.revision != snapshot.profile_revision
                                    {
                                        push_unique(
                                            &mut found,
                                            "The management profile changed after this preview was made.",
                                        );
                                    }
                                    let live_naming =
                                        crate::management::settings::naming_policy_revision(
                                            &live_pinned.naming_script,
                                            live_pinned.multi_disc_naming_script.as_ref(),
                                        );
                                    if live_naming != snapshot.naming_revision {
                                        push_unique(
                                            &mut found,
                                            "The naming script changed after this preview was made.",
                                        );
                                    }
                                    if !intent.tagging_revision.is_empty()
                                        && profile::tagging_scripts_revision(
                                            &live_pinned.tagging_scripts,
                                        ) != intent.tagging_revision
                                    {
                                        push_unique(
                                            &mut found,
                                            "The tagging scripts changed after this preview was made.",
                                        );
                                    }
                                }
                                Err(_) => push_unique(
                                    &mut found,
                                    "The management profile or one of its scripts was removed after this preview was made.",
                                ),
                            }
                        }
                    } else {
                        let live = if intent.edition.is_some() {
                            intent
                                .touched_root_policy_revisions
                                .keys()
                                .next()
                                .map(|root_id| profile::tags_only(&stored, root_id))
                                .unwrap_or_else(|| {
                                    profile::pin(
                                        &stored,
                                        &pinned.profile.id,
                                        pinned.overrides.clone(),
                                    )
                                })
                        } else if snapshot.origin != Origin::Manual.as_str() {
                            intent
                                .touched_root_policy_revisions
                                .keys()
                                .next()
                                .map(|root_id| {
                                    profile::pin_assignment(
                                        &stored,
                                        &profile::root_assignment(&stored, root_id),
                                    )
                                })
                                .unwrap_or_else(|| {
                                    profile::pin(
                                        &stored,
                                        &pinned.profile.id,
                                        pinned.overrides.clone(),
                                    )
                                })
                        } else {
                            profile::pin(&stored, &pinned.profile.id, pinned.overrides.clone())
                        };
                        match live {
                            Ok(live_pinned) => {
                                if live_pinned.profile.revision != snapshot.profile_revision {
                                    push_unique(
                                        &mut found,
                                        "The management profile changed after this preview was made.",
                                    );
                                }
                                let live_naming =
                                    crate::management::settings::naming_policy_revision(
                                        &live_pinned.naming_script,
                                        live_pinned.multi_disc_naming_script.as_ref(),
                                    );
                                if live_naming != snapshot.naming_revision {
                                    push_unique(
                                        &mut found,
                                        "The naming script changed after this preview was made.",
                                    );
                                }
                                if !intent.tagging_revision.is_empty()
                                    && profile::tagging_scripts_revision(
                                        &live_pinned.tagging_scripts,
                                    ) != intent.tagging_revision
                                {
                                    push_unique(
                                        &mut found,
                                        "The tagging scripts changed after this preview was made.",
                                    );
                                }
                            }
                            Err(_) => push_unique(
                                &mut found,
                                "The management profile or one of its scripts was removed after this preview was made.",
                            ),
                        }
                    }
                }
                Err(_) => {
                    if crate::management::settings::settings_revision(&stored)
                        != snapshot.settings_revision
                    {
                        push_unique(
                            &mut found,
                            "Library Management settings changed after this preview was made.",
                        );
                    }
                }
            },
            None => push_unique(&mut found, "Library Management settings could not be read."),
        }

        // Touched-root policy revisions (with legacy fallback when empty).
        if !intent.touched_root_policy_revisions.is_empty() {
            let root_changed =
                intent
                    .touched_root_policy_revisions
                    .iter()
                    .any(|(root_id, expected_rev)| {
                        registry.resolve(root_id).is_none_or(|root| {
                            crate::policy::scan_root_revision(root) != *expected_rev
                        })
                    });
            if root_changed {
                found.push(
                    "A library folder or rule used by this preview changed after the preview was made."
                        .to_owned(),
                );
            }
        } else if registry.fingerprint() != snapshot.policy_revision {
            found.push(
                "The library folders or their rules changed after this preview was made."
                    .to_owned(),
            );
        }
        found
    }

    /// One job as the preview and operation pages show it. Blocking.
    pub fn detail(&self, job_id: &str) -> Result<JobDetail, ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        let now = self.parts.clock.now_secs();
        let expired = snapshot.preview_expires_at.is_none_or(|at| at <= now);
        let ready =
            snapshot.phase == ManagementPhase::Ready && snapshot.job.state == OperationState::Ready;
        let stale_reasons = if ready {
            self.stale_reasons(&snapshot)
        } else {
            Vec::new()
        };
        let undo = self
            .parts
            .db
            .read_blocking("management.undo_counts", |conn| {
                Ok::<_, ManagementError>(store::undo_counts(
                    conn,
                    job_id,
                    self.parts.clock.today_day(),
                )?)
            })?;
        let baseline_available_count = self
            .parts
            .db
            .read_blocking("management.baseline_available", |conn| {
                Ok::<_, ManagementError>(store::baseline_available(conn, job_id)?)
            })?;
        let refresh_jobs = self
            .parts
            .db
            .read_blocking("management.refresh_jobs", |conn| {
                Ok::<_, ManagementError>(store::refresh_jobs(conn, job_id)?)
            })?;
        let (stale_input_count, stale_sample_relative_paths) = self
            .parts
            .db
            .read_blocking("management.stale_inputs", |conn| {
                Ok::<_, ManagementError>(store::stale_inputs(conn, job_id)?)
            })?;
        let (profile_id, profile_name) = snapshot.profile_label();
        let worker_stalled = snapshot.job.state == OperationState::Running
            && snapshot.lease_expires_at.is_none_or(|at| at <= now);
        let mut summary = snapshot.summary();
        let buckets = self
            .parts
            .db
            .read_blocking("management.preview_bucket_counts", |conn| {
                Ok::<_, ManagementError>(store::preview_album_bucket_counts(conn, job_id)?)
            })?;
        if buckets.ready + buckets.needs_call + buckets.organized + buckets.deferred > 0
            || summary.bundle_count == 0
        {
            summary.ready_bundle_count = buckets.ready;
            summary.needs_call_bundle_count = buckets.needs_call;
            summary.organized_bundle_count = buckets.organized;
            summary.deferred_bundle_count = buckets.deferred;
            summary.deferred_no_change_bundle_count = buckets.deferred_no_change;
        }
        let plan_cleared = expired_unapplied(&snapshot, now)
            && !matches!(
                snapshot.job.state,
                OperationState::Queued | OperationState::Running | OperationState::Paused
            )
            && summary.item_count > 0
            && self
                .parts
                .db
                .read_blocking("management.plan_cleared", |conn| {
                    Ok::<_, ManagementError>(store::items_page(
                        conn,
                        job_id,
                        -1,
                        1,
                        &ItemFilter::default(),
                    )?)
                })?
                .items
                .is_empty();
        let fills_in_on_apply = snapshot.job_mode() == Some(JobMode::Preview)
            && fill_in::snapshot_fills_in_on_apply(&snapshot);
        Ok(JobDetail {
            ready_for_confirmation: ready && !expired && stale_reasons.is_empty(),
            summary,
            plan_cleared,
            selection: serde_json::from_str(&snapshot.selection_json).unwrap_or_default(),
            mode: snapshot.mode,
            origin: snapshot.origin,
            phase: snapshot.phase,
            profile_id,
            profile_name,
            profile_revision: snapshot.profile_revision,
            settings_revision: snapshot.settings_revision,
            catalog_revision: snapshot.catalog_revision,
            target_root_id: snapshot.target_root_id,
            linked_job_id: snapshot.linked_job_id,
            preview_created_at: snapshot.preview_created_at,
            expires_at: snapshot.preview_expires_at,
            expired,
            stale_reasons,
            stale_input_count,
            stale_sample_relative_paths,
            lease_expires_at: snapshot.lease_expires_at,
            heartbeat_at: snapshot.heartbeat_at,
            worker_stalled,
            undo_available_count: undo.available,
            undo_expired_count: undo.expired,
            undo_expires_at: undo.first_expiry_day.map(|day| day as f64 * 86_400.0),
            baseline_available_count,
            proposed_settings_revision: snapshot.proposed_settings_revision,
            fills_in_on_apply,
            refresh_jobs,
            job: snapshot.job,
        })
    }

    /// A page of planned files. Blocking.
    pub fn items(
        &self,
        job_id: &str,
        after: i64,
        limit: i64,
        filter: &ItemFilter,
    ) -> Result<ItemPage, ManagementError> {
        self.snapshot(job_id)?;
        let limit = limit.clamp(1, PAGE_MAX);
        self.parts.db.read_blocking("management.items", |conn| {
            Ok(store::items_page(conn, job_id, after, limit, filter)?)
        })
    }

    /// A page of album-grouped planned bundles after `after_bundle_ordinal`,
    /// never splitting an album across pages. Runs in a single read snapshot.
    /// Blocking.
    pub fn albums(
        &self,
        job_id: &str,
        after_bundle_ordinal: i64,
        limit: i64,
        filter: &AlbumFilter,
    ) -> Result<AlbumPage, ManagementError> {
        let limit = limit.clamp(1, ALBUM_PAGE_MAX);
        // Single read snapshot so existence check, bundle keyset query, and
        // bundle item + album metadata hydration agree.
        self.parts.db.read_blocking("management.albums", |conn| {
            if store::snapshot(conn, job_id)?
                .is_none_or(|snap| store::is_unpublished_staged(snap.staging_cursor.as_deref()))
            {
                return Err(ManagementError::NotFound(
                    "This management job does not exist.",
                ));
            }
            Ok(store::albums_page(
                conn,
                job_id,
                after_bundle_ordinal,
                limit,
                filter,
            )?)
        })
    }

    /// A page of applied results. Blocking.
    pub fn results(
        &self,
        job_id: &str,
        after: i64,
        limit: i64,
        scope: Option<ItemScope>,
        failed: bool,
    ) -> Result<ResultPage, ManagementError> {
        self.snapshot(job_id)?;
        let limit = limit.clamp(1, PAGE_MAX);
        self.parts.db.read_blocking("management.results", |conn| {
            Ok(store::results(conn, job_id, after, limit, scope, failed)?)
        })
    }

    /// Set a preview aside without applying it. Blocking.
    pub fn discard(
        &self,
        job_id: &str,
        expected_row_revision: i64,
    ) -> Result<JobDetail, ManagementError> {
        self.snapshot(job_id)?;
        let discarded =
            self.parts
                .db
                .write_blocking(Lane::Foreground, "management.discard", |tx| {
                    Ok::<_, ManagementError>(store::discard(
                        tx,
                        job_id,
                        expected_row_revision,
                        self.parts.clock.now_secs(),
                    )?)
                })?;
        if !discarded {
            return Err(stale(
                "This preview changed or is already applying. Reload the page to see where it is.",
            ));
        }
        self.detail(job_id)
    }

    /// Remove the plan items of every preview that was never applied and
    /// is done with (a day past its expiry), a chunk per write, and its
    /// hold on the files it generated. The job, its snapshot and History
    /// stay. Each write checks again that the preview is still done with,
    /// so any prefix is a complete change and the next pass goes on from
    /// it. `go_on` is asked between writes. Blocking.
    pub fn clear_dead_previews(
        &self,
        go_on: &dyn Fn() -> bool,
    ) -> Result<PreviewCleanup, ManagementError> {
        let now_ms = self.parts.clock.now_ms();
        let dead = self
            .parts
            .db
            .read_blocking("management.dead_previews", |conn| {
                Ok::<_, ManagementError>(store::dead_previews(conn, now_ms)?)
            })?;
        let mut cleanup = PreviewCleanup::default();
        for job_id in &dead {
            let mut touched = false;
            loop {
                if !go_on() {
                    cleanup.previews += usize::from(touched);
                    return Ok(cleanup);
                }
                let chunk = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.clear_dead_preview",
                    |tx| {
                        Ok::<_, ManagementError>(store::clear_dead_chunk(
                            tx,
                            job_id,
                            now_ms,
                            CLEANUP_CHUNK,
                        )?)
                    },
                )?;
                cleanup.items += chunk.items;
                cleanup.refs += chunk.refs;
                touched |= chunk.items + chunk.refs > 0;
                if chunk.items < CLEANUP_CHUNK {
                    break;
                }
            }
            cleanup.previews += usize::from(touched);
        }
        Ok(cleanup)
    }

    /// A new token for a ready preview, for its owner whose browser lost
    /// the first one. Earlier tokens stay good, for the same person, until
    /// the preview expires. Blocking.
    pub fn reissue(&self, job_id: &str, actor: &str) -> Result<PreviewHandle, ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        if snapshot.job.requested_by_user_id.as_deref() != Some(actor) {
            tracing::warn!(
                job_id,
                "preview token reissue refused: another administrator's preview"
            );
            return Err(ManagementError::Forbidden(
                "This preview belongs to another administrator.",
            ));
        }
        refuse_activation(&snapshot)?;
        let detail = self.detail(job_id)?;
        if !detail.ready_for_confirmation {
            return Err(stale(
                "This preview is no longer ready to apply. Make a new preview.",
            ));
        }
        let expires_at = snapshot
            .preview_expires_at
            .unwrap_or(snapshot.job.created_at);
        tracing::info!(job_id, "preview token reissued");
        Ok(PreviewHandle {
            job_id: job_id.to_owned(),
            preview_token: self.issue_token(job_id, Some(actor), expires_at),
            created_at: snapshot
                .preview_created_at
                .unwrap_or(snapshot.job.created_at),
            expires_at,
            existing: false,
        })
    }
}
