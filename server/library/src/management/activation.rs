//! Turning automatic management on for a library folder: either a fast
//! stateless 5-album sample check (`activation_preflight`) or a full dry run
//! (a preview of the whole folder under the proposed settings, which changes
//! nothing), followed by confirmation that saves the settings with the proof's
//! pins. Automatic runs only go ahead while those pins still match, so a
//! widening profile change or a change to that folder's rules needs a new
//! check.

use std::collections::BTreeSet;
use std::sync::Arc;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::runtime_config::sections::{LibraryManagement, UnmatchedAlbumsPolicy};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::enrich::LiveSources;
use super::models::{
    AlbumBucket, AlbumRiskTier, Eligibility, JobDetail, JobIntent, JobMode, ManagementError,
    Origin, PlannedItem, PreviewHandle, Selection, SelectionKind, album_will_fetch_on_apply,
    classify_album_bucket, classify_album_risk,
};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts};
use super::sample::{SamplePathChangeView, SampleTagChangeView};
use super::selection::{self, AlbumScope};
use super::service::{DirectOrganizeRequest, JobSpec, Management, PREVIEW_EXPIRED, stale};
use super::store::{self, PreflightAlbumCandidate};
use crate::management::settings::service::{ActivationProofPins, LibraryManagementService};
use crate::management::settings::settings_revision;
use crate::preview::{ACTIVATION_PREFLIGHT, TokenFault};
use crate::publish::snapshots::sha256_hex;
use crate::settings_models::LibraryManagementSettingsResponse;

/// How a dry run ends once it has proved the settings that were saved.
const ACTIVATION_CONFIRMED: &str = "ACTIVATION_CONFIRMED";

/// Default number of albums sampled by stateless activation preflight.
const DEFAULT_PREFLIGHT_SAMPLE_SIZE: usize = 5;

/// Upper bound on albums sampled by stateless activation preflight.
const MAX_PREFLIGHT_SAMPLE_SIZE: usize = 20;

/// Cap on per-album path samples in a preflight receipt.
const MAX_PREFLIGHT_PATHS: usize = 8;

/// Cap on per-album tag diff samples in a preflight receipt.
const MAX_PREFLIGHT_TAG_CHANGES: usize = 16;

/// A dry run request for one library folder.
pub struct ActivationRequest {
    pub root_id: String,
    pub settings: LibraryManagement,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    pub idempotency_key: Option<String>,
}

/// A stateless sample-check preflight request for one library folder.
pub struct ActivationPreflightRequest {
    pub root_id: String,
    pub settings: LibraryManagement,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    pub sample_size: Option<usize>,
}

/// Sampling bucket that placed an album into a stateless activation preflight
/// receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreflightStratum {
    MultiDisc,
    Compilation,
    WithArtwork,
    Unmatched,
    Unconfirmed,
    Standard,
    Fill,
}

/// One sampled album in a stateless activation preflight response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActivationPreflightAlbumView {
    pub local_album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
    pub year: Option<i64>,
    pub stratum: PreflightStratum,
    pub bucket: AlbumBucket,
    pub risk: AlbumRiskTier,
    pub track_count: usize,
    pub tag_change_count: usize,
    pub path_change_count: usize,
    pub sidecar_change_count: usize,
    pub artwork_change_count: usize,
    pub lyrics_files_count: usize,
    pub blocked_count: usize,
    pub warning_count: usize,
    pub will_fetch_on_apply: Vec<String>,
    pub sample_paths: Vec<SamplePathChangeView>,
    pub sample_tag_changes: Vec<SampleTagChangeView>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

/// Stateless activation sample-check response. Nothing is written to the
/// database or disk.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ActivationPreflightResponse {
    pub preflight_token: String,
    pub root_id: String,
    pub profile_revision: String,
    pub naming_revision: String,
    pub root_policy_revision: String,
    pub proposed_settings_revision: String,
    pub expires_at: f64,
    pub total_root_albums: usize,
    pub waiting_unorganized_albums: usize,
    pub sampled_albums: Vec<ActivationPreflightAlbumView>,
}

/// One dry run offered as proof.
pub struct ActivationProof {
    pub root_id: String,
    pub job_id: String,
    pub preview_token: String,
}

/// One stateless preflight sample check offered as proof.
pub struct ActivationPreflightProof {
    pub root_id: String,
    pub preflight_token: String,
    pub proposed_settings_revision: String,
    pub profile_revision: String,
    pub naming_revision: String,
    pub root_policy_revision: String,
    pub expires_at: Option<f64>,
}

/// Save settings with the dry runs and/or preflight proofs that confirm them.
pub struct ActivationConfirm {
    pub settings: LibraryManagement,
    pub proofs: Vec<ActivationProof>,
    pub preflight_proofs: Vec<ActivationPreflightProof>,
    pub expected_settings_revision: String,
    pub confirmation: bool,
    pub organize_existing: bool,
}

/// A settings refusal as a management one.
fn settings_error(error: SettingsError) -> ManagementError {
    match error {
        SettingsError::InvalidInput { message }
        | SettingsError::ActivationConfirmationRequired { message } => {
            ManagementError::Invalid(message)
        }
        refused @ SettingsError::InvalidField { .. } => {
            ManagementError::Invalid(refused.to_string())
        }
        SettingsError::StaleRevision { message } => ManagementError::Conflict(message),
        other => ManagementError::Store(format!("{other:?}")),
    }
}

fn preflight_material(
    root_id: &str,
    current_settings_revision: &str,
    proposed_settings_revision: &str,
    profile_revision: &str,
    naming_revision: &str,
    root_policy_revision: &str,
) -> String {
    format!(
        "{root_id}\0{current_settings_revision}\0{proposed_settings_revision}\0{profile_revision}\0{naming_revision}\0{root_policy_revision}"
    )
}

fn value_to_strings(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(text) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![text.clone()]
            }
        }
        serde_json::Value::Bool(flag) => vec![flag.to_string()],
        serde_json::Value::Number(num) => vec![num.to_string()],
        serde_json::Value::Array(items) => items.iter().flat_map(value_to_strings).collect(),
        serde_json::Value::Object(_) => vec![value.to_string()],
    }
}

/// Stratified selection across a root's albums: one representative from each
/// distinctive shape first (multi-disc, compilation, with artwork,
/// unconfirmed/unmatched, standard), then an evenly-spaced stride across the
/// remaining pool up to `target`. Prefers waiting unorganized albums first.
fn select_stratified_sample(
    candidates: &[PreflightAlbumCandidate],
    target: usize,
    unmatched_policy: UnmatchedAlbumsPolicy,
) -> Vec<(PreflightAlbumCandidate, PreflightStratum)> {
    if candidates.is_empty() || target == 0 {
        return Vec::new();
    }
    let unorganized: Vec<&PreflightAlbumCandidate> =
        candidates.iter().filter(|c| !c.is_organized).collect();
    let organized: Vec<&PreflightAlbumCandidate> =
        candidates.iter().filter(|c| c.is_organized).collect();
    let primary: Vec<&PreflightAlbumCandidate> = if unorganized.len() >= target {
        unorganized
    } else {
        let mut combined = unorganized;
        combined.extend(organized);
        combined
    };

    let mut picked: Vec<(PreflightAlbumCandidate, PreflightStratum)> = Vec::with_capacity(target);
    let mut picked_ids: BTreeSet<&str> = BTreeSet::new();

    let mut try_pick =
        |stratum: PreflightStratum, predicate: &dyn Fn(&PreflightAlbumCandidate) -> bool| -> bool {
            if picked.len() >= target {
                return false;
            }
            if let Some(candidate) = primary
                .iter()
                .copied()
                .find(|c| !picked_ids.contains(c.id.as_str()) && predicate(c))
            {
                picked_ids.insert(candidate.id.as_str());
                picked.push((candidate.clone(), stratum));
                return true;
            }
            false
        };

    try_pick(PreflightStratum::MultiDisc, &|c| c.max_disc > 1);
    try_pick(PreflightStratum::Compilation, &|c| c.is_compilation);
    try_pick(PreflightStratum::WithArtwork, &|c| c.has_cover);
    match unmatched_policy {
        UnmatchedAlbumsPolicy::LocalTags => {
            if !try_pick(PreflightStratum::Unmatched, &|c| !c.is_matched) {
                try_pick(PreflightStratum::Unconfirmed, &|c| c.is_unconfirmed);
            }
        }
        UnmatchedAlbumsPolicy::Skip => {
            if !try_pick(PreflightStratum::Unconfirmed, &|c| c.is_unconfirmed) {
                try_pick(PreflightStratum::Unmatched, &|c| !c.is_matched);
            }
        }
    }
    try_pick(PreflightStratum::Standard, &|c| {
        c.is_matched && !c.is_unconfirmed && c.max_disc <= 1 && !c.is_compilation
    });

    if picked.len() < target {
        let remaining: Vec<&PreflightAlbumCandidate> = primary
            .iter()
            .copied()
            .filter(|c| !picked_ids.contains(c.id.as_str()))
            .collect();
        let need = target - picked.len();
        if remaining.len() <= need {
            for candidate in remaining {
                picked_ids.insert(candidate.id.as_str());
                picked.push((candidate.clone(), PreflightStratum::Fill));
            }
        } else {
            let step = remaining.len() as f64 / need as f64;
            for slot in 0..need {
                let idx = ((slot as f64) * step).floor() as usize;
                let idx = idx.min(remaining.len() - 1);
                if let Some(candidate) = remaining.get(idx).copied()
                    && picked_ids.insert(candidate.id.as_str())
                {
                    picked.push((candidate.clone(), PreflightStratum::Fill));
                }
            }
            if picked.len() < target {
                for candidate in remaining {
                    if picked.len() >= target {
                        break;
                    }
                    if picked_ids.insert(candidate.id.as_str()) {
                        picked.push((candidate.clone(), PreflightStratum::Fill));
                    }
                }
            }
        }
    }

    picked
}

/// Rank tag fields so human-readable tags appear ahead of opaque IDs and
/// fingerprints in sample previews.
fn tag_change_priority(field: &str) -> u8 {
    match field {
        "title" | "artist" | "album_artist" | "album" | "date" | "original_date" | "genre"
        | "track_number" | "total_tracks" | "disc_number" | "total_discs" => 0,
        f if f == "acoustid_fingerprint"
            || f == "acoustid_id"
            || f.starts_with("musicbrainz_")
            || f.starts_with("replaygain_") =>
        {
            2
        }
        _ => 1,
    }
}

fn summarize_preflight_album(
    candidate: &PreflightAlbumCandidate,
    stratum: PreflightStratum,
    items: &[PlannedItem],
) -> ActivationPreflightAlbumView {
    let bucket = classify_album_bucket(items);
    let risk = classify_album_risk(items);
    let will_fetch_on_apply = album_will_fetch_on_apply(items);

    let mut tag_change_count = 0usize;
    let mut path_change_count = 0usize;
    let mut sidecar_change_count = 0usize;
    let mut artwork_change_count = 0usize;
    let mut lyrics_files_count = 0usize;
    let mut blocked_count = 0usize;
    let mut warnings = Vec::new();
    let mut blockers = Vec::new();
    let mut seen_warnings = BTreeSet::new();
    let mut seen_blockers = BTreeSet::new();
    let mut sample_tag_changes = Vec::new();
    let mut seen_tag_fields = BTreeSet::new();

    for item in items {
        let counts = super::models::diff_change_counts(&item.diff);
        if counts.tags_changed {
            tag_change_count += 1;
        }
        if counts.path_changed {
            path_change_count += 1;
        }
        sidecar_change_count += counts.sidecar_files;
        if counts.artwork_changed {
            artwork_change_count += 1;
        }
        lyrics_files_count += counts.lyrics_files;
        if item.eligibility == Eligibility::Blocked {
            blocked_count += 1;
        }
        for warning in &item.facts.warnings {
            if seen_warnings.insert(warning.clone()) {
                warnings.push(warning.clone());
            }
        }
        for blocker in &item.facts.blockers {
            if seen_blockers.insert(blocker.clone()) {
                blockers.push(blocker.clone());
            }
        }
        for mutation in &item.diff.field_mutations {
            if seen_tag_fields.insert(mutation.name.clone()) {
                sample_tag_changes.push(SampleTagChangeView {
                    field: mutation.name.clone(),
                    before: value_to_strings(&mutation.before),
                    after: value_to_strings(&mutation.after),
                });
            }
        }
    }
    sample_tag_changes.sort_by_key(|change| tag_change_priority(&change.field));
    sample_tag_changes.truncate(MAX_PREFLIGHT_TAG_CHANGES);

    let mut sample_paths: Vec<SamplePathChangeView> = Vec::new();
    for item in items.iter().filter(|i| i.diff.path_changed) {
        if sample_paths.len() >= MAX_PREFLIGHT_PATHS {
            break;
        }
        sample_paths.push(SamplePathChangeView {
            before_relative_path: item.source_rel.clone(),
            after_relative_path: item
                .dest_rel
                .clone()
                .unwrap_or_else(|| item.source_rel.clone()),
            changed: true,
        });
    }
    for item in items.iter().filter(|i| !i.diff.path_changed) {
        if sample_paths.len() >= MAX_PREFLIGHT_PATHS {
            break;
        }
        sample_paths.push(SamplePathChangeView {
            before_relative_path: item.source_rel.clone(),
            after_relative_path: item
                .dest_rel
                .clone()
                .unwrap_or_else(|| item.source_rel.clone()),
            changed: false,
        });
    }

    ActivationPreflightAlbumView {
        local_album_id: candidate.id.clone(),
        album_title: candidate.title.clone(),
        artist_name: candidate.album_artist_name.clone(),
        year: candidate.year,
        stratum,
        bucket,
        risk,
        track_count: items.len(),
        tag_change_count,
        path_change_count,
        sidecar_change_count,
        artwork_change_count,
        lyrics_files_count,
        blocked_count,
        warning_count: warnings.len(),
        will_fetch_on_apply,
        sample_paths,
        sample_tag_changes,
        warnings,
        blockers,
    }
}

impl Management {
    /// The library policy revision activation pins compare against (the
    /// settings' own revision of the roots and rules).
    pub(super) fn activation_policy_revision(&self) -> Result<String, ManagementError> {
        self.parts
            .core
            .policy_revision()
            .map_err(|error| ManagementError::Store(error.to_string()))
    }

    /// The per-root policy revision for one configured library folder.
    pub(super) fn activation_root_policy_revision(
        &self,
        root_id: &str,
    ) -> Result<String, ManagementError> {
        if let Some(settings) = self.parts.settings.library.read() {
            let normalized =
                crate::policy::normalize(&settings).unwrap_or_else(|_| (**settings).clone());
            if let Some(root) = normalized
                .library_roots
                .iter()
                .find(|root| root.id == root_id)
            {
                return Ok(crate::policy::root_revision(root));
            }
        }
        let registry = self.parts.core.live_registry();
        if let Some(root) = registry.resolve(root_id) {
            return Ok(crate::policy::scan_root_revision(root));
        }
        Err(ManagementError::Invalid(format!(
            "Unknown library folder '{root_id}'."
        )))
    }

    /// The settings page's service.
    fn settings_service(&self) -> Arc<LibraryManagementService> {
        self.parts.management_settings.clone()
    }

    /// Stateless stratified sample check for turning on automatic management
    /// for one folder. Strictly read-only: writes zero jobs, zero plan rows,
    /// zero blobs, zero network calls, zero audio decode. Blocking.
    pub fn activation_preflight(
        &self,
        request: ActivationPreflightRequest,
        actor: &str,
    ) -> Result<ActivationPreflightResponse, ManagementError> {
        self.refuse_while_off()?;
        let proposed = self
            .settings_service()
            .prepare_activation(
                request.settings,
                &request.root_id,
                &request.expected_settings_revision,
            )
            .map_err(settings_error)?;
        let registry = self.registry_at(
            &request.expected_policy_revision,
            "The library folders or their rules changed since this page loaded. Reload the page and try again.",
        )?;
        let root = registry
            .resolve(&request.root_id)
            .ok_or_else(|| ManagementError::Invalid("Unknown library folder.".to_owned()))?;
        let root_policy_revision = crate::policy::scan_root_revision(root);
        let assignment = profile::root_assignment(&proposed, &request.root_id);
        let pinned = profile::pin_assignment(&proposed, &assignment)?;
        let revisions = profile::revisions(&proposed, &pinned, registry.fingerprint());
        let proposed_revision = settings_revision(&proposed);
        let sample_size = request
            .sample_size
            .unwrap_or(DEFAULT_PREFLIGHT_SAMPLE_SIZE)
            .clamp(1, MAX_PREFLIGHT_SAMPLE_SIZE);

        let mut profile_revisions = vec![revisions.profile.clone()];
        profile_revisions.extend(profile::pre_migration_revisions(&pinned.profile));
        let profile_revisions_json = serde_json::to_string(&profile_revisions)?;
        let tagging_scripts_key = pinned
            .tagging_scripts
            .iter()
            .map(|script| format!("{}:{}", script.id, script.revision))
            .collect::<Vec<_>>()
            .join("\n");
        let root_disallowed = matches!(
            root.policy,
            crate::scan::models::EffectivePolicy::Excluded
                | crate::scan::models::EffectivePolicy::LocalMetadata
        );
        let allow_unmatched =
            pinned.profile.identity.unmatched_albums == UnmatchedAlbumsPolicy::LocalTags;

        let (total_root_albums, waiting_unorganized_albums, picked_with_tracks) = self
            .parts
            .db
            .read_blocking("management.activation_preflight_sample", |conn| {
                let candidates = store::activation_preflight_albums(
                    conn,
                    &request.root_id,
                    &pinned.profile.id,
                    &profile_revisions_json,
                    &revisions.naming,
                    &tagging_scripts_key,
                )?;
                let total = candidates.len();
                let waiting = if root_disallowed {
                    0
                } else {
                    candidates
                        .iter()
                        .filter(|c| {
                            let eligible_identity = c.is_matched
                                || (c.is_custom && !c.is_flagged)
                                || (allow_unmatched && !c.is_unconfirmed);
                            eligible_identity
                                && !c.is_excluded
                                && !c.is_taken_over
                                && !c.is_organized
                                && !c.has_queue_error
                        })
                        .count()
                };
                let picked = select_stratified_sample(
                    &candidates,
                    sample_size,
                    pinned.profile.identity.unmatched_albums,
                );
                let mut loaded = Vec::with_capacity(picked.len());
                for (candidate, stratum) in picked {
                    let scope = AlbumScope {
                        album_id: candidate.id.clone(),
                        album_revision: candidate.row_revision,
                        track_ids: None,
                    };
                    let tracks = selection::tracks(conn, &scope)?;
                    if !tracks.is_empty() {
                        loaded.push((candidate, stratum, scope, tracks));
                    }
                }
                Ok::<_, ManagementError>((total, waiting, loaded))
            })?;

        let scripts = CompiledScripts::new(&pinned);
        let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
            ManagementError::Conflict(format!("No library folder can be written: {error}"))
        })?;
        let ctx = PlanContext {
            parts: &self.parts,
            pinned: &pinned,
            scripts: &scripts,
            sandbox: &sandbox,
            registry: &registry,
            target_root: None,
            manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
            tag_edit: None,
            job_id: "activation-preflight",
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            wide: true,
            activation_dry_run: true,
            live: LiveSources::NONE,
            persist_side_effects: false,
            hash_source_files: false,
            defer_unmanaged_hash: false,
            force_local_tags: false,
            persisted_blobs: std::sync::Mutex::default(),
            folders: std::sync::Mutex::default(),
        };

        let mut sampled_albums = Vec::with_capacity(picked_with_tracks.len());
        for (idx, (candidate, stratum, scope, tracks)) in picked_with_tracks.into_iter().enumerate()
        {
            let items = planner::plan_album(&ctx, &scope, &tracks, 0, idx as i64, true, None)?;
            sampled_albums.push(summarize_preflight_album(&candidate, stratum, &items));
        }

        let issued = self.parts.clock.now_secs() as i64;
        let retention_secs = proposed.preview_retention_hours.max(1).saturating_mul(3600);
        let expires_at = issued.saturating_add(retention_secs);
        let material = preflight_material(
            &request.root_id,
            &request.expected_settings_revision,
            &proposed_revision,
            &revisions.profile,
            &revisions.naming,
            &root_policy_revision,
        );
        let preflight_token = crate::preview::issue_until(
            &self.parts.settings,
            ACTIVATION_PREFLIGHT,
            actor,
            &material,
            issued,
            expires_at,
        );

        Ok(ActivationPreflightResponse {
            preflight_token,
            root_id: request.root_id,
            profile_revision: revisions.profile,
            naming_revision: revisions.naming,
            root_policy_revision,
            proposed_settings_revision: proposed_revision,
            expires_at: expires_at as f64,
            total_root_albums,
            waiting_unorganized_albums,
            sampled_albums,
        })
    }

    /// Start a dry run of one folder under proposed settings. Blocking.
    pub fn create_activation(
        &self,
        request: ActivationRequest,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        let proposed = self
            .settings_service()
            .prepare_activation(
                request.settings,
                &request.root_id,
                &request.expected_settings_revision,
            )
            .map_err(settings_error)?;
        let registry = self.registry_at(
            &request.expected_policy_revision,
            "The library folders or their rules changed since this page loaded. Reload the page and try again.",
        )?;
        let assignment = profile::root_assignment(&proposed, &request.root_id);
        let pinned = profile::pin_assignment(&proposed, &assignment)?;
        let mut revisions = profile::revisions(&proposed, &pinned, registry.fingerprint());
        // Pinned to the settings saved now: the dry run goes stale when
        // anyone saves before it is confirmed.
        revisions.settings = request.expected_settings_revision.clone();
        let proposed_revision = settings_revision(&proposed);
        let selection = Selection {
            kind: SelectionKind::Roots,
            ids: vec![request.root_id.clone()],
            catalog_filter: None,
        };
        self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key: request.idempotency_key.as_deref(),
            revisions,
            selection_json: serde_json::to_string(&selection)?,
            pinned: &pinned,
            target_root_id: None,
            linked_job_id: None,
            // It shows what automatic management would change, and that
            // leaves organized albums alone.
            intent: JobIntent {
                activation_root_id: Some(request.root_id),
                skip_organized: true,
                ..JobIntent::default()
            },
            proposed_settings_revision: Some(&proposed_revision),
            retention_hours: proposed.preview_retention_hours,
        })
    }

    /// One dry run; refused for a job that is not one. Blocking.
    pub fn activation_detail(&self, job_id: &str) -> Result<JobDetail, ManagementError> {
        let detail = self.detail(job_id)?;
        if detail.proposed_settings_revision.is_none() {
            return Err(ManagementError::Invalid(
                "This job is not a dry run for turning on automatic management.".to_owned(),
            ));
        }
        Ok(detail)
    }

    /// Save the settings once every folder they turn on has a current, valid
    /// preflight sample check or ready dry run of exactly these settings.
    /// Optionally enqueues a Direct Organize run for existing albums in the
    /// confirmed folders when `organize_existing` is true. Blocking.
    pub fn confirm_activation(
        &self,
        request: ActivationConfirm,
        actor: &str,
    ) -> Result<LibraryManagementSettingsResponse, ManagementError> {
        if !request.confirmation {
            return Err(ManagementError::Invalid(
                "Confirm that automatic management may change these files before saving."
                    .to_owned(),
            ));
        }
        let total_proofs = request.proofs.len() + request.preflight_proofs.len();
        if total_proofs == 0 {
            return Err(ManagementError::Invalid(
                "Run a sample check or dry run for the folder first.".to_owned(),
            ));
        }
        let mut roots: Vec<&str> = request
            .proofs
            .iter()
            .map(|proof| proof.root_id.as_str())
            .chain(
                request
                    .preflight_proofs
                    .iter()
                    .map(|proof| proof.root_id.as_str()),
            )
            .collect();
        roots.sort_unstable();
        roots.dedup();
        if roots.len() != total_proofs {
            return Err(ManagementError::Invalid(
                "Each library folder can be confirmed once.".to_owned(),
            ));
        }
        let confirmed_root_ids: Vec<String> = roots.iter().map(|id| (*id).to_owned()).collect();

        let service = self.settings_service();
        let current = settings_revision(&self.settings()?);
        let mut pins = Vec::with_capacity(total_proofs);

        for proof in &request.proofs {
            let proposed = service
                .prepare_activation(
                    request.settings.clone(),
                    &proof.root_id,
                    &request.expected_settings_revision,
                )
                .map_err(settings_error)?;
            let mut pin = self.check_proof(proof, actor, &proposed, &current)?;
            // Pin to this folder's own policy revision so editing an unrelated
            // folder does not invalidate this folder's activation.
            pin.policy_revision = self.activation_root_policy_revision(&proof.root_id)?;
            pin.confirmed_by = Some(actor.to_owned());
            pins.push(pin);
        }

        for proof in &request.preflight_proofs {
            let proposed = service
                .prepare_activation(
                    request.settings.clone(),
                    &proof.root_id,
                    &request.expected_settings_revision,
                )
                .map_err(settings_error)?;
            let pin = self.check_preflight_proof(proof, actor, &proposed, &current)?;
            pins.push(pin);
        }

        let mut saved = service
            .confirm_activation(request.settings, &request.expected_settings_revision, &pins)
            .map_err(settings_error)?;

        // A dry run is never applied: once it has proved the settings it
        // is done, and no longer holds its albums as planned work.
        if !request.proofs.is_empty() {
            let now = self.parts.clock.now_secs();
            if let Err(error) = self.parts.db.write_blocking(
                Lane::Foreground,
                "management.complete_without_work",
                |tx| {
                    for proof in &request.proofs {
                        store::complete_without_work(tx, &proof.job_id, ACTIVATION_CONFIRMED, now)?;
                    }
                    Ok::<_, ManagementError>(())
                },
            ) {
                tracing::warn!(%error, "confirmed dry runs left ready until they expire");
            }
        }

        // Albums skipped while the folder was off or out of date get
        // another look.
        if let Err(error) =
            self.parts
                .db
                .write_blocking(Lane::Foreground, "management.wake", |conn| {
                    Ok::<_, ManagementError>(super::automatic::wake(
                        conn,
                        None,
                        self.parts.clock.now_secs(),
                    )?)
                })
        {
            tracing::warn!(%error, "skipped albums not woken after activation");
        }

        // Optional immediate organization of existing albums in the confirmed
        // folders via Direct Organize (Manual origin, independent of
        // `automatic_scan_discovered`). Partition confirmed folders by their
        // effective profile and overrides so each folder runs under its own
        // assignment.
        if request.organize_existing && !confirmed_root_ids.is_empty() {
            let mut groups: Vec<(
                String,
                Option<
                    droppedneedle_kernel::runtime_config::sections::LibraryManagementRootOverrides,
                >,
                Vec<String>,
            )> = Vec::new();
            for root_id in confirmed_root_ids {
                let assignment = profile::root_assignment(&saved.settings, &root_id);
                let effective_profile_id = assignment
                    .profile_id
                    .unwrap_or_else(|| saved.settings.default_profile_id.clone());
                if let Some(group) = groups.iter_mut().find(|(profile_id, overrides, _)| {
                    *profile_id == effective_profile_id && *overrides == assignment.overrides
                }) {
                    group.2.push(root_id);
                } else {
                    groups.push((effective_profile_id, assignment.overrides, vec![root_id]));
                }
            }
            for (profile_id, overrides, group_roots) in groups {
                let idempotency_key = format!(
                    "activation-organize:{}:{}",
                    saved.settings_revision,
                    group_roots.join(",")
                );
                match self.direct_organize(
                    DirectOrganizeRequest {
                        selection: Selection {
                            kind: SelectionKind::Roots,
                            ids: group_roots,
                            catalog_filter: None,
                        },
                        profile_id: Some(profile_id),
                        target_root_id: None,
                        overrides,
                        limit: None,
                        idempotency_key,
                    },
                    actor,
                ) {
                    Ok(handle) => {
                        if saved.organize_job_id.is_none() {
                            saved.organize_job_id = Some(handle.job_id);
                        }
                    }
                    Err(ManagementError::Conflict(_)) => {
                        // Nothing waiting to organize in this folder group;
                        // the activation itself still succeeded cleanly.
                    }
                    Err(error) => {
                        tracing::warn!(%error, "could not start existing-album organize after activation");
                    }
                }
            }
        }

        Ok(saved)
    }

    /// Verify a stateless preflight proof against the live proposed settings
    /// and per-root policy revision.
    fn check_preflight_proof(
        &self,
        proof: &ActivationPreflightProof,
        actor: &str,
        proposed: &LibraryManagement,
        current_revision: &str,
    ) -> Result<ActivationProofPins, ManagementError> {
        let live_root_policy_revision = self.activation_root_policy_revision(&proof.root_id)?;
        let pinned = profile::pin_assignment(
            proposed,
            &profile::root_assignment(proposed, &proof.root_id),
        )?;
        let registry = self.parts.core.live_registry();
        let expected = profile::revisions(proposed, &pinned, registry.fingerprint());
        let proposed_revision = settings_revision(proposed);

        if proof.profile_revision != expected.profile
            || proof.naming_revision != expected.naming
            || proof.proposed_settings_revision != proposed_revision
            || proof.root_policy_revision != live_root_policy_revision
        {
            return Err(stale(
                "The settings or library folder changed after the sample check. Run a new sample check.",
            ));
        }

        let expires_at = match proof.expires_at {
            Some(at) => at as i64,
            None => {
                let issued = proof
                    .preflight_token
                    .split_once('.')
                    .and_then(|(ts, _)| ts.parse::<i64>().ok())
                    .ok_or_else(|| {
                        ManagementError::Invalid(
                            "The sample check token is not valid. Run a new sample check."
                                .to_owned(),
                        )
                    })?;
                let retention_secs = proposed.preview_retention_hours.max(1).saturating_mul(3600);
                issued.saturating_add(retention_secs)
            }
        };

        let material = preflight_material(
            &proof.root_id,
            current_revision,
            &proposed_revision,
            &expected.profile,
            &expected.naming,
            &live_root_policy_revision,
        );
        let now_secs = self.parts.clock.now_secs() as i64;
        crate::preview::verify_until(
            &self.parts.settings,
            ACTIVATION_PREFLIGHT,
            actor,
            &proof.preflight_token,
            &material,
            expires_at,
            now_secs,
        )
        .map_err(|fault| match fault {
            TokenFault::Invalid => ManagementError::Invalid(
                "The sample check token is not valid. Run a new sample check.".to_owned(),
            ),
            TokenFault::Expired => ManagementError::Refused(PREVIEW_EXPIRED),
            TokenFault::Stale => stale(
                "The settings changed after the sample check. Run a new sample check with these settings.",
            ),
        })?;

        Ok(ActivationProofPins {
            root_id: proof.root_id.clone(),
            profile_revision: expected.profile,
            naming_revision: expected.naming,
            policy_revision: live_root_policy_revision,
            preview_token: proof.preflight_token.clone(),
            preview_hash: sha256_hex(proof.preflight_token.as_bytes()),
            confirmed_at: self.parts.clock.now_secs(),
            confirmed_by: Some(actor.to_owned()),
        })
    }

    /// The pins one proof gives, when it is `actor`'s ready dry run of
    /// exactly this folder under exactly these settings.
    fn check_proof(
        &self,
        proof: &ActivationProof,
        actor: &str,
        proposed: &LibraryManagement,
        current_revision: &str,
    ) -> Result<ActivationProofPins, ManagementError> {
        let snapshot = self.snapshot(&proof.job_id)?;
        self.check_token(&snapshot, actor, &proof.preview_token)?;
        if !self.detail(&proof.job_id)?.ready_for_confirmation {
            return Err(stale(
                "The dry run is not ready, expired, or out of date. Run a new dry run.",
            ));
        }
        let selection: Selection = serde_json::from_str(&snapshot.selection_json)?;
        let intent = snapshot.intent();
        if selection.kind != SelectionKind::Roots
            || selection.ids != [proof.root_id.clone()]
            || snapshot.target_root_id.is_some()
            || intent.activation_root_id.as_deref() != Some(proof.root_id.as_str())
        {
            return Err(ManagementError::Invalid(
                "The dry run does not cover exactly this library folder.".to_owned(),
            ));
        }
        let pinned = profile::pin_assignment(
            proposed,
            &profile::root_assignment(proposed, &proof.root_id),
        )?;
        let expected = profile::revisions(proposed, &pinned, &snapshot.policy_revision);
        if snapshot.profile_revision != expected.profile
            || snapshot.naming_revision != expected.naming
            || snapshot.proposed_settings_revision.as_deref()
                != Some(settings_revision(proposed).as_str())
            || snapshot.settings_revision != current_revision
        {
            return Err(stale(
                "The settings changed after the dry run. Run a new dry run with these settings.",
            ));
        }
        Ok(ActivationProofPins {
            root_id: proof.root_id.clone(),
            profile_revision: snapshot.profile_revision,
            naming_revision: snapshot.naming_revision,
            policy_revision: snapshot.policy_revision,
            preview_token: proof.preview_token.clone(),
            preview_hash: sha256_hex(proof.preview_token.as_bytes()),
            confirmed_at: self.parts.clock.now_secs(),
            confirmed_by: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::models::{DesiredDocument, GeneratedFile, ItemDiff, ItemFacts};

    fn test_candidate() -> PreflightAlbumCandidate {
        PreflightAlbumCandidate {
            id: "alb-lyrics".to_owned(),
            row_revision: 1,
            title: "Lyrics Album".to_owned(),
            album_artist_name: Some("Artist".to_owned()),
            year: Some(2020),
            is_compilation: false,
            has_cover: false,
            max_disc: 1,
            track_count: 2,
            is_matched: true,
            is_flagged: false,
            is_unconfirmed: false,
            is_custom: false,
            is_excluded: false,
            is_taken_over: false,
            has_queue_error: false,
            is_organized: false,
        }
    }

    fn item_with_diff(track_id: &str, diff: ItemDiff) -> PlannedItem {
        PlannedItem {
            ordinal: 0,
            bundle_ordinal: 0,
            album_id: "alb-lyrics".to_owned(),
            artist_id: None,
            album_revision: 1,
            track_id: Some(track_id.to_owned()),
            source_root: "music".to_owned(),
            source_rel: format!("Artist/Lyrics Album/{track_id}.flac"),
            dest_root: Some("music".to_owned()),
            dest_rel: Some(format!("Artist/Lyrics Album/{track_id}.flac")),
            eligibility: Eligibility::Eligible,
            estimated_bytes: 0,
            fingerprint: "sha".to_owned(),
            desired: DesiredDocument::default(),
            diff,
            facts: ItemFacts::default(),
        }
    }

    #[test]
    fn preflight_counts_generated_lyrics_files() {
        let candidate = test_candidate();
        let mut lyrics_gen = ItemDiff::default();
        lyrics_gen.generated.push(GeneratedFile {
            kind: "lyrics".to_owned(),
            destination_relative_path: "Artist/Lyrics Album/01.lrc".to_owned(),
        });
        let mut lyrics_and_art_removed = ItemDiff::default();
        lyrics_and_art_removed
            .removed_generated
            .push(GeneratedFile {
                kind: "lyrics".to_owned(),
                destination_relative_path: "Artist/Lyrics Album/02.lrc".to_owned(),
            });
        lyrics_and_art_removed
            .removed_generated
            .push(GeneratedFile {
                kind: "artwork".to_owned(),
                destination_relative_path: "Artist/Lyrics Album/cover.jpg".to_owned(),
            });

        let view = summarize_preflight_album(
            &candidate,
            PreflightStratum::Standard,
            &[
                item_with_diff("01", lyrics_gen),
                item_with_diff("02", lyrics_and_art_removed),
            ],
        );
        let json = serde_json::to_value(&view).expect("serialize preflight album view");
        assert_eq!(view.bucket, AlbumBucket::Ready);
        assert_eq!(view.tag_change_count, 0);
        assert_eq!(view.path_change_count, 0);
        assert_eq!(view.sidecar_change_count, 0);
        assert_eq!(
            view.artwork_change_count, 1,
            "removed generated artwork must count toward artwork_change_count"
        );
        assert_eq!(
            json["lyrics_files_count"],
            serde_json::json!(2),
            "generated and removed lyrics files must count toward lyrics_files_count: {json}"
        );
    }
}
