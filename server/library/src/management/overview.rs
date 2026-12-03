//! Live status and pipeline counts for Library Management, computed strictly
//! from SQLite and live settings with zero disk I/O.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::models::ManagementError;
use super::profile;
use super::service::Management;
use super::settings::{
    activation_is_current_for_root, active_automatic, migration_carry_applies_for_root,
    naming_policy_revision, pin_naming_scripts, pin_profile, profile_revision,
};
use super::sql::{OverviewActiveJobRow, OverviewRootCountRow, OverviewUndoableApplyRow};
use super::store;
use crate::clock::at_secs;
use crate::jobs::{ManagementPhase, OperationState};
use droppedneedle_kernel::runtime_config::secret_sections::IdentificationPolicy;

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

/// Pipeline counts, per-root breakdown, active job, and recent undoable apply.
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
    pub recent_undoable_apply: Option<OverviewUndoableApply>,
}

#[derive(Serialize)]
struct RootPinPayload {
    root_id: String,
    policy: &'static str,
    enabled: bool,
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

        let mut root_pins: Vec<RootPinPayload> = Vec::with_capacity(library.library_roots.len());
        let mut root_meta: Vec<(
            String,
            String,
            IdentificationPolicy,
            bool,
            String,
            RootActivationState,
        )> = Vec::with_capacity(library.library_roots.len());

        for root in &library.library_roots {
            let assignment = profile::root_assignment(&stored, &root.id);
            let enabled = assignment.enabled;
            let assigned_profile_id = assignment
                .profile_id
                .clone()
                .unwrap_or_else(|| stored.default_profile_id.clone());
            let resolved_profile = pin_profile(&stored, &assignment).ok();
            let resolved_scripts = resolved_profile
                .as_ref()
                .and_then(|effective| pin_naming_scripts(&stored, effective).ok());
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

            let root_policy_rev = root_policy_revs
                .get(&root.id)
                .cloned()
                .unwrap_or_else(|| crate::policy::root_revision(root));
            let activation_state = if !active_automatic(Some(&assignment)) {
                RootActivationState::Off
            } else if !policy_valid
                || resolved_profile.is_none()
                || resolved_scripts.is_none()
                || resolved_tagging_key.is_none()
            {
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

            root_pins.push(RootPinPayload {
                root_id: root.id.clone(),
                policy: policy_str(root.policy),
                enabled,
                profile_id,
                profile_revisions,
                naming_revision,
                tagging_scripts_key,
            });
            root_meta.push((
                root.id.clone(),
                root.label.clone(),
                root.policy,
                enabled,
                assigned_profile_id,
                activation_state,
            ));
        }

        let pins_json = serde_json::to_string(&root_pins)?;

        // Single read snapshot so pipeline counts, per-root counts, active job,
        // and recent undoable apply agree with each other.
        let (rows, active_job, recent_undoable_apply) =
            self.parts.db.read_blocking("management.overview", |conn| {
                let mut counts_stmt =
                    conn.prepare_cached(super::sql::OVERVIEW_ROOT_COUNTS.text())?;
                let rows = counts_stmt
                    .query_map(params![pins_json], OverviewRootCountRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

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

                Ok::<_, ManagementError>((rows, active_job, recent_undoable))
            })?;

        let mut by_root: BTreeMap<String, OverviewRootCountRow> = BTreeMap::new();
        let mut total_albums = 0;
        let mut matched_albums = 0;
        let mut needs_identification_albums = 0;
        let mut organized_albums = 0;
        let mut stale_rules_albums = 0;
        let mut waiting_clean_albums = 0;
        let mut needs_call_albums = 0;
        let mut excluded_albums = 0;

        for row in rows {
            total_albums += row.total_albums;
            matched_albums += row.matched_albums;
            needs_identification_albums += row.needs_identification_albums;
            organized_albums += row.organized_albums;
            stale_rules_albums += row.stale_rules_albums;
            waiting_clean_albums += row.waiting_clean_albums;
            needs_call_albums += row.needs_call_albums;
            excluded_albums += row.excluded_albums;
            by_root.insert(row.root_id.clone(), row);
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
            recent_undoable_apply,
        })
    }
}
