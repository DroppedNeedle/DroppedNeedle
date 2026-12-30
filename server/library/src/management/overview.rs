//! Live status and pipeline counts for Library Management, computed strictly
//! from SQLite and live settings with zero disk I/O.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::models::{JobIntent, ManagementError, Summary};
use super::profile;
use super::service::Management;
use super::settings::{
    activation_is_current_for_root, active_automatic, migration_carry_applies_for_root,
    naming_policy_revision, pin_naming_scripts, pin_profile, profile_revision,
};
use super::sql::{
    OverviewActiveJobRow, OverviewLastDirectRunRow, OverviewRootCountRow, OverviewRuledAlbumRow,
    OverviewRuledAlbumTrackRow, OverviewStaleRulesAlbumRow, OverviewUndoableApplyRow,
};
use super::store;
use crate::clock::at_secs;
use crate::jobs::{ManagementPhase, OperationState};
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;
use droppedneedle_kernel::db::CancelFlag;
use droppedneedle_kernel::runtime_config::secret_sections::{IdentificationPolicy, TypedLibrary};
use droppedneedle_kernel::runtime_config::sections::LibraryManagement;

/// DB-only automatic management activation state for a library root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootActivationState {
    Off,
    Active,
    Stale,
    Blocked,
}

/// Per-root summary in the Library Management overview.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OverviewRootSummary {
    pub root_id: String,
    pub name: String,
    pub policy: IdentificationPolicy,
    pub enabled: bool,
    pub assigned_profile_id: String,
    pub activation_state: RootActivationState,
    pub waiting_clean_albums: i64,
    pub organized_albums: i64,
    pub stale_rules_albums: i64,
    pub needs_call_albums: i64,
}

/// Currently active or running management job summary.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OverviewActiveJob {
    pub job_id: String,
    pub mode: String,
    pub phase: ManagementPhase,
    pub state: OperationState,
    pub expected_work_count: i64,
    pub completed_count: i64,
    pub succeeded_count: i64,
    pub failed_count: i64,
    pub created_at: f64,
    pub updated_at: f64,
}

/// Most recent completed apply handle that still has unexpired before-states to undo.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OverviewUndoableApply {
    pub job_id: String,
    pub mode: String,
    pub profile_name: String,
    pub succeeded_count: i64,
    pub operation_row_revision: i64,
    pub undo_available_count: i64,
    pub undo_expires_at: Option<f64>,
    pub completed_at: f64,
}

/// Most recent manual Direct Organize run when it left blocked, failed,
/// deferred, or review-parked albums for the administrator to see.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OverviewRecentDirectRun {
    pub job_id: String,
    pub mode: String,
    pub phase: ManagementPhase,
    pub state: OperationState,
    pub written_albums: i64,
    pub organized_albums: i64,
    pub failed_albums: i64,
    pub blocked_albums: i64,
    pub deferred_albums: i64,
    pub stale_albums: i64,
    pub stale: bool,
    pub updated_at: f64,
}

/// Pipeline counts, per-root breakdown, active job, recent direct run, and recent undoable apply.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ManagementOverviewResponse {
    pub total_albums: i64,
    pub matched_albums: i64,
    pub needs_identification_albums: i64,
    pub organized_albums: i64,
    pub stale_rules_albums: i64,
    pub waiting_clean_albums: i64,
    pub needs_call_albums: i64,
    pub excluded_albums: i64,
    pub roots: Vec<OverviewRootSummary>,
    pub active_job: Option<OverviewActiveJob>,
    pub last_direct_run: Option<OverviewRecentDirectRun>,
    pub recent_undoable_apply: Option<OverviewUndoableApply>,
}

#[derive(Serialize)]
struct RootPinPayload {
    root_id: String,
    policy: &'static str,
    enabled: bool,
    has_rules: bool,
    profile_id: String,
    profile_revisions: Vec<String>,
    naming_revision: String,
    tagging_scripts_key: String,
}

fn policy_str(policy: IdentificationPolicy) -> &'static str {
    match policy {
        IdentificationPolicy::LocalMetadata => "local_metadata",
        IdentificationPolicy::Automatic => "automatic",
        IdentificationPolicy::Excluded => "excluded",
    }
}

/// Resolve each library folder's pinned management profile in
/// `library.library_roots` order, along with the root ids carrying subfolder
/// policy rules.
fn root_pins(
    stored: &LibraryManagement,
    library: &TypedLibrary,
    registry: &RootRegistry,
) -> (Vec<RootPinPayload>, Vec<String>) {
    let mut root_pins = Vec::with_capacity(library.library_roots.len());
    let mut ruled_root_ids = Vec::new();
    for root in &library.library_roots {
        let assignment = profile::root_assignment(stored, &root.id);
        let enabled = assignment.enabled;
        let resolved_profile = pin_profile(stored, &assignment).ok();
        let resolved_scripts = resolved_profile
            .as_ref()
            .and_then(|effective| pin_naming_scripts(stored, effective).ok());
        let resolved_tagging_key = resolved_profile.as_ref().and_then(|effective| {
            let mut pairs = Vec::with_capacity(effective.metadata.tagging_script_ids.len());
            for script_id in &effective.metadata.tagging_script_ids {
                let script = stored
                    .tagging_scripts
                    .iter()
                    .find(|script| &script.id == script_id)?;
                pairs.push(format!("{}:{}", script.id, script.revision));
            }
            Some(pairs.join("\n"))
        });
        let (profile_id, profile_revisions, naming_revision, tagging_scripts_key) =
            match (resolved_profile, resolved_scripts, resolved_tagging_key) {
                (Some(effective), Some((standard, multi_disc)), Some(tagging_key)) => {
                    let current_rev = profile_revision(&effective);
                    let mut revisions = vec![current_rev];
                    revisions.extend(profile::pre_migration_revisions(&effective));
                    let naming_rev = naming_policy_revision(&standard, multi_disc.as_ref());
                    (effective.id, revisions, naming_rev, tagging_key)
                }
                _ => (String::new(), Vec::new(), String::new(), String::new()),
            };
        let has_rules = registry
            .resolve(&root.id)
            .is_some_and(|resolved| !resolved.rules.is_empty());
        if has_rules {
            ruled_root_ids.push(root.id.clone());
        }
        root_pins.push(RootPinPayload {
            root_id: root.id.clone(),
            policy: policy_str(root.policy),
            enabled,
            has_rules,
            profile_id,
            profile_revisions,
            naming_revision,
            tagging_scripts_key,
        });
    }
    (root_pins, ruled_root_ids)
}

/// Whether any track of an album lies under a subfolder rule that refuses writes.
fn refuses_writes(registry: &RootRegistry, tracks: &[&OverviewRuledAlbumTrackRow]) -> bool {
    tracks.is_empty()
        || tracks.iter().any(|track| {
            registry.resolve(&track.root_id).is_none_or(|root| {
                matches!(
                    root.policy_for(&root.path.join(&track.relative_path)),
                    EffectivePolicy::LocalMetadata | EffectivePolicy::Excluded
                )
            })
        })
}

fn profile_name_from_json(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|value| {
            if value
                .get("root_profiles")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|map| map.len() > 1)
            {
                return Some("Folder defaults".to_owned());
            }
            value
                .pointer("/profile/name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

impl Management {
    /// Compute live pipeline counts, per-root status, active job, and recent
    /// undoable apply strictly from SQLite and live settings (zero disk I/O).
    pub fn overview(&self) -> Result<ManagementOverviewResponse, ManagementError> {
        let stored = self.settings()?;
        let library = self
            .parts
            .settings
            .library
            .get()
            .map_err(|error| ManagementError::Store(error.to_string()))?;
        let normalized_library = crate::policy::normalize(&library).ok();
        let policy_valid = normalized_library.is_some();
        let policy_rev = crate::policy::stored_revision(&library);
        let root_policy_revs: BTreeMap<String, String> = normalized_library
            .as_ref()
            .map(|norm| {
                norm.library_roots
                    .iter()
                    .map(|root| (root.id.clone(), crate::policy::root_revision(root)))
                    .collect()
            })
            .unwrap_or_default();
        let today_day = self.parts.clock.today_day();
        let now = self.parts.clock.now_secs();
        let registry = self.parts.core.live_registry();

        let (root_pins, ruled_root_ids) = root_pins(&stored, &library, &registry);
        let root_meta: Vec<(
            String,
            String,
            IdentificationPolicy,
            bool,
            String,
            RootActivationState,
        )> = library
            .library_roots
            .iter()
            .zip(&root_pins)
            .map(|(root, pin)| {
                let assignment = profile::root_assignment(&stored, &root.id);
                let assigned_profile_id = assignment
                    .profile_id
                    .clone()
                    .unwrap_or_else(|| stored.default_profile_id.clone());
                let root_policy_rev = root_policy_revs
                    .get(&root.id)
                    .cloned()
                    .unwrap_or_else(|| crate::policy::root_revision(root));
                let activation_state = if !active_automatic(Some(&assignment)) {
                    RootActivationState::Off
                } else if !policy_valid || pin.profile_id.is_empty() {
                    RootActivationState::Blocked
                } else if activation_is_current_for_root(
                    &stored,
                    &assignment,
                    Some(&root_policy_rev),
                    &policy_rev,
                ) || migration_carry_applies_for_root(
                    &stored,
                    &assignment,
                    Some(&root_policy_rev),
                    &policy_rev,
                ) {
                    RootActivationState::Active
                } else {
                    RootActivationState::Stale
                };
                (
                    root.id.clone(),
                    root.label.clone(),
                    root.policy,
                    pin.enabled,
                    assigned_profile_id,
                    activation_state,
                )
            })
            .collect();

        let pins_json = serde_json::to_string(&root_pins)?;
        let ruled_roots_json = (!ruled_root_ids.is_empty())
            .then(|| serde_json::to_string(&ruled_root_ids))
            .transpose()?;

        // Single read snapshot so pipeline counts, per-root counts, subfolder
        // policy adjustments, active job, recent direct run, and recent
        // undoable apply agree with each other.
        let (
            rows,
            ruled_albums,
            ruled_tracks,
            active_job,
            mut last_direct_run,
            ready_direct_snapshot,
            recent_undoable_apply,
        ) = self
            .parts
            .db
            .read_long("management.overview", &CancelFlag::never(), |conn| {
                let mut counts_stmt =
                    conn.prepare_cached(super::sql::OVERVIEW_ROOT_COUNTS.text())?;
                let rows = counts_stmt
                    .query_map(params![pins_json], OverviewRootCountRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                let (ruled_albums, ruled_tracks) =
                    if let Some(ruled_json) = ruled_roots_json.as_deref() {
                        let mut albums_stmt =
                            conn.prepare_cached(super::sql::OVERVIEW_RULED_ALBUMS.text())?;
                        let albums = albums_stmt
                            .query_map(params![pins_json, ruled_json], OverviewRuledAlbumRow::read)?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        let mut tracks_stmt =
                            conn.prepare_cached(super::sql::OVERVIEW_RULED_ALBUM_TRACKS.text())?;
                        let tracks = tracks_stmt
                            .query_map(params![ruled_json], OverviewRuledAlbumTrackRow::read)?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        (albums, tracks)
                    } else {
                        (Vec::new(), Vec::new())
                    };

                let active_job = conn
                    .prepare_cached(super::sql::OVERVIEW_ACTIVE_JOB.text())?
                    .query_row([], OverviewActiveJobRow::read)
                    .optional()?
                    .map(|row| OverviewActiveJob {
                        job_id: row.id,
                        mode: row.mode,
                        phase: row.phase,
                        state: row.state,
                        expected_work_count: row.expected_work_count,
                        completed_count: row.completed_count,
                        succeeded_count: row.succeeded_count,
                        failed_count: row.failed_count,
                        created_at: at_secs(row.created_at),
                        updated_at: at_secs(row.updated_at),
                    });

                let (last_direct_run, ready_direct_snapshot) = match conn
                    .prepare_cached(super::sql::OVERVIEW_LAST_DIRECT_RUN.text())?
                    .query_row([], OverviewLastDirectRunRow::read)
                    .optional()?
                {
                    Some(row) => {
                        let intent: JobIntent =
                            serde_json::from_str(&row.intent_json).unwrap_or_default();
                        let state_eligible = match row.state {
                            OperationState::Ready => {
                                row.preview_expires_at.is_none_or(|exp| at_secs(exp) > now)
                            }
                            OperationState::Succeeded | OperationState::Failed => true,
                            _ => false,
                        };
                        if intent.direct_apply && state_eligible {
                            let summary: Summary =
                                serde_json::from_str(&row.summary_json).unwrap_or_default();
                            let legacy_missing_bundles = summary.bundle_count > 0
                                && summary.ready_bundle_count == 0
                                && summary.needs_call_bundle_count == 0
                                && summary.organized_bundle_count == 0
                                && summary.deferred_bundle_count == 0;
                            let (blocked_albums, organized_albums, deferred_albums, stale_albums) =
                                if legacy_missing_bundles {
                                    let buckets =
                                        store::preview_album_bucket_counts(conn, &row.id)?;
                                    (
                                        buckets.needs_call,
                                        (buckets.organized - buckets.deferred_no_change)
                                            + summary.organized_album_count,
                                        buckets.deferred,
                                        buckets.stale,
                                    )
                                } else if summary.stale_count > 0 {
                                    let buckets =
                                        store::preview_album_bucket_counts(conn, &row.id)?;
                                    (
                                        summary.needs_call_bundle_count,
                                        (summary.organized_bundle_count
                                            - summary.deferred_no_change_bundle_count)
                                            + summary.organized_album_count,
                                        summary.deferred_bundle_count,
                                        buckets.stale,
                                    )
                                } else {
                                    (
                                        summary.needs_call_bundle_count,
                                        (summary.organized_bundle_count
                                            - summary.deferred_no_change_bundle_count)
                                            + summary.organized_album_count,
                                        summary.deferred_bundle_count,
                                        0,
                                    )
                                };
                            if blocked_albums > 0
                                || row.failed_albums > 0
                                || deferred_albums > 0
                                || row.state == OperationState::Ready
                                || row.state == OperationState::Failed
                            {
                                let ready_snapshot = if row.state == OperationState::Ready {
                                    store::snapshot(conn, &row.id)?
                                } else {
                                    None
                                };
                                (
                                    Some(OverviewRecentDirectRun {
                                        job_id: row.id,
                                        mode: row.mode,
                                        phase: row.phase,
                                        state: row.state,
                                        written_albums: row.written_albums,
                                        organized_albums,
                                        failed_albums: row.failed_albums,
                                        blocked_albums,
                                        deferred_albums,
                                        stale_albums,
                                        stale: false,
                                        updated_at: at_secs(row.updated_at),
                                    }),
                                    ready_snapshot,
                                )
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        }
                    }
                    None => (None, None),
                };

                let mut undo_stmt =
                    conn.prepare_cached(super::sql::OVERVIEW_RECENT_UNDOABLE_APPLIES.text())?;
                let candidates = undo_stmt
                    .query_map([], OverviewUndoableApplyRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut recent_undoable = None;
                for candidate in candidates {
                    let undo = store::undo_counts(conn, &candidate.id, today_day)?;
                    if undo.available > 0 {
                        recent_undoable = Some(OverviewUndoableApply {
                            job_id: candidate.id,
                            mode: candidate.mode,
                            profile_name: profile_name_from_json(&candidate.profile_snapshot_json),
                            succeeded_count: candidate.succeeded_count,
                            operation_row_revision: candidate.row_revision,
                            undo_available_count: undo.available,
                            undo_expires_at: undo.first_expiry_day.map(|day| day as f64 * 86_400.0),
                            completed_at: at_secs(candidate.completed_at),
                        });
                        break;
                    }
                }

                Ok::<_, ManagementError>((
                    rows,
                    ruled_albums,
                    ruled_tracks,
                    active_job,
                    last_direct_run,
                    ready_direct_snapshot,
                    recent_undoable,
                ))
            })?;

        if let (Some(run), Some(snapshot)) =
            (last_direct_run.as_mut(), ready_direct_snapshot.as_ref())
        {
            run.stale = !self.stale_reasons(snapshot).is_empty();
        }

        let mut by_root: BTreeMap<String, OverviewRootCountRow> = rows
            .into_iter()
            .map(|row| (row.root_id.clone(), row))
            .collect();

        if !ruled_albums.is_empty() {
            let mut tracks_by_album: HashMap<&str, Vec<&OverviewRuledAlbumTrackRow>> =
                HashMap::new();
            for track in &ruled_tracks {
                tracks_by_album
                    .entry(track.album_id.as_str())
                    .or_default()
                    .push(track);
            }
            for album in &ruled_albums {
                let Some(entry) = by_root.get_mut(&album.root_id) else {
                    continue;
                };
                let sql_policy_allowed =
                    !matches!(album.root_policy.as_str(), "local_metadata" | "excluded");
                let effective_allowed = !refuses_writes(
                    &registry,
                    tracks_by_album
                        .get(album.album_id.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                );

                let base_actionable = album.root_enabled
                    && !album.has_disabled_track
                    && !album.has_held_track
                    && (album.is_matched || (album.is_custom && !album.is_flagged))
                    && !album.is_excluded
                    && !album.is_taken_over
                    && !album.is_organized
                    && !album.has_queue_error;
                let sql_allowed = sql_policy_allowed && !album.has_disallowed_root_track;
                let waiting_clean = !(album.is_managed_but_for_sources && album.has_deferred_retry);
                let sql_waiting = base_actionable && sql_allowed && waiting_clean;
                let eff_waiting = base_actionable && effective_allowed && waiting_clean;
                entry.waiting_clean_albums += i64::from(eff_waiting) - i64::from(sql_waiting);

                let sql_stale = base_actionable && sql_allowed && album.has_stale_rules;
                let eff_stale = base_actionable && effective_allowed && album.has_stale_rules;
                entry.stale_rules_albums += i64::from(eff_stale) - i64::from(sql_stale);

                let base_needs_call = album.root_enabled
                    && !album.is_excluded
                    && (album.is_taken_over || album.has_queue_error || album.is_flagged);
                let sql_needs_call = base_needs_call && sql_policy_allowed;
                let eff_needs_call = base_needs_call && effective_allowed;
                entry.needs_call_albums += i64::from(eff_needs_call) - i64::from(sql_needs_call);

                let base_needs_id =
                    album.is_flagged || album.is_looks_wrong || album.has_pending_review;
                let sql_needs_id = base_needs_id && sql_policy_allowed;
                let eff_needs_id = base_needs_id && effective_allowed;
                entry.needs_identification_albums +=
                    i64::from(eff_needs_id) - i64::from(sql_needs_id);
            }
        }

        let mut total_albums = 0;
        let mut matched_albums = 0;
        let mut needs_identification_albums = 0;
        let mut organized_albums = 0;
        let mut stale_rules_albums = 0;
        let mut waiting_clean_albums = 0;
        let mut needs_call_albums = 0;
        let mut excluded_albums = 0;

        for row in by_root.values() {
            total_albums += row.total_albums;
            matched_albums += row.matched_albums;
            needs_identification_albums += row.needs_identification_albums;
            organized_albums += row.organized_albums;
            stale_rules_albums += row.stale_rules_albums;
            waiting_clean_albums += row.waiting_clean_albums;
            needs_call_albums += row.needs_call_albums;
            excluded_albums += row.excluded_albums;
        }

        let roots = root_meta
            .into_iter()
            .map(
                |(root_id, name, policy, enabled, assigned_profile_id, activation_state)| {
                    let counts = by_root.get(&root_id);
                    OverviewRootSummary {
                        root_id,
                        name,
                        policy,
                        enabled,
                        assigned_profile_id,
                        activation_state,
                        waiting_clean_albums: counts.map_or(0, |c| c.waiting_clean_albums),
                        organized_albums: counts.map_or(0, |c| c.organized_albums),
                        stale_rules_albums: counts.map_or(0, |c| c.stale_rules_albums),
                        needs_call_albums: counts.map_or(0, |c| c.needs_call_albums),
                    }
                },
            )
            .collect();

        Ok(ManagementOverviewResponse {
            total_albums,
            matched_albums,
            needs_identification_albums,
            organized_albums,
            stale_rules_albums,
            waiting_clean_albums,
            needs_call_albums,
            excluded_albums,
            roots,
            active_job,
            last_direct_run,
            recent_undoable_apply,
        })
    }

    /// Album ids that follow older rules than their current root assignments,
    /// matching the overview's `stale_rules_albums` after subfolder policy
    /// checks. Blocking.
    pub(super) fn stale_rules_album_ids(&self) -> Result<HashSet<String>, ManagementError> {
        let stored = self.settings()?;
        let library = self
            .parts
            .settings
            .library
            .get()
            .map_err(|error| ManagementError::Store(error.to_string()))?;
        let registry = self.parts.core.live_registry();
        let (pins, ruled_root_ids) = root_pins(&stored, &library, &registry);
        let pins_json = serde_json::to_string(&pins)?;
        let ruled_roots_json = (!ruled_root_ids.is_empty())
            .then(|| serde_json::to_string(&ruled_root_ids))
            .transpose()?;
        let ruled_for_rows = ruled_roots_json.as_deref().unwrap_or("[]");
        self.parts.db.read_long(
            "management.stale_rules_album_ids",
            &CancelFlag::never(),
            |conn| {
                // A background read whose statements must agree: one
                // snapshot, so the stale albums and their ruled tracks are
                // paired from the same state.
                let rows = conn
                    .prepare_cached(super::sql::OVERVIEW_STALE_RULES_ALBUMS.text())?
                    .query_map(
                        params![pins_json, ruled_for_rows],
                        OverviewStaleRulesAlbumRow::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if rows.is_empty() {
                    return Ok::<_, ManagementError>(HashSet::new());
                }
                let mut tracks_by_album: HashMap<String, Vec<OverviewRuledAlbumTrackRow>> =
                    HashMap::new();
                if ruled_roots_json.is_some() {
                    let ruled_candidates: Vec<&str> = rows
                        .iter()
                        .filter(|row| row.touches_ruled_root)
                        .map(|row| row.album_id.as_str())
                        .collect();
                    if !ruled_candidates.is_empty() {
                        let candidates_json = serde_json::to_string(&ruled_candidates)?;
                        let tracks = conn
                            .prepare_cached(super::sql::RULED_TRACKS_OF_ALBUMS.text())?
                            .query_map(params![candidates_json], OverviewRuledAlbumTrackRow::read)?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        for track in tracks {
                            tracks_by_album
                                .entry(track.album_id.clone())
                                .or_default()
                                .push(track);
                        }
                    }
                }
                let mut stale = HashSet::new();
                for row in rows {
                    let allowed = match tracks_by_album.get(&row.album_id) {
                        Some(tracks) => {
                            let refs: Vec<&OverviewRuledAlbumTrackRow> = tracks.iter().collect();
                            !refuses_writes(&registry, &refs)
                        }
                        None => row.sql_policy_allowed,
                    };
                    if allowed {
                        stale.insert(row.album_id);
                    }
                }
                Ok(stale)
            },
        )
    }
}
