//! Management entry points: what the HTTP handlers and the worker call.
//!
//! Reads and writes go through the shared database's blocking calls, so
//! everything here runs off the async workers (handlers use
//! `spawn_blocking`; the loop drives its tick on a blocking thread).
//! Requests write on the foreground lane, the worker on the background
//! lane. Identify store methods take their own turn on the database, so
//! they are never called inside a write here.

mod direct_and_replan;
mod plan_preview;
mod plan_run;
mod preview;
mod publish_album;
#[cfg(test)]
mod tests;
mod undo;
mod worker;

use std::sync::Arc;

use super::models::{
    ApplySelection, JobIntent, JobMode, ManagementError, Origin, PinnedProfile, Revisions,
    Selection, SelectionKind,
};
use super::organized::{self, OrganizedPins};
use super::planner;
use super::profile;
use super::reasons::{self, ItemReason};
use super::selection;
use super::store::{self, Snapshot};
use crate::jobs::{ManagementPhase, OperationJob};
use crate::preview::{self as preview_token, TokenFault};
use crate::scan::roots::RootRegistry;
use crate::wiring::LibrarySetup;
use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagement, LibraryManagementRootOverrides,
};

/// Largest page of planned files or results.
pub const PAGE_MAX: i64 = 200;
/// Largest page of album-grouped preview bundles.
pub const ALBUM_PAGE_MAX: i64 = 100;
/// Default page size for album-grouped preview bundles.
pub const ALBUM_PAGE_DEFAULT: usize = 25;
/// Largest page of history.
pub const HISTORY_MAX: i64 = 50;

/// A request for a new preview.
pub struct PreviewRequest {
    pub selection: Selection,
    /// Optional explicit profile override. When `None`, each folder uses its
    /// own assigned rule set and folder overrides.
    pub profile_id: Option<String>,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    pub idempotency_key: Option<String>,
    pub target_root_id: Option<String>,
    pub overrides: Option<LibraryManagementRootOverrides>,
    /// Plan albums already organized too, when the preview spans more
    /// than one album.
    pub include_organized: bool,
    /// When `false`, plan from local DB and local caches only (no outbound
    /// HTTP or CPU audio decode). When `true`, fetch uncached enrichments live.
    pub fetch_online: bool,
    /// When `true`, plan only albums previously organized under older rules
    /// (excluding excluded and taken-over albums).
    pub stale_rules_only: bool,
}

/// Everything a new job pins.
pub(super) struct JobSpec<'a> {
    pub mode: JobMode,
    pub origin: Origin,
    pub actor: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub revisions: Revisions,
    pub selection_json: String,
    pub pinned: &'a PinnedProfile,
    pub target_root_id: Option<&'a str>,
    pub linked_job_id: Option<&'a str>,
    pub intent: JobIntent,
    pub proposed_settings_revision: Option<&'a str>,
    pub retention_hours: i64,
}

/// A request to apply a ready preview.
pub struct ApplyRequest {
    pub preview_token: String,
    pub expected_row_revision: i64,
    pub idempotency_key: String,
    pub confirmation: bool,
    /// Optional subset or exclusion list of writable bundles to apply.
    pub selection: Option<ApplySelection>,
}

/// A request to directly organize clean confirmed albums without a separate
/// manual confirmation step, under full automatic safety gates.
pub struct DirectOrganizeRequest {
    pub selection: Selection,
    pub profile_id: Option<String>,
    pub target_root_id: Option<String>,
    pub overrides: Option<LibraryManagementRootOverrides>,
    pub limit: Option<usize>,
    pub idempotency_key: String,
}

/// Handle returned by Direct Organize.
#[derive(Debug, Clone)]
pub struct DirectOrganizeHandle {
    pub job_id: String,
    pub selected_album_count: usize,
    pub created_at: f64,
    pub existing: bool,
    pub job: OperationJob,
}

/// Reason recorded on a work item waiting for publish recovery to settle an
/// earlier bundle for its album.
pub(crate) const WAITING_ON_RECOVERY: &str = "WAITING_ON_RECOVERY";

/// What Library Management works with, taken from the setup once.
#[derive(Clone)]
pub(crate) struct ManagementParts {
    pub(crate) db: droppedneedle_kernel::db::Db,
    pub(crate) clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    pub(crate) ids: Arc<dyn droppedneedle_kernel::ids::IdGenerator>,
    pub(crate) settings: crate::settings::LibrarySettings,
    pub(crate) core: crate::wiring::LibraryCore,
    pub(crate) coordinator: Arc<crate::wiring::ScanCoordinator>,
    pub(crate) identify_store: Arc<crate::identify::sqlite::SqliteIdentifyStore>,
    pub(crate) enrichment: Arc<dyn super::enrich::EnrichmentPort>,
    pub(crate) management_settings: Arc<super::settings::service::LibraryManagementService>,
    pub(crate) publishing: crate::publish::session::Publishing,
    pub(crate) mutations: crate::removal::Mutations,
    pub(crate) jobs: droppedneedle_kernel::jobs::queue::JobQueue,
    pub(crate) wakeups: crate::scan::watcher::WorkWakeups,
    pub(crate) publish: Arc<std::sync::RwLock<crate::publish::session::PublishCell>>,
    pub(crate) placement: crate::publish::session::RootPlacement,
    pub(crate) held_bundles: crate::publish::session::HeldBundles,
    pub(crate) leftover_files: crate::publish::session::LeftoverFiles,
    pub(crate) root_dirs: crate::wiring::RootDirs,
    pub(crate) recovery_defers: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    /// Per-instance token stamped into management `staging_cursor` values so
    /// startup recovery never touches live in-process staged operations.
    pub(crate) boot_id: String,
    /// Registry of live in-process staged operations plus recovery wake latch.
    pub(crate) active_staged: store::ActiveStaged,
}

impl ManagementParts {
    /// Store context for [`store::commit_ready_job`] using this instance's
    /// database and boot-scoped staging state.
    pub(crate) fn ready_job_store(&self, tx_name: &'static str) -> store::ReadyJobStore<'_> {
        store::ReadyJobStore {
            db: &self.db,
            tx_name,
            boot_id: &self.boot_id,
            active_staged: &self.active_staged,
        }
    }
}

/// Management jobs over the library setup.
#[derive(Clone)]
pub struct Management {
    pub(crate) parts: ManagementParts,
    /// Cancelled when the server shuts down; the worker then hands its
    /// job back to the queue between albums.
    shutdown: Option<droppedneedle_kernel::jobs::CancellationToken>,
}

/// The reason a file is left out of an undo or a restore whose saved copy
/// is missing or damaged. It is the one block that does not hold the rest
/// of its bundle back.
pub(super) const UNDO_COPY_MISSING: &str = "UNDO_COPY_MISSING";

pub(super) fn stale(message: &str) -> ManagementError {
    ManagementError::Conflict(message.to_owned())
}

/// Refusal when a preview's optimistic concurrency revision does not match.
pub const STALE_REVISION: crate::reasons::Reason = crate::reasons::Reason {
    code: "STALE_REVISION",
    message: "This preview changed since the page loaded.",
    action: "Reload the preview and try again.",
};

/// Refusal when a `SelectionKind::Roots` request selects only folders left
/// alone (`enabled: false`), leaving zero managed folders to operate on.
pub const NO_MANAGED_FOLDERS: crate::reasons::Reason = crate::reasons::Reason {
    code: "NO_MANAGED_FOLDERS",
    message: "None of the selected folders are turned on for organizing.",
    action: "Turn on at least one folder in Rules first.",
};

/// Owned per-root pin values used to build [`OrganizedPins`] without repeated
/// hashing or cloning across albums.
pub(super) struct RootOrganizedPins {
    profile_id: String,
    profile_revision: String,
    older_profile_revisions: Vec<String>,
    naming_revision: String,
    tagging_scripts: Vec<organized::ScriptPin>,
    tracks_local_folder_artwork: bool,
    tracks_unmatched_folder_artwork: bool,
}

impl RootOrganizedPins {
    pub(super) fn from_pinned(pinned: &PinnedProfile, prefer_local_cover_art: bool) -> Self {
        let embedded_enabled = pinned.profile.artwork.embedded_enabled;
        Self {
            profile_id: pinned.profile.id.clone(),
            profile_revision: pinned.profile.revision.clone(),
            older_profile_revisions: profile::pre_migration_revisions(&pinned.profile),
            naming_revision: crate::management::settings::naming_policy_revision(
                &pinned.naming_script,
                pinned.multi_disc_naming_script.as_ref(),
            ),
            tagging_scripts: organized::script_pins(&pinned.tagging_scripts),
            tracks_local_folder_artwork: embedded_enabled
                && !planner::uses_edition_cover(&pinned.profile)
                && prefer_local_cover_art,
            tracks_unmatched_folder_artwork: embedded_enabled,
        }
    }

    pub(super) fn as_pins<'a>(&'a self, expected_root: Option<&'a str>) -> OrganizedPins<'a> {
        OrganizedPins {
            profile_id: &self.profile_id,
            profile_revision: &self.profile_revision,
            older_profile_revisions: self.older_profile_revisions.clone(),
            naming_revision: &self.naming_revision,
            tagging_scripts: self.tagging_scripts.clone(),
            expected_root,
            tracks_local_folder_artwork: self.tracks_local_folder_artwork,
            tracks_unmatched_folder_artwork: self.tracks_unmatched_folder_artwork,
        }
    }
}

/// Filter `SelectionKind::Roots` to folders with `enabled == true`, refusing
/// when zero enabled folders remain. Non-root selections (such as explicit
/// single-album `SelectionKind::Albums`) pass through unchanged.
fn filter_enabled_roots(
    stored: &LibraryManagement,
    mut selection: Selection,
) -> Result<Selection, ManagementError> {
    if selection.kind != SelectionKind::Roots {
        return Ok(selection);
    }
    selection
        .ids
        .retain(|root_id| profile::root_assignment(stored, root_id).enabled);
    if selection.ids.is_empty() {
        return Err(ManagementError::Refused(NO_MANAGED_FOLDERS));
    }
    Ok(selection)
}

/// The refusal of an apply that would begin after its preview expired. It
/// is not a conflict: automatic management reads a conflict as nothing to
/// write.
pub(crate) const PREVIEW_EXPIRED: crate::reasons::Reason = crate::reasons::Reason {
    code: "MANAGEMENT_PREVIEW_EXPIRED",
    message: "This preview expired.",
    action: "Make a new preview.",
};

/// What one cleanup pass over the previews that are done with removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreviewCleanup {
    pub previews: usize,
    pub items: usize,
    pub refs: usize,
}

/// Whether a job is a preview that was never applied and is past its
/// expiry at `now` (unix seconds).
pub(super) fn expired_unapplied(snapshot: &Snapshot, now: f64) -> bool {
    matches!(
        snapshot.phase,
        ManagementPhase::Planning | ManagementPhase::Ready
    ) && snapshot.preview_expires_at.is_some_and(|at| at <= now)
}

/// The refusal while the library-wide switch is off: the same answer a
/// scan gets (409 `CONFLICT`).
pub(super) const LIBRARY_OFF: &str = crate::removal::LIBRARY_OFF_TEXT;

impl Management {
    pub fn new(setup: &LibrarySetup) -> Self {
        Self {
            parts: ManagementParts {
                db: setup.db.clone(),
                clock: setup.clock.clone(),
                ids: setup.ids.clone(),
                settings: setup.settings.clone(),
                core: setup.core.clone(),
                coordinator: setup.coordinator.clone(),
                identify_store: setup.identify_store.clone(),
                enrichment: setup.enrichment.clone(),
                management_settings: setup.management_settings.clone(),
                publishing: setup.publishing.clone(),
                mutations: crate::removal::Mutations::new(setup),
                jobs: setup.jobs.clone(),
                wakeups: setup.wakeups.clone(),
                publish: setup.publish.clone(),
                placement: setup.placement.clone(),
                held_bundles: setup.held_bundles.clone(),
                leftover_files: setup.leftover_files.clone(),
                root_dirs: setup.root_dirs.clone(),
                recovery_defers: setup.recovery_defers.clone(),
                boot_id: setup.ids.new_id(),
                active_staged: store::ActiveStaged::with_wakeups(setup.wakeups.clone()),
            },
            shutdown: None,
        }
    }

    /// Whether acquisition must leave the album's files where they are: the
    /// match check tagging makes ([`planner::match_gate`]), lifted only when
    /// the edition preferences let it manage unconfirmed matches, which do
    /// not when they cannot be read. A read that fails is an error, never an
    /// answer: the caller puts the work back.
    pub async fn refuses_replacing(
        &self,
        album_id: &str,
    ) -> Result<bool, droppedneedle_kernel::db::DbError> {
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        let album = album_id.to_owned();
        let reason = self
            .parts
            .db
            .read("management.match_gate", move |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(planner::match_gate(
                    conn,
                    &album,
                    manage_unconfirmed,
                )?)
            })
            .await?;
        Ok(reason.is_some())
    }

    /// Hand running jobs back to the queue once `shutdown` is cancelled.
    pub fn stopping_with(
        mut self,
        shutdown: droppedneedle_kernel::jobs::CancellationToken,
    ) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    /// Whether the library-wide switch is off. Nothing new is planned or
    /// written while it is; recovery and read-only views still run.
    pub(super) fn library_off(&self) -> bool {
        !self.parts.core.live_registry().enabled()
    }

    /// Refuse new file work while the library is switched off, as a scan
    /// request is refused.
    pub(super) fn refuse_while_off(&self) -> Result<(), ManagementError> {
        if self.library_off() {
            return Err(ManagementError::Conflict(LIBRARY_OFF.to_owned()));
        }
        Ok(())
    }

    /// The stored settings, with every profile's field list complete even
    /// before the settings page has read and saved it back.
    pub(super) fn settings(&self) -> Result<LibraryManagement, ManagementError> {
        self.parts
            .settings
            .management
            .get()
            .map(|stored| completed(&stored))
            .map_err(|error| ManagementError::Store(error.to_string()))
    }

    /// The stored settings as [`Self::settings`] gives them, or `None`
    /// when they do not read (logged once per revision).
    pub(super) fn readable_settings(&self) -> Option<LibraryManagement> {
        self.parts
            .settings
            .management
            .read()
            .map(|stored| completed(&stored))
    }

    pub(super) fn snapshot(&self, job_id: &str) -> Result<Snapshot, ManagementError> {
        self.parts.db.read_blocking("management.snapshot", |conn| {
            let snap = store::snapshot(conn, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))?;
            if store::is_unpublished_staged(snap.staging_cursor.as_deref()) {
                return Err(ManagementError::NotFound(
                    "This management job does not exist.",
                ));
            }
            Ok(snap)
        })
    }

    /// The token that confirms `job_id` for `actor`, the person who asked
    /// for it, until the preview expires. A job no person asked for has
    /// none.
    pub(super) fn issue_token(&self, job_id: &str, actor: Option<&str>, expires_at: f64) -> String {
        let Some(actor) = actor else {
            return String::new();
        };
        preview_token::issue_until(
            &self.parts.settings,
            preview_token::MANAGEMENT,
            actor,
            job_id,
            self.parts.clock.now_secs() as i64,
            token_expiry(expires_at),
        )
    }

    /// Refuse `token` unless it is the one issued for this job to `actor`,
    /// who must be the person who asked for the job. A genuine token past
    /// the preview's expiry passes here: the caller's own expiry check
    /// answers it.
    pub(super) fn check_token(
        &self,
        snapshot: &Snapshot,
        actor: &str,
        token: &str,
    ) -> Result<(), ManagementError> {
        let invalid = || ManagementError::Refused(preview_token::TOKEN_INVALID);
        if snapshot.job.requested_by_user_id.as_deref() != Some(actor) {
            return Err(invalid());
        }
        let expires_at = snapshot.preview_expires_at.ok_or_else(invalid)?;
        match preview_token::verify_until(
            &self.parts.settings,
            preview_token::MANAGEMENT,
            actor,
            token,
            &snapshot.job.id,
            token_expiry(expires_at),
            self.parts.clock.now_secs() as i64,
        ) {
            Ok(()) | Err(TokenFault::Expired) => Ok(()),
            Err(TokenFault::Invalid | TokenFault::Stale) => Err(invalid()),
        }
    }

    // -----------------------------------------------------------------
    // Previews.
    // -----------------------------------------------------------------

    /// Refuse when the settings or the library folders moved since the
    /// page that asks loaded them. Returns the registry the job runs on.
    pub(super) fn check_revisions(
        &self,
        stored: &LibraryManagement,
        expected_settings: &str,
        expected_policy: &str,
    ) -> Result<RootRegistry, ManagementError> {
        if crate::management::settings::settings_revision(stored) != expected_settings {
            return Err(stale(
                "Library Management settings changed since this page loaded. Reload the page and make the preview again.",
            ));
        }
        self.registry_at(
            expected_policy,
            "The library folders or their rules changed since this page loaded. Reload the page and make the preview again.",
        )
    }

    /// The live registry, refused with `message` unless the library
    /// folders and rules still carry `expected`, the policy revision the
    /// library settings page shows.
    pub(super) fn registry_at(
        &self,
        expected: &str,
        message: &str,
    ) -> Result<RootRegistry, ManagementError> {
        self.parts
            .core
            .registry_at(expected)
            .map_err(|error| ManagementError::Store(error.to_string()))?
            .ok_or_else(|| stale(message))
    }

    /// Resolve the source roots touched by `selection`.
    fn source_roots_for_selection(
        &self,
        selection: &Selection,
    ) -> Result<std::collections::BTreeSet<String>, ManagementError> {
        let mut root_ids = std::collections::BTreeSet::new();
        if selection.kind == SelectionKind::Roots {
            root_ids.extend(selection.ids.iter().cloned());
        } else {
            let roots = self
                .parts
                .db
                .read_blocking("management.source_roots", |conn| {
                    let albums = selection::albums(conn, selection)?;
                    let album_ids: Vec<String> =
                        albums.into_iter().map(|scope| scope.album_id).collect();
                    Ok::<_, ManagementError>(store::distinct_roots_of_albums(conn, &album_ids)?)
                })?;
            root_ids.extend(roots);
        }
        Ok(root_ids)
    }

    /// Resolve the pinned profile(s) for a manual preview or Direct Organize run.
    ///
    /// - `Some(profile_id)`: pins that explicit profile across the selection
    ///   (`use_root_assignments = false`).
    /// - `None`: resolves each touched source root via its folder assignment +
    ///   overrides (`use_root_assignments = true`). When all touched roots
    ///   resolve to the same effective profile and overrides, keeps the single
    ///   top-level `PinnedProfile`; otherwise populates `root_profiles`.
    fn resolve_request_pins(
        &self,
        stored: &LibraryManagement,
        selection: &Selection,
        profile_id: Option<&str>,
        overrides: Option<LibraryManagementRootOverrides>,
    ) -> Result<(PinnedProfile, bool), ManagementError> {
        if let Some(profile_id) = profile_id.map(str::trim).filter(|id| !id.is_empty()) {
            return Ok((profile::pin(stored, profile_id, overrides)?, false));
        }
        let source_roots = self.source_roots_for_selection(selection)?;
        if source_roots.is_empty() {
            return Ok((
                profile::pin(stored, &stored.default_profile_id, overrides)?,
                true,
            ));
        }
        let mut per_root: std::collections::BTreeMap<String, PinnedProfile> =
            std::collections::BTreeMap::new();
        for root_id in source_roots {
            let pinned = profile::pin_root_with_overrides(stored, &root_id, overrides.as_ref())?;
            per_root.insert(root_id, pinned);
        }
        let mut iter = per_root.values();
        let first = iter
            .next()
            .cloned()
            .ok_or_else(|| ManagementError::Store("no root profiles resolved".to_owned()))?;
        let all_same = iter.all(|other| first.same_effective(other));
        if all_same {
            Ok((first, true))
        } else {
            Ok((
                PinnedProfile {
                    profile: first.profile,
                    naming_script: first.naming_script,
                    multi_disc_naming_script: first.multi_disc_naming_script,
                    tagging_scripts: first.tagging_scripts,
                    overrides,
                    root_profiles: per_root,
                },
                true,
            ))
        }
    }

    pub(super) fn pinned(snapshot: &Snapshot) -> Result<PinnedProfile, ManagementError> {
        serde_json::from_str(&snapshot.profile_snapshot_json).map_err(|error| {
            ManagementError::Store(format!("stored profile snapshot unreadable: {error}"))
        })
    }
}

/// Why one album was not published.
pub(super) enum Refused {
    /// The reason every file in the album shares.
    Reason(ItemReason),
    /// The database was too busy to read what the album needs; the job
    /// goes back to the queue instead of failing the album.
    Busy(ManagementError),
}

impl From<ItemReason> for Refused {
    fn from(reason: ItemReason) -> Self {
        Self::Reason(reason)
    }
}

impl Refused {
    /// A read the album needs failed: busy waits, anything else leaves
    /// the album alone.
    fn unread(error: ManagementError, album_id: &str, what: &str) -> Self {
        if let ManagementError::Busy(_) = error {
            return Self::Busy(error);
        }
        tracing::error!(%error, album = album_id, "{what} unreadable; album left alone");
        Self::Reason(reasons::write_failed())
    }
}

/// `stored` with every profile's field list complete, even before the
/// settings page has read and saved it back.
fn completed(stored: &LibraryManagement) -> LibraryManagement {
    let mut settings = stored.clone();
    crate::management::settings::complete_fields(&mut settings);
    settings
}

/// Whether the job is a profile run, not a tag edit, an Undo or a restore:
/// it writes every managed field of the files it writes, from the album's
/// match.
fn profile_run(snapshot: &Snapshot) -> bool {
    matches!(
        snapshot.job_mode(),
        Some(JobMode::Apply | JobMode::AutomaticApply)
    ) && snapshot.intent().tag_edit.is_none()
}

/// A dry run for turning on automatic management only proves settings;
/// it is never applied.
fn refuse_activation(snapshot: &Snapshot) -> Result<(), ManagementError> {
    if snapshot.proposed_settings_revision.is_some() {
        return Err(ManagementError::Invalid(
            "An activation preview cannot be applied.".to_owned(),
        ));
    }
    Ok(())
}

/// A preview's expiry as its token carries it: whole seconds, rounded
/// down, so the token never outlasts the preview.
fn token_expiry(expires_at: f64) -> i64 {
    // Rounded as the row keeps it, so issuing and checking sign one value.
    crate::clock::ms(expires_at).div_euclid(1000)
}

/// The files an undo or restore puts back (a cover a run replaced), as the
/// preview lists them.
pub(super) fn put_back_files(plan: &crate::publish::PlanItem) -> Vec<super::models::GeneratedFile> {
    plan.outputs
        .iter()
        .map(|output| super::models::GeneratedFile {
            kind: output.kind.as_str().to_owned(),
            destination_relative_path: output.dest_rel.clone(),
        })
        .collect()
}

/// Generated files an undo or restore removes (a generated cover or `.lrc`
/// with no prior file underneath), as the preview lists them.
pub(super) fn removed_files(plan: &crate::publish::PlanItem) -> Vec<super::models::GeneratedFile> {
    plan.removals
        .iter()
        .map(|output| super::models::GeneratedFile {
            kind: output.kind.as_str().to_owned(),
            destination_relative_path: output.dest_rel.clone(),
        })
        .collect()
}
