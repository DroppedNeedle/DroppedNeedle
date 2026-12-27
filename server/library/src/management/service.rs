//! Management entry points: what the HTTP handlers and the worker call.
//!
//! Reads and writes go through the shared database's blocking calls, so
//! everything here runs off the async workers (handlers use
//! `spawn_blocking`; the loop drives its tick on a blocking thread).
//! Requests write on the foreground lane, the worker on the background
//! lane. Identify store methods take their own turn on the database, so
//! they are never called inside a write here.

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_kernel::db::{CancelFlag, Lane};

use super::enrich::LiveSources;
use super::fill_in::{self, Filled};
use super::models::{
    AlbumBucket, AlbumFilter, AlbumPage, ApplySelection, Eligibility, HistoryFilter, HistoryItem,
    ItemFilter, ItemPage, ItemScope, JobDetail, JobIntent, JobMode, MAX_SELECTION_IDS,
    ManagementError, Origin, PinnedProfile, PlannedItem, PreviewHandle, ResultPage, Revisions,
    Selection, SelectionKind, Summary, TagEditMode, TagScope, UndoBlockedBundle, UndoCleanBundle,
    UndoMode, UndoOutcome, UndoRequest, classify_album_bucket,
};
use super::organized::{self, AppliedScripts, FileAt, OrganizedPins, RecordMode};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts};
use super::reasons::{self, ItemReason};
use super::selection;
use super::store::{self, NewJob, Snapshot};
use super::takeover;
use crate::jobs::OperationJob;
use crate::jobs::{self, ManagementPhase, OperationKind, OperationState};
use crate::preview::{self, TokenFault};
use crate::publish::JournalStore;
use crate::publish::publisher::read_revision;
use crate::publish::session::SealPins;
use crate::scan::roots::RootRegistry;
use crate::wiring::LibrarySetup;
use droppedneedle_kernel::page::TimeKey;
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
/// Albums a preview leaves out as organized between two checks for a
/// pause or stop.
const ORGANIZED_CHECKPOINT: i64 = 100;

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

/// Bounded exponential backoff (in seconds) when every remaining album in an
/// applying job is waiting on unsettled publish recovery.
const RECOVERY_BACKOFF_SECS: [f64; 4] = [5.0, 15.0, 30.0, 60.0];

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

/// How many plan items of a preview that is done with one write removes.
const CLEANUP_CHUNK: usize = 200;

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
            store::snapshot(conn, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))
        })
    }

    /// The token that confirms `job_id` for `actor`, the person who asked
    /// for it, until the preview expires. A job no person asked for has
    /// none.
    pub(super) fn issue_token(&self, job_id: &str, actor: Option<&str>, expires_at: f64) -> String {
        let Some(actor) = actor else {
            return String::new();
        };
        preview::issue_until(
            &self.parts.settings,
            preview::MANAGEMENT,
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
        let invalid = || ManagementError::Refused(preview::TOKEN_INVALID);
        if snapshot.job.requested_by_user_id.as_deref() != Some(actor) {
            return Err(invalid());
        }
        let expires_at = snapshot.preview_expires_at.ok_or_else(invalid)?;
        match preview::verify_until(
            &self.parts.settings,
            preview::MANAGEMENT,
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
            if selection.kind == super::models::SelectionKind::Roots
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
    pub(super) fn touched_root_revisions(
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
    pub(super) fn start_job(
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
    pub(super) fn stale_reasons(&self, snapshot: &Snapshot) -> Vec<String> {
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
            if store::snapshot(conn, job_id)?.is_none() {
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
            if let Some(snapshot) = &snapshot {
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
        let revisions = super::models::Revisions {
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

    // -----------------------------------------------------------------
    // The worker.
    // -----------------------------------------------------------------

    /// Requeue every management job an earlier process left running, with
    /// the album it was writing. The loop's first turn calls this.
    /// Blocking.
    pub fn recover_at_start(&self) -> Result<u64, ManagementError> {
        self.parts
            .db
            .write_blocking(Lane::Background, "management.recover_at_start", |tx| {
                Ok::<_, ManagementError>(jobs::recover_at_start(
                    tx,
                    OperationKind::LibraryManagement,
                    self.parts.clock.now_secs(),
                )?)
            })
    }

    /// Requeue the management jobs whose worker vanished, then claim and
    /// run the next queued one under `worker`, never while the library is
    /// switched off. Planning yields while any scan runs; applying yields
    /// only when a scan touches the album's own roots. True when a job was
    /// worked on. Blocking.
    pub fn run_next(&self, worker: &str) -> Result<bool, ManagementError> {
        if self.library_off() {
            return Ok(false);
        }
        let now = self.parts.clock.now_secs();
        let Some((job_id, phase)) =
            self.parts
                .db
                .write_blocking(Lane::Background, "management.claim", |tx| {
                    let Some(job) = jobs::claim(tx, OperationKind::LibraryManagement, worker, now)?
                    else {
                        return Ok::<_, ManagementError>(None);
                    };
                    let phase = store::phase(tx, &job.id)?;
                    Ok(Some((job.id, phase)))
                })?
        else {
            return Ok(false);
        };
        let outcome: Result<bool, ManagementError> = match phase {
            Some(ManagementPhase::Planning) => {
                if !self.parts.coordinator.current().is_empty() {
                    self.parts.db.write_blocking(
                        Lane::Background,
                        "management.plan_release_for_scan",
                        |tx| {
                            Ok::<_, ManagementError>(jobs::release(
                                tx,
                                &job_id,
                                worker,
                                self.parts.clock.now_secs(),
                            )?)
                        },
                    )?;
                    return Ok(false);
                }
                self.plan(&job_id, worker).map(|()| true)
            }
            Some(
                ManagementPhase::Applying | ManagementPhase::Undoing | ManagementPhase::Restoring,
            ) => self.apply_work(&job_id, worker),
            Some(ManagementPhase::Ready) => {
                tracing::error!(
                    job_id,
                    "refusing to run management job in Ready phase; returning to Ready"
                );
                if let Err(error) = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.return_ready",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::park_ready(
                            tx,
                            &job_id,
                            worker,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                ) {
                    tracing::warn!(%error, job_id, "failed to return Ready management job");
                }
                return Ok(false);
            }
            Some(ManagementPhase::Complete) => {
                tracing::error!(job_id, "refusing to run management job in Complete phase");
                let _ = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.refuse_complete_phase",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::finish(
                            tx,
                            &job_id,
                            worker,
                            OperationState::Succeeded,
                            "ALREADY_COMPLETE",
                            jobs::Tally::AsCounted,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                );
                return Ok(false);
            }
            None => {
                tracing::error!(job_id, "refusing to run management job with no phase");
                let _ = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.refuse_missing_phase",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::finish(
                            tx,
                            &job_id,
                            worker,
                            OperationState::Failed,
                            "MISSING_SNAPSHOT",
                            jobs::Tally::AsCounted,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                );
                return Ok(false);
            }
        };
        match outcome {
            Ok(worked) => Ok(worked),
            // Waiting is not the job's fault (a busy database, or no recycle
            // bin known yet): it goes back to the queue as it stood, as at a
            // shutdown, with why it waits on its work, and the worker waits
            // before it takes it again. A put-back that fails leaves it to
            // its lease.
            Err(error @ (ManagementError::Busy(_) | ManagementError::BinsUnknown(_))) => {
                let cause = match &error {
                    ManagementError::Busy(cause) => {
                        tracing::warn!(job_id, "management job waits: {cause}");
                        cause.clone()
                    }
                    other => {
                        tracing::debug!(job_id, "management job waits: {other}");
                        other.to_string()
                    }
                };
                let released =
                    self.parts
                        .db
                        .write_blocking(Lane::Background, "management.release", |tx| {
                            let now = self.parts.clock.now_secs();
                            Ok::<_, ManagementError>(jobs::release_until(
                                tx,
                                &job_id,
                                worker,
                                now,
                                Some(&cause),
                                now,
                            )?)
                        });
                if let Err(error) = released {
                    tracing::warn!(%error, job_id, "management job not put back; its lease brings it back");
                }
                Err(error)
            }
            Err(error) => {
                tracing::error!(%error, job_id, "management job failed");
                self.clear_recovery_defers(&job_id);
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.fail_job", |tx| {
                        Ok::<_, ManagementError>(store::fail_job(
                            tx,
                            &job_id,
                            worker,
                            "MANAGEMENT_FAILED",
                            self.parts.clock.now_secs(),
                        )?)
                    })?;
                if phase != Some(ManagementPhase::Planning) {
                    self.scan_written_roots(&job_id);
                }
                Ok(true)
            }
        }
    }

    /// Honour a pause, a stop, or a server shutdown. True when the job
    /// left `running` (or went back to the queue) and the step must end.
    pub(super) fn checkpoint(&self, job_id: &str, worker: &str) -> Result<bool, ManagementError> {
        if self
            .shutdown
            .as_ref()
            .is_some_and(|shutdown| shutdown.is_cancelled())
        {
            self.parts
                .db
                .write_blocking(Lane::Background, "management.release", |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                })?;
            return Ok(true);
        }
        self.parts
            .db
            .write_blocking(Lane::Background, "management.checkpoint", |tx| {
                Ok(jobs::checkpoint(tx, job_id, worker, self.parts.clock.now_secs())?.is_some())
            })
    }

    /// Mark dirty the roots of bundles in `job_id` that still need a scan:
    /// either cleanup stayed unsettled (`state != Cleaned`), or any non-adopted
    /// audio row was left unsynced (manual tag edit, undo, externally edited
    /// source, or unreadable operation JSON). Cleanly settled `from_match`
    /// bundles and pure moves already refreshed `local_tracks` inline and
    /// patched the folder watcher after cleanup.
    fn scan_unsettled_written_roots(&self, job_id: &str) {
        let roots = self.parts.db.read_long(
            "management.unsettled_written_roots",
            &droppedneedle_kernel::db::CancelFlag::never(),
            |conn| {
                let mut roots = std::collections::BTreeSet::new();
                for (_, bundle_id) in store::applied_bundles(conn, job_id)? {
                    let journals = JournalStore::new(conn)
                        .bundle(&bundle_id)
                        .map_err(|error| ManagementError::Store(error.to_string()))?;
                    let all_roots_marked = journals.iter().all(|journal| {
                        roots.contains(&journal.dest_root)
                            && journal
                                .source
                                .as_ref()
                                .is_none_or(|(root, _)| roots.contains(root))
                    });
                    if all_roots_marked {
                        continue;
                    }
                    let unsettled = journals
                        .iter()
                        .any(|journal| journal.state != crate::publish::JournalState::Cleaned);
                    let needs_rescan = unsettled
                        || crate::publish::planner::recorded_bundle_has_unsynced_audio(
                            conn, &bundle_id, &journals,
                        );
                    if !needs_rescan {
                        continue;
                    }
                    for journal in journals {
                        roots.insert(journal.dest_root);
                        if let Some((root, _)) = journal.source {
                            roots.insert(root);
                        }
                    }
                }
                Ok::<_, ManagementError>(roots)
            },
        );
        match roots {
            Ok(roots) if roots.is_empty() => {}
            Ok(roots) => {
                for root in &roots {
                    self.parts.core.dirty.mark(root);
                }
                self.parts.wakeups.notify("scan");
            }
            Err(error) => {
                tracing::warn!(%error, job_id, "unsettled written folders unreadable; the next scan reads them");
            }
        }
    }

    /// Have the scan read every library folder a failed run's published albums
    /// wrote in, so nothing left partial waits for the watcher.
    fn scan_written_roots(&self, job_id: &str) {
        // One snapshot, so the bundles and their journals agree.
        let roots = self.parts.db.read_long(
            "management.written_roots",
            &droppedneedle_kernel::db::CancelFlag::never(),
            |conn| {
                let mut roots = std::collections::BTreeSet::new();
                for (_, bundle_id) in store::applied_bundles(conn, job_id)? {
                    let journals = JournalStore::new(conn)
                        .bundle(&bundle_id)
                        .map_err(|error| ManagementError::Store(error.to_string()))?;
                    for journal in journals {
                        roots.insert(journal.dest_root);
                        if let Some((root, _)) = journal.source {
                            roots.insert(root);
                        }
                    }
                }
                Ok::<_, ManagementError>(roots)
            },
        );
        match roots {
            Ok(roots) if roots.is_empty() => {}
            Ok(roots) => {
                for root in &roots {
                    self.parts.core.dirty.mark(root);
                }
                self.parts.wakeups.notify("scan");
            }
            Err(error) => {
                tracing::warn!(%error, job_id, "written folders unreadable; the next scan reads them");
            }
        }
    }

    pub(super) fn heartbeat(&self, job_id: &str, worker: &str) -> Result<bool, ManagementError> {
        self.parts
            .db
            .write_blocking(Lane::Background, "management.heartbeat", |conn| {
                Ok(jobs::heartbeat(
                    conn,
                    job_id,
                    worker,
                    self.parts.clock.now_secs(),
                )?)
            })
    }

    pub(super) fn pinned(snapshot: &Snapshot) -> Result<PinnedProfile, ManagementError> {
        serde_json::from_str(&snapshot.profile_snapshot_json).map_err(|error| {
            ManagementError::Store(format!("stored profile snapshot unreadable: {error}"))
        })
    }

    /// Plan every album of a job, then mark it ready. Planning starts over
    /// when a job comes back to it.
    fn plan(&self, job_id: &str, worker: &str) -> Result<(), ManagementError> {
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
                super::automatic::queue_automatic_management(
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
                    super::automatic::queue_automatic_management(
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
    pub(super) fn apply_automatic(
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
    pub(super) fn keep_items(
        &self,
        snapshot: &Snapshot,
        worker: &str,
        items: &[PlannedItem],
    ) -> Result<bool, ManagementError> {
        self.keep_items_with_progress(snapshot, worker, items, None)
    }

    fn keep_items_with_progress(
        &self,
        snapshot: &Snapshot,
        worker: &str,
        items: &[PlannedItem],
        progress: Option<(i64, &Summary)>,
    ) -> Result<bool, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        let now = self.parts.clock.now_secs();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.keep_items", |tx| {
                store::insert_items(tx, job_id, snapshot, items, now)?;
                if let Some((completed, summary)) = progress {
                    jobs::update_planning_progress(tx, job_id, worker, completed, now)?;
                    store::update_snapshot_summary(tx, job_id, summary, now)?;
                }
                Ok::<_, ManagementError>(())
            })?;
        if self.checkpoint(job_id, worker)? {
            return Ok(false);
        }
        self.heartbeat(job_id, worker)
    }

    fn flush_planning_progress(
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

    fn plan_preview(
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

    /// A person's preview of more than one album never writes over a file
    /// changed outside the app that automatic management has not looked at
    /// yet: the check it runs blocks the album here, and where the folder
    /// is managed automatically the album is marked as it would be.
    /// Previewing the album by itself overwrites the change.
    pub(super) fn hold_changed(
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

    /// Plan putting each album of the linked apply back.
    fn plan_undo(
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
            item.eligibility = super::models::Eligibility::Eligible;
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
                    .push(super::models::FieldMutation {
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
                .map(|(name, values)| super::models::DesiredField {
                    name,
                    value: profile::json_value(&values),
                })
                .collect();
            item.diff.sidecars = file
                .plan
                .sidecars
                .iter()
                .map(|sidecar| super::models::SidecarMove {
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
                item.eligibility = super::models::Eligibility::Warning;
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
                if target.eligibility == super::models::Eligibility::Eligible {
                    target.eligibility = super::models::Eligibility::Warning;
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

    /// The override revision a write compares for each file of an album,
    /// preloaded in one database snapshot for `track_ids` so the returned
    /// closure performs O(1) map lookup with zero per-track DB round trips.
    /// For an undo of a tag edit, the overrides the edit itself saved do
    /// not count as a change: the file's revision then reads as it was
    /// before the edit, so the edit can be undone.
    pub(super) fn override_lookup<'a>(
        &'a self,
        album_id: &'a str,
        track_ids: &[String],
        undoes: Option<(&str, i64)>,
    ) -> Result<impl Fn(&str) -> u64 + 'a, ManagementError> {
        let (saved, overrides) =
            self.parts
                .db
                .read_blocking("management.override_lookup", |conn| {
                    let saved = match undoes {
                        Some((job, ordinal)) => store::edit_override_revisions(conn, job, ordinal)?,
                        None => Default::default(),
                    };
                    let overrides =
                        store::load_overrides_for_albums(conn, &[album_id.to_owned()], track_ids)?;
                    Ok::<_, ManagementError>((saved, overrides))
                })?;
        Ok(move |track_id: &str| {
            let live = overrides.revision_for(album_id, track_id);
            match saved.get(track_id) {
                Some((after, before)) if *after == live => *before,
                _ => live,
            }
        })
    }

    /// Write the queued albums of an applying job one at a time. A scan
    /// that starts in between, or the library being switched off, hands
    /// the job back to the queue until that is over. An album waiting on
    /// unsettled publish recovery is skipped in favour of independent
    /// albums; when only unsettled albums remain, the job yields with
    /// bounded exponential backoff until recovery wakes it.
    /// Run the applying work items of `job_id`. Returns `Ok(true)` when work
    /// ran or the job finished, and `Ok(false)` when the job yielded without
    /// progress (e.g. a scan is active on the next album's roots or the
    /// library switched off), so the caller rests instead of busy-spinning.
    fn apply_work(&self, job_id: &str, worker: &str) -> Result<bool, ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        let undo = snapshot.job_mode().is_some_and(JobMode::restores);
        let whole_profile = profile_run(&snapshot);
        let mut fill_in = self.fill_in_run(&snapshot)?;
        let mut min_ordinal: i64 = 0;
        let mut deferred_any = false;
        let mut worked_any = false;
        loop {
            if let Some(progress) = self.apply_halted(job_id, worker, worked_any)? {
                return Ok(progress);
            }
            let now = self.parts.clock.now_secs();
            let Some(ordinal) =
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.claim_work", |tx| {
                        Ok::<_, ManagementError>(jobs::claim_work_from(
                            tx,
                            job_id,
                            min_ordinal,
                            now,
                        )?)
                    })?
            else {
                if deferred_any {
                    // No other runnable album remains in this job: back off
                    // rather than busy-spinning while recovery settles.
                    let backoff = self.next_recovery_backoff(job_id, worked_any);
                    self.parts.db.write_blocking(
                        Lane::Background,
                        "management.apply_work_yield",
                        |tx| {
                            let now = self.parts.clock.now_secs();
                            Ok::<_, ManagementError>(jobs::release_until(
                                tx,
                                job_id,
                                worker,
                                now + backoff,
                                Some(WAITING_ON_RECOVERY),
                                now,
                            )?)
                        },
                    )?;
                    return Ok(true);
                }
                self.clear_recovery_defers(job_id);
                let refreshes = self.refresh_targets(&snapshot);
                self.parts.db.write_blocking(
                    Lane::Background,
                    "management.finish_apply",
                    |tx| {
                        if store::finish_apply(tx, job_id, worker, self.parts.clock.now_secs())? {
                            self.queue_refreshes(tx, job_id, &refreshes)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                )?;
                self.scan_unsettled_written_roots(job_id);
                return Ok(true);
            };
            if self.yield_to_scan(&snapshot, ordinal, worker)? {
                return Ok(false);
            }
            // The lookups can take minutes: what stops a run is seen again
            // before the album is written.
            let mut left_out = None;
            if let Some(run) = fill_in.as_mut() {
                match self.fill_in(run, &snapshot, ordinal, worker)? {
                    // The checkpoint sees the job is no longer held.
                    Filled::LeaseLost => {
                        return Ok(self
                            .apply_halted(job_id, worker, worked_any)?
                            .unwrap_or(worked_any));
                    }
                    Filled::Done {
                        looked,
                        left_out: note,
                    } => {
                        if looked {
                            if let Some(progress) = self.apply_halted(job_id, worker, worked_any)? {
                                return Ok(progress);
                            }
                            if self.yield_to_scan(&snapshot, ordinal, worker)? {
                                return Ok(false);
                            }
                        }
                        left_out = note;
                    }
                }
            }
            let Some((failure, bundle_id, mut result)) =
                self.apply_album(&snapshot, ordinal, undo)?
            else {
                // The album's earlier publish is not settled yet: put this
                // album back as waiting on recovery and check whether later
                // independent albums in the job can still proceed.
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.defer_work", |tx| {
                        let now = self.parts.clock.now_secs();
                        jobs::defer_running_work(tx, job_id, WAITING_ON_RECOVERY, now)?;
                        jobs::heartbeat(tx, job_id, worker, now)?;
                        Ok::<_, ManagementError>(())
                    })?;
                deferred_any = true;
                min_ordinal = ordinal.saturating_add(1);
                continue;
            };
            worked_any = true;
            self.clear_recovery_defers(job_id);
            if failure.is_none()
                && let Some(note) = left_out
                && let Some(result) = result.as_object_mut()
            {
                let warnings = result
                    .entry("warnings")
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if let Some(warnings) = warnings.as_array_mut() {
                    warnings.push(note.into());
                }
                let count = result
                    .get("warning_count")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                result.insert("warning_count".to_owned(), (count + 1).into());
            }
            if failure.is_none()
                && let Some(extra) = self.after_album(&snapshot, ordinal)
                && let (Some(result), serde_json::Value::Object(extra)) =
                    (result.as_object_mut(), extra)
            {
                result.extend(extra);
            }
            if failure.is_none() && whole_profile {
                let before = self.record_applied(job_id, ordinal, &bundle_id)?;
                if !before.is_empty()
                    && let Some(result) = result.as_object_mut()
                {
                    result.insert("records_before".to_owned(), before.into());
                }
            }
            // An undo of a profile run gives back the records that run
            // replaced, with the bytes from before it.
            if failure.is_none()
                && snapshot.job_mode() == Some(JobMode::Undo)
                && let Some(source) = snapshot.linked_job_id.as_deref()
            {
                self.restore_replaced(source, ordinal)?;
            }
            self.parts
                .db
                .write_blocking(Lane::Background, "management.finish_work", |tx| {
                    let now = self.parts.clock.now_secs();
                    store::finish_work(tx, job_id, ordinal, failure.as_ref(), &result, now)?;
                    jobs::heartbeat(tx, job_id, worker, now)?;
                    Ok::<_, ManagementError>(())
                })?;
        }
    }

    /// Whether an applying run stops before its next album: `Some` with
    /// what it returns after a pause, a stop, a lost lease or the library
    /// being switched off.
    fn apply_halted(
        &self,
        job_id: &str,
        worker: &str,
        worked_any: bool,
    ) -> Result<Option<bool>, ManagementError> {
        if self.checkpoint(job_id, worker)? {
            self.clear_recovery_defers(job_id);
            self.scan_unsettled_written_roots(job_id);
            return Ok(Some(worked_any));
        }
        if self.library_off() {
            self.parts.db.write_blocking(
                Lane::Background,
                "management.apply_work_release",
                |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                },
            )?;
            return Ok(Some(false));
        }
        Ok(None)
    }

    /// Hand the job back while a scan is active or queued on one of album
    /// `ordinal`'s own source or destination folders. True when it did.
    fn yield_to_scan(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
        worker: &str,
    ) -> Result<bool, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        let album_roots = self
            .parts
            .db
            .read_blocking("management.album_roots", |conn| {
                let mut roots = Vec::new();
                for item in store::bundle_items(conn, job_id, ordinal)? {
                    if !item.source_root.is_empty() {
                        roots.push(item.source_root);
                    }
                    if let Some(dest) = item.dest_root
                        && !dest.is_empty()
                    {
                        roots.push(dest);
                    }
                }
                if let Some(target) = &snapshot.target_root_id
                    && !target.is_empty()
                {
                    roots.push(target.clone());
                }
                roots.sort();
                roots.dedup();
                Ok::<_, ManagementError>(roots)
            })?;
        let root_scanning = !album_roots.is_empty()
            && (self.parts.core.root_activity.is_scanning_any(&album_roots)
                || match self.parts.coordinator.current_scan_roots() {
                    Ok(roots) => roots
                        .iter()
                        .any(|root| album_roots.iter().any(|album_root| album_root == root)),
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            job_id,
                            "active scan roots unreadable; yielding management job"
                        );
                        true
                    }
                });
        if root_scanning {
            self.parts.db.write_blocking(
                Lane::Background,
                "management.apply_work_release",
                |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                },
            )?;
        }
        Ok(root_scanning)
    }

    fn next_recovery_backoff(&self, job_id: &str, reset: bool) -> f64 {
        let mut defers = self
            .parts
            .recovery_defers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempt = if reset {
            0
        } else {
            defers.get(job_id).copied().unwrap_or(0)
        };
        let delay = RECOVERY_BACKOFF_SECS[attempt.min(RECOVERY_BACKOFF_SECS.len() - 1)];
        defers.insert(job_id.to_owned(), attempt.saturating_add(1));
        delay
    }

    fn clear_recovery_defers(&self, job_id: &str) {
        self.parts
            .recovery_defers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(job_id);
    }

    /// Record the bytes a profile run placed for one album as the app's
    /// (see [`takeover::record_applied`]). Runs again with the album when
    /// a crash came between the commit and here.
    fn record_applied(
        &self,
        job_id: &str,
        ordinal: i64,
        bundle_id: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, ManagementError> {
        let written: std::collections::HashSet<String> = self
            .parts
            .db
            .read_blocking("management.record_applied_bundle_items", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
            })?
            .into_iter()
            .filter(|item| item.desired.plan.is_some() && item.eligibility.writes())
            .filter_map(|item| item.track_id)
            .collect();
        let placed: Vec<(String, String)> = self
            .parts
            .db
            .read_blocking("management.applied_bundle", |conn| {
                JournalStore::new(conn)
                    .bundle(bundle_id)
                    .map_err(|error| ManagementError::Store(error.to_string()))
            })?
            .into_iter()
            .filter_map(|journal| Some((journal.track_id?, journal.staged_sha256)))
            .filter(|(track_id, _)| written.contains(track_id))
            .collect();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.record_applied", |tx| {
                Ok(takeover::record_applied(tx, job_id, ordinal, &placed)?)
            })
    }

    /// Whether the publisher committed `bundle_id`. An unreadable journal
    /// counts as not committed, and says so in the log.
    pub(super) fn committed(&self, bundle_id: &str) -> bool {
        self.parts
            .held_bundles
            .committed(bundle_id)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, bundle_id, "publish journal unreadable");
                false
            })
    }

    /// Apply one album: its outcome, its bundle id and the result to
    /// record, or `None` when an earlier attempt's publish is still
    /// unsettled. The bundle id is recorded on the work row before
    /// anything is written, so an album the publisher committed is never
    /// lost to a crash or a late error: recovery runs first, and a
    /// committed album counts as written and can be undone. A saved bundle
    /// id is never replaced while its journals are unsettled.
    fn apply_album(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
        undo: bool,
    ) -> Result<Option<(Option<ItemReason>, String, serde_json::Value)>, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        if let Some(earlier) = self
            .parts
            .db
            .read_blocking("management.work_bundle", |conn| {
                Ok::<_, ManagementError>(jobs::work_bundle(conn, job_id, ordinal)?)
            })?
        {
            if let Err(error) = self.parts.publishing.settle_publishes() {
                tracing::warn!(%error, bundle_id = earlier, "publish recovery did not finish");
            }
            if self.committed(&earlier) {
                let items = self
                    .parts
                    .db
                    .read_blocking("management.committed_bundle_items", |conn| {
                        Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
                    })
                    .unwrap_or_default();
                return Ok(Some((
                    None,
                    earlier,
                    result_with_warnings("committed", &items),
                )));
            }
            let unsettled = self
                .parts
                .held_bundles
                .unsettled(&earlier)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, bundle_id = earlier, "publish journal unreadable");
                    true
                });
            if unsettled {
                tracing::info!(
                    bundle_id = earlier,
                    "earlier publish still unsettled; album waits"
                );
                return Ok(None);
            }
        }
        let bundle_id = self.parts.ids.new_id();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.set_work_bundle", |conn| {
                Ok::<_, ManagementError>(jobs::set_work_bundle(conn, job_id, ordinal, &bundle_id)?)
            })?;
        let items = self
            .parts
            .db
            .read_blocking("management.apply_album_bundle_items", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
            })?;
        Ok(Some(
            match self.publish_album(snapshot, &items, undo, &bundle_id) {
                Ok(applied) => (
                    None,
                    applied.bundle_id,
                    result_with_warnings(applied.outcome.as_str(), &items),
                ),
                // The database was busy: the job goes back to the queue. The
                // next pass finds this bundle empty and starts afresh, or
                // finds the publish it stopped and waits for recovery.
                Err(Refused::Busy(error)) => return Err(error),
                Err(_) if self.committed(&bundle_id) => {
                    (None, bundle_id, result_with_warnings("committed", &items))
                }
                // A publish that stopped part way (the journal still holds
                // it) is settled by recovery, which finishes or unwinds it;
                // the album waits for that instead of failing now.
                Err(_)
                    if self
                        .parts
                        .held_bundles
                        .unsettled(&bundle_id)
                        .unwrap_or(true) =>
                {
                    tracing::warn!(
                        bundle_id,
                        "publish stopped part way; album waits for recovery"
                    );
                    return Ok(None);
                }
                Err(Refused::Reason(reason)) => {
                    let result = serde_json::json!({ "reason": reason });
                    (Some(reason), bundle_id, result)
                }
            },
        ))
    }

    /// Why an album may no longer be written as planned: settings, its
    /// match, or its files moved since the preview.
    fn album_gate(
        &self,
        snapshot: &Snapshot,
        items: &[PlannedItem],
        organizes: bool,
    ) -> Result<(), Refused> {
        if !self.stale_reasons(snapshot).is_empty() {
            return Err(Refused::Reason(ItemReason {
                code: "PROFILE_CHANGED".to_owned(),
                message: "Library Management settings or the library folders changed while this run was applying."
                    .to_owned(),
                action: "Make a new preview for the albums that were not written yet.".to_owned(),
            }));
        }
        let Some(first) = items.first() else {
            return Err(reasons::not_scheduled().into());
        };
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        let state = self
            .parts
            .db
            .read_blocking("management.album_gate", |conn| {
                Ok::<_, ManagementError>((
                    planner::match_gate(conn, &first.album_id, manage_unconfirmed)?,
                    store::album_state(conn, &first.album_id)?,
                ))
            });
        let (gate, (revision, tracks)) =
            state.map_err(|error| Refused::unread(error, &first.album_id, "album state"))?;
        let mut planned_items = items
            .iter()
            .filter_map(|item| item.desired.plan.as_ref())
            .peekable();
        let is_local_bundle = planned_items.peek().is_some()
            && planned_items.all(|plan| {
                plan.identity
                    .release_mbid
                    .starts_with(super::custom::LOCAL_PREFIX)
            });
        if let Some(reason) = gate {
            let allowed = snapshot
                .intent()
                .tag_edit
                .as_ref()
                .is_some_and(|edit| edit.mode != super::models::TagEditMode::ResetCanonical)
                || is_local_bundle;
            if !allowed {
                return Err(reason.into());
            }
        }
        let planned: std::collections::BTreeSet<&str> = items
            .iter()
            .filter_map(|item| item.track_id.as_deref())
            .collect();
        let current: std::collections::BTreeSet<&str> = tracks.iter().map(String::as_str).collect();
        let membership_holds = if organizes {
            planned == current
        } else {
            planned.is_subset(&current)
        };
        if revision != Some(first.album_revision) || !membership_holds {
            return Err(reasons::album_changed().into());
        }
        Ok(())
    }

    /// A run that replaces a cover with the edition's archive cover checks
    /// again, at apply, that the album's match still allows it: accepted,
    /// exact, and not marked as looking wrong.
    fn edition_cover_gate(
        &self,
        plans: &[crate::publish::PlanItem],
        items: &[PlannedItem],
    ) -> Result<(), Refused> {
        let replaces = plans
            .iter()
            .flat_map(|plan| &plan.outputs)
            .any(|output| output.replaces.is_some());
        let Some(first) = items.first().filter(|_| replaces) else {
            return Ok(());
        };
        let allowed = self
            .parts
            .db
            .read_blocking("management.edition_cover_gate", |conn| {
                Ok::<_, ManagementError>(planner::edition_gate(conn, &first.album_id)?)
            })
            .map_err(|error| Refused::unread(error, &first.album_id, "match state"))?;
        if allowed {
            Ok(())
        } else {
            Err(reasons::edition_cover_withdrawn().into())
        }
    }

    /// Publish one album; the error is the reason every file in it shares.
    fn publish_album(
        &self,
        snapshot: &Snapshot,
        items: &[PlannedItem],
        undo: bool,
        bundle_id: &str,
    ) -> Result<crate::publish::session::AppliedBundle, Refused> {
        let pinned = Self::pinned(snapshot).ok();
        let album_root = items.first().map(|item| item.source_root.as_str());
        let root_pinned = pinned
            .as_ref()
            .map(|p| album_root.map_or(p, |root| p.for_root(root)));
        // Whether this album's root profile moves or renames files: then the
        // album must still be exactly the files that were planned.
        let organizes = snapshot.target_root_id.is_some()
            || root_pinned.is_some_and(|p| {
                p.profile.organization.rename_enabled || p.profile.organization.move_enabled
            });
        if !undo {
            self.album_gate(snapshot, items, organizes)?;
        }
        if !undo && items.iter().any(|item| item.desired.recycle_incoming) {
            return self.apply_recycle_incoming(snapshot, items, bundle_id);
        }
        let mut plans = planner::bundle_plans(items);
        if plans.is_empty() {
            return Err(reasons::not_scheduled().into());
        }
        if !undo {
            self.plan_replacements(items, &mut plans)?;
            self.edition_cover_gate(&plans, items)?;
        }
        self.plan_output_bins(&mut plans)?;
        let album_id = items
            .first()
            .map(|item| item.album_id.clone())
            .unwrap_or_default();
        let undoes = match (snapshot.job_mode(), &snapshot.linked_job_id, items.first()) {
            (Some(JobMode::Undo), Some(source), Some(first)) => {
                Some((source.as_str(), first.bundle_ordinal))
            }
            _ => None,
        };
        let track_ids: Vec<String> = items
            .iter()
            .filter_map(|item| item.track_id.clone())
            .collect();
        let override_of = self
            .override_lookup(&album_id, &track_ids, undoes)
            .map_err(|error| Refused::unread(error, &album_id, "tag edit override record"))?;
        let (profile_rev, naming_rev) = match root_pinned {
            Some(p)
                if pinned
                    .as_ref()
                    .is_some_and(PinnedProfile::has_root_profiles) =>
            {
                (
                    p.profile.revision.as_str(),
                    crate::management::settings::naming_policy_revision(
                        &p.naming_script,
                        p.multi_disc_naming_script.as_ref(),
                    ),
                )
            }
            _ => (
                snapshot.profile_revision.as_str(),
                snapshot.naming_revision.clone(),
            ),
        };
        let pins = SealPins {
            profile: profile::seal_revision(profile_rev),
            naming: profile::seal_revision(&naming_rev),
            settings: profile::seal_revision(&snapshot.settings_revision),
        };
        self.parts
            .publishing
            .publish_plans(
                bundle_id,
                plans,
                pins,
                &override_of,
                profile_run(snapshot),
                snapshot.job_mode(),
            )
            .map_err(|error| {
                // The database refused a call, or no recycle bin is known:
                // the publish stopped where it was, and the job goes back
                // to the queue. The error says which.
                if let crate::publish::PublishError::Interrupted(cause) = &error {
                    tracing::warn!(%error, job_id = snapshot.job.id, "management publish waits");
                    return Refused::Busy(ManagementError::Busy(cause.clone()));
                }
                if let crate::publish::PublishError::BinsUnknown(cause) = error {
                    return Refused::Busy(ManagementError::BinsUnknown(
                        crate::removal::bins_unknown(cause, crate::removal::BinUse::Run),
                    ));
                }
                let reason = reasons::from_publish(&error);
                let detail = error.detail();
                let track_id = detail.and_then(|detail| detail.track_id.as_deref());
                let path = detail
                    .and_then(|detail| detail.file.as_ref())
                    .map(|file| format!("{}:{}", file.root_id, file.rel));
                if reason.code == "WRITE_FAILED"
                    || reason.code == "BASELINE_UNAVAILABLE"
                    || reason.code == "TAG_VERIFY_MISMATCH"
                {
                    tracing::error!(
                        %error,
                        job_id = snapshot.job.id,
                        album_id = %album_id,
                        track_id,
                        path,
                        "management publish failed"
                    );
                } else {
                    tracing::info!(
                        %error,
                        job_id = snapshot.job.id,
                        album_id = %album_id,
                        track_id,
                        path,
                        "management publish refused"
                    );
                }
                Refused::Reason(reason)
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

/// Build an applied album's work result JSON, attaching warning counts and
/// distinct item warnings (such as ReplayGain or shared-folder sidecar notes)
/// when any written file in the bundle carried warnings.
fn result_with_warnings(outcome: &str, items: &[PlannedItem]) -> serde_json::Value {
    let mut warning_count: usize = 0;
    let mut warnings: Vec<String> = Vec::new();
    for item in items.iter().filter(|item| item.eligibility.writes()) {
        warning_count += item.facts.warnings.len();
        for warning in &item.facts.warnings {
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }
    }
    if warning_count == 0 {
        serde_json::json!({ "outcome": outcome })
    } else {
        serde_json::json!({
            "outcome": outcome,
            "warning_count": warning_count,
            "warnings": warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview's token signs the expiry its row reads back, even when
    /// rounding to the millisecond crosses a second.
    #[test]
    fn a_token_signs_the_expiry_the_row_reads_back() {
        for at in [1_760_086_400.999_7, 1_760_086_400.123_456, 1_760_086_400.0] {
            let stored = crate::clock::secs(crate::clock::ms(at));
            assert_eq!(token_expiry(at), token_expiry(stored), "{at}");
        }
    }

    /// A read an album needs during apply that finds the database busy
    /// sends the job back to the queue; only another failure leaves the
    /// album alone as failed.
    #[test]
    fn a_busy_read_during_apply_never_fails_the_album() {
        let busy = Refused::unread(ManagementError::Busy("busy".to_owned()), "a", "album state");
        assert!(matches!(busy, Refused::Busy(ManagementError::Busy(_))));
        let broken = Refused::unread(
            ManagementError::Store("gone".to_owned()),
            "a",
            "album state",
        );
        assert!(matches!(broken, Refused::Reason(reason) if reason.code == "WRITE_FAILED"));
    }
}
