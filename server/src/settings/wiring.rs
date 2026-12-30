//! Settings bundle: the section service, its save effects,
//! the verify probes, Library Management, and the HTTP surface.
//!
//! [`SettingsSetup`] is the one `AppState` field settings adds. It holds
//! the [`SettingsService`](crate::settings::services::SettingsService)
//! with its post-save fan-out wired (provider-cache invalidation over
//! the shared cache plus the jobs-owned events kick) and the connection
//! probes behind the verify endpoints, the MusicBrainz lifecycle and the
//! Library Management service over the same store.
//!
//! [`routes`] declares `/api/v3/settings/*`, the plain sections from the
//! section [`registry`](super::registry) and the rest by hand, every
//! handler taking `Admin` except the Connect Apps read, plus the per-user
//! section prefs (`/me/section-prefs`) for any signed-in user.

use std::sync::Arc;

use crate::admin::backups::SecondFolderSite;
use crate::appearance::store::AppearanceStore;
use crate::appearance::wiring::AppearanceSetup;
use crate::bootstrap::Outbound;
use crate::settings::effects::Effects;
use crate::settings::library_catalog::SqliteLibraryPolicyCatalog;
use crate::settings::library_policy_service::LibraryPolicyService;
use crate::settings::models::LibraryScanScheduleResponse;
use crate::settings::musicbrainz::MusicBrainzLifecycle;
use crate::settings::section_prefs::SectionPrefs;
use crate::settings::services::SettingsService;
use crate::settings::verify::{LiveProbes, VerifyProbes};
use droppedneedle_acquire::import_folder::site::ImportFolderCheck;
use droppedneedle_acquire::probes::DeemixChecks;
use droppedneedle_catalog::metadata::library::LocalCatalog;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_library::management::settings::service::LibraryManagementService;
use droppedneedle_library::policy::OtherFolders;
use droppedneedle_library::publish::bin::BinSource;
use droppedneedle_library::removed_roots::RemovedRootCleanup;
use droppedneedle_library::settings_models::{
    LibraryManagementSettingsResponse, LibrarySettingsResponse,
};
use droppedneedle_providers::Providers;

/// Everything the settings routers need, built once at boot.
#[derive(Clone)]
pub struct SettingsSetup {
    db: Db,
    clock: Arc<dyn Clock>,
    service: Arc<SettingsService>,
    lifecycle: Arc<MusicBrainzLifecycle>,
    management: Arc<LibraryManagementService>,
    prefs: Arc<SectionPrefs>,
    policy: Arc<LibraryPolicyService>,
    /// Checks the recycle bin path the Library Management settings show.
    bins: BinSource,
    /// The download and import folders the library settings warn a
    /// library folder overlaps.
    other_folders: OtherFolders,
    /// The scan history the schedule shows its last scan from.
    scans: Arc<LocalCatalog>,
    /// The appearance routes, which save the site section through the
    /// same service.
    appearance: AppearanceSetup,
    /// Deemix's Test, on the session DroppedNeedle keeps with Deemix.
    deemix: Arc<DeemixChecks>,
    /// Checks and marks the second backups folder an admin saves.
    second_folder: SecondFolderSite,
    /// Save-time overlap checks for the import folder setting.
    import_folder_check: ImportFolderCheck,
}

impl SettingsSetup {
    /// Build over the platform's settings, database, ids and deployment
    /// timezone, with the wired fan-out in `effects`. The Library
    /// Management routes save through `management`, the library's own
    /// service, so an activation dry run and a page save never save over
    /// each other. The Verify routes check keys through `probes`, the
    /// section prefs read Last.fm links through `lastfm`, and the Library
    /// Management settings say through `bins` when the recycle bin path is
    /// not used. The appearance routes use `appearance`, the store the
    /// admin routes share, and Deemix's Test `deemix`, the checks on the
    /// session the Deezer source keeps. A save of a person's section
    /// switches queues their Discover app playlists' refresh through
    /// `app_lists`.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        platform: &Platform,
        effects: Effects,
        outbound: &Outbound,
        management: Arc<LibraryManagementService>,
        probes: Arc<dyn VerifyProbes>,
        bins: BinSource,
        appearance: AppearanceStore,
        deemix: Arc<DeemixChecks>,
        app_lists: crate::settings::section_prefs::QueueAppLists,
    ) -> Self {
        let store = platform.settings.clone();
        let service = Arc::new(
            SettingsService::new(store.clone(), effects.clone(), platform.ids.clone(), probes)
                .with_timezone(platform.config.timezone.clone()),
        );
        let downloads = droppedneedle_acquire::wiring::recycle_guard(
            &platform.settings,
            platform.config.imports_dir(),
            platform.config.slskd_downloads_path.clone(),
            platform.config.plugins_dir(),
        );
        Self {
            db: platform.db.clone(),
            clock: platform.clock.clone(),
            policy: Arc::new(LibraryPolicyService::new(
                service.clone(),
                Arc::new(SqliteLibraryPolicyCatalog::new(platform.db.clone())),
                RemovedRootCleanup::new(
                    platform.db.clone(),
                    platform.clock.clone(),
                    store.live(),
                    droppedneedle_library::scan::watcher::WorkWakeups::from_shared(
                        platform.db.topic_wakeups(),
                    ),
                ),
            )),
            appearance: AppearanceSetup::build(platform, appearance, service.clone()),
            service,
            lifecycle: Arc::new(MusicBrainzLifecycle::new(store, effects, outbound.clone())),
            management,
            prefs: Arc::new(SectionPrefs::new(
                platform.db.clone(),
                platform.clock.clone(),
                app_lists,
            )),
            bins,
            other_folders: OtherFolders::new(downloads.clone(), platform.settings.live()),
            scans: Arc::new(LocalCatalog::new(platform.db.clone())),
            deemix,
            second_folder: SecondFolderSite::new(platform),
            import_folder_check: ImportFolderCheck::new(
                platform.settings.live(),
                platform.settings.live(),
                downloads,
                droppedneedle_acquire::wiring::app_dirs(&platform.config),
            ),
        }
    }

    /// The Verify probes production uses: keys are checked through the
    /// clients in `providers` and the platform's HTTP clients.
    pub fn live_probes(platform: &Platform, providers: &Providers) -> Arc<dyn VerifyProbes> {
        Arc::new(LiveProbes::new(
            platform.http.same_host_redirects().clone(),
            platform.http.no_redirect().clone(),
            platform.http.public_no_redirect().clone(),
            providers,
            droppedneedle_auth::federated::settings::InstallIds::new(platform.settings.clone()),
            platform.clock.clone(),
        ))
    }

    /// The wired section service.
    pub fn service(&self) -> &SettingsService {
        &self.service
    }

    /// The application database handle.
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The platform clock.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The second backups folder's checks.
    pub fn second_folder(&self) -> &SecondFolderSite {
        &self.second_folder
    }

    /// Save-time overlap checks for the import folder setting.
    pub fn import_folder_check(&self) -> &ImportFolderCheck {
        &self.import_folder_check
    }

    /// Each settings section's key, whether it was ever saved, and whether
    /// it reads now. States only, never values.
    pub fn section_states(&self) -> Vec<(&'static str, bool, bool)> {
        let unreadable = self.unreadable_sections();
        droppedneedle_kernel::runtime_config::registry::SECTION_KEYS
            .iter()
            .map(|key| {
                (
                    *key,
                    self.service.store.revision(key) > 0,
                    unreadable.contains(key),
                )
            })
            .collect()
    }

    /// The keys of the settings sections that do not read now.
    pub fn unreadable_sections(&self) -> Vec<&'static str> {
        droppedneedle_kernel::runtime_config::registry::unreadable_sections(&self.service.store)
    }

    /// What keeps the saved recycle bin from being used, if anything does,
    /// with the saved bin path.
    /// `None` too while the Library Management settings do not read, which
    /// the unreadable sections already name. Blocking: it resolves paths.
    pub fn recycle_bin_warning_blocking(
        &self,
    ) -> Option<(
        droppedneedle_library::settings_models::RecycleBinWarning,
        String,
    )> {
        let management = self
            .service
            .store
            .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
            .ok()?;
        let warning = self.bins.warning(&management.recycle_bin_path)?;
        Some((warning, management.recycle_bin_path))
    }

    /// `response` with what keeps a recycle bin from being used, if
    /// anything does. The check resolves paths, so it runs on the blocking
    /// pool.
    pub async fn with_bin_warning(
        &self,
        mut response: LibraryManagementSettingsResponse,
    ) -> LibraryManagementSettingsResponse {
        let bins = self.bins.clone();
        let configured = response.settings.recycle_bin_path.clone();
        match tokio::task::spawn_blocking(move || bins.warning(&configured)).await {
            Ok(warning) => response.recycle_bin_warning = warning,
            Err(error) => tracing::warn!(%error, "recycle bin check did not run"),
        }
        response
    }

    /// `response` with a warning for each library folder that overlaps a
    /// download folder or the import folder.
    pub async fn with_folder_warnings(
        &self,
        mut response: LibrarySettingsResponse,
    ) -> LibrarySettingsResponse {
        let warnings = self
            .folder_warnings(response.settings.clone().into_inner())
            .await;
        response.warnings.extend(warnings);
        response
    }

    /// A warning for each folder of `library` that overlaps a download
    /// folder or the import folder. The check resolves paths, so it runs
    /// on the blocking pool.
    pub async fn folder_warnings(&self, library: TypedLibrary) -> Vec<String> {
        let others = self.other_folders.clone();
        match tokio::task::spawn_blocking(move || others.overlap_warnings(&library)).await {
            Ok(warnings) => warnings,
            Err(error) => {
                tracing::warn!(%error, "library folder overlap check did not run");
                Vec::new()
            }
        }
    }

    /// The library policy routes' service.
    pub fn library_policy(&self) -> &LibraryPolicyService {
        &self.policy
    }

    /// The MusicBrainz lifecycle.
    pub fn lifecycle(&self) -> &MusicBrainzLifecycle {
        &self.lifecycle
    }

    /// Run one Library Management operation on the blocking pool: every
    /// operation reads and may write the config file, and validation
    /// checks the library roots on disk.
    pub async fn management<T, F>(&self, op: F) -> Result<T, SettingsError>
    where
        T: Send + 'static,
        F: FnOnce(&LibraryManagementService) -> Result<T, SettingsError> + Send + 'static,
    {
        let management = self.management.clone();
        match tokio::task::spawn_blocking(move || op(&management)).await {
            Ok(result) => result,
            Err(cause) => Err(SettingsError::internal(&format!(
                "library management task failed: {cause}"
            ))),
        }
    }

    /// Fill in when the last scan finished, from the scan history. The
    /// value is shown only: a history that cannot be read leaves it absent
    /// and is logged, and never fails the read or a save that already landed.
    pub async fn with_last_scan(
        &self,
        mut schedule: LibraryScanScheduleResponse,
    ) -> LibraryScanScheduleResponse {
        match self.scans.stats_extras().await {
            Ok(extras) => schedule.last_scan_at = extras.last_scan_at,
            Err(error) => {
                tracing::warn!(%error, "could not read the last scan for the schedule");
            }
        }
        schedule
    }

    /// The per-user section prefs.
    pub fn prefs(&self) -> &SectionPrefs {
        &self.prefs
    }

    /// The appearance routes' bundle.
    pub fn appearance(&self) -> &AppearanceSetup {
        &self.appearance
    }

    /// Deemix's Test.
    pub fn deemix(&self) -> &DeemixChecks {
        &self.deemix
    }
}

/// Every settings route: the section registry's, the hand-written
/// admin-only `/settings/*` routes, and the per-user section prefs.
pub fn routes() -> Routes<SettingsSetup> {
    use super::handlers as h;
    super::registry::routes()
        .admin(routes!(h::preview_unheld_songs))
        .admin(routes!(h::get_schedule, h::put_schedule))
        .admin(routes!(h::get_library, h::put_library))
        .admin(routes!(h::get_library_policy_tree))
        .admin(routes!(h::preview_library_script))
        .admin(routes!(h::preview_library_naming_rules))
        .admin(routes!(h::preview_library_policy_impact))
        .admin(routes!(h::preview_library_policy_apply))
        .admin(routes!(h::get_restorable_library_roots))
        .admin(routes!(h::restore_library_roots))
        .admin(routes!(h::get_removed_library_roots))
        .admin(routes!(h::drop_removed_library_root_tracks))
        .admin(routes!(h::verify_jellyfin))
        .admin(routes!(h::verify_navidrome))
        .admin(routes!(h::verify_plex))
        .admin(routes!(h::get_plex_libraries))
        .admin(routes!(h::verify_lastfm))
        .admin(routes!(h::verify_youtube))
        .admin(routes!(h::test_events_source))
        .admin(routes!(h::verify_hibp))
        .admin(routes!(h::verify_oidc))
        .admin(routes!(h::get_musicbrainz, h::put_musicbrainz))
        .admin(routes!(h::stage_brainzmash))
        .admin(routes!(h::consent_brainzmash))
        .admin(routes!(h::verify_musicbrainz))
        .admin(routes!(h::activate_brainzmash))
        .admin(routes!(h::test_slskd))
        .admin(routes!(h::test_deemix))
        .admin(routes!(h::get_sabnzbd, h::put_sabnzbd))
        .admin(routes!(h::test_sabnzbd))
        .admin(routes!(h::get_nzbget, h::put_nzbget))
        .admin(routes!(h::test_nzbget))
        .admin(routes!(h::get_source_priority, h::put_source_priority))
        .admin(routes!(h::get_policy, h::put_policy))
        .admin(routes!(h::list_indexers, h::create_indexer))
        .admin(routes!(h::get_search_backend, h::put_search_backend))
        .admin(routes!(h::update_indexer, h::delete_indexer))
        .admin(routes!(h::reorder_indexers))
        .admin(routes!(h::test_indexer))
        .admin(routes!(h::test_prowlarr))
        .admin(routes!(
            h::get_library_management,
            h::put_library_management
        ))
        .admin(routes!(h::get_library_management_activation_health))
        .admin(routes!(h::preview_library_management_impact))
        .admin(routes!(h::classify_library_management_drift))
        .admin(routes!(h::validate_library_management))
        .admin(routes!(h::delete_library_management_profile))
        .admin(routes!(h::copy_library_management_profile))
        .admin(routes!(h::get_library_management_preset_diff))
        .admin(routes!(h::export_library_management_profile))
        .admin(routes!(h::preview_library_management_profile_import))
        .admin(routes!(h::import_library_management_profile))
        .user(routes!(h::get_section_prefs, h::put_section_prefs))
}
