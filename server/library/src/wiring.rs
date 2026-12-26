//! Library bundle: one setup the app mounts.
//!
//! [`LibrarySetup`] only builds: the scan coordinator, the identify
//! service and queue, the contribution service and worker, the publish
//! cell, and the services over them ([`Scans`], [`Activity`],
//! [`Identification`], [`Publishing`], [`Imports`]), which it hands out.
//! `build` binds everything over the production provider clients, or over
//! the provider ports a test gives in [`Endpoints`]. [`LibraryServices`]
//! adds the services built over the setup; it is the state of the routes
//! [`routes`] lists for the app to mount, and it starts the background
//! loops.
//!
//! Store durability: roots, scan state, identification, contributions,
//! and the publish journal live in the application database.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::FromRef;

use super::activity::Activity;
use super::adapters::LoftyTagReader;
use super::contrib::ContribProviders;
use super::contrib::service::ContributionService;
use super::contrib::worker::VerificationWorker;
use super::corrections::service::Corrections;
use super::duplicates::Duplicates;
use super::identify::service::{IdentifyDeps, IdentifyService};
use super::identify::sqlite::SqliteIdentifyStore;
use super::import::Imports;
use super::loudness::Loudness;
use super::management::enrich::EnrichmentPort;
use super::management::service::Management;
use super::management::settings::service::LibraryManagementService;
use super::reconcile::service::Reconcile;
use super::repairs::service::{RepairWorker, Repairs};
use super::scan::coordinator::{
    LibraryScanCoordinator, ResolverSource, ScanEventPublisher, SharedResolver,
};
use super::scan::pool::{BlockingPool, IO_WORKERS, cpu_workers};
use super::scan::roots::RootRegistry;
use super::scan::sqlite_store::SqliteScanStore;
use super::scan::watcher::{DirtyScopes, WatcherState, WatcherSync, WorkWakeups};
use super::scans::Scans;
use super::service::{Identification, ServiceError};
use super::settings::LibrarySettings;
use super::sound::SoundAnalysis;
pub use crate::corrections::continuation::{NoopTrackRetargeter, TrackRetargeter};
use crate::jobs::service::Operations;
use crate::publish::paths::{CollisionKey, collision_key};
use crate::publish::planner::{PlanBundle, PlanItem};
use crate::publish::session::{PublishCell, Publishing};
use crate::removal::Mutations;
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_kernel::runtime_config::{Live, Plain};

/// Scan coordinator over the wired seams.
pub type ScanCoordinator = LibraryScanCoordinator<LoftyTagReader>;

#[derive(Debug, Default)]
struct RootCounts {
    scanning: usize,
    publishing: usize,
}

/// Per-root activity tracker coordinating scans, publishes, and the folder
/// watcher so activity on one root never blocks unrelated roots.
#[derive(Debug, Clone, Default)]
pub struct RootActivityGate {
    inner: Arc<std::sync::Mutex<HashMap<String, RootCounts>>>,
}

/// RAII guard decrementing `publishing` counts for a bundle's roots on drop.
pub struct PublishRootGuard {
    gate: RootActivityGate,
    roots: Vec<String>,
}

/// RAII guard decrementing `scanning` counts for a scan's roots on drop.
pub struct ScanRootGuard {
    gate: RootActivityGate,
    roots: Vec<String>,
}

impl RootActivityGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enter_publish(&self, roots: impl IntoIterator<Item = String>) -> PublishRootGuard {
        let mut unique: Vec<String> = roots.into_iter().collect();
        unique.sort();
        unique.dedup();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &unique {
            map.entry(root.clone()).or_default().publishing += 1;
        }
        PublishRootGuard {
            gate: self.clone(),
            roots: unique,
        }
    }

    pub fn enter_scan(&self, roots: impl IntoIterator<Item = String>) -> ScanRootGuard {
        let mut unique: Vec<String> = roots.into_iter().collect();
        unique.sort();
        unique.dedup();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &unique {
            map.entry(root.clone()).or_default().scanning += 1;
        }
        ScanRootGuard {
            gate: self.clone(),
            roots: unique,
        }
    }

    pub fn is_scanning_any(&self, roots: &[String]) -> bool {
        let map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        roots
            .iter()
            .any(|root| map.get(root).is_some_and(|counts| counts.scanning > 0))
    }

    pub fn is_publishing(&self, root_id: &str) -> bool {
        let map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(root_id).is_some_and(|counts| counts.publishing > 0)
    }
}

impl Drop for PublishRootGuard {
    fn drop(&mut self) {
        let mut map = self
            .gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &self.roots {
            if let Some(counts) = map.get_mut(root) {
                counts.publishing = counts.publishing.saturating_sub(1);
                if counts.scanning == 0 && counts.publishing == 0 {
                    map.remove(root);
                }
            }
        }
    }
}

impl Drop for ScanRootGuard {
    fn drop(&mut self) {
        let mut map = self
            .gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for root in &self.roots {
            if let Some(counts) = map.get_mut(root) {
                counts.scanning = counts.scanning.saturating_sub(1);
                if counts.scanning == 0 && counts.publishing == 0 {
                    map.remove(root);
                }
            }
        }
    }
}

/// Folded `(collision_key, exact_prefix)` pairs for every non-empty ancestor
/// directory prefix of `rel` under `root_id` (for example, `"a/b/c.flac"`
/// yields `"a"` and `"a/b"`).
pub(crate) fn ancestor_prefixes(root_id: &str, rel: &str) -> Vec<(CollisionKey, String)> {
    let Some(parent) = std::path::Path::new(rel).parent() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut prefix = String::new();
    for component in parent.components() {
        let std::path::Component::Normal(os_name) = component else {
            continue;
        };
        let Some(part) = os_name.to_str() else {
            break;
        };
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        out.push((collision_key(root_id, &prefix), prefix.clone()));
    }
    out
}

/// Collect every track id, source path, destination path, and created
/// ancestor directory touched by one planned item.
fn push_item_claims(
    item: &PlanItem,
    tracks: &mut Vec<String>,
    sources: &mut Vec<CollisionKey>,
    dests: &mut Vec<CollisionKey>,
    ancestors: &mut Vec<(CollisionKey, String)>,
) {
    tracks.push(item.track_id.clone());
    if let Some(replaced) = &item.replaces
        && let Some(replaced_id) = &replaced.track_id
    {
        tracks.push(replaced_id.clone());
    }
    sources.push(collision_key(&item.source_root, &item.source_rel));
    dests.push(collision_key(&item.dest_root, &item.dest_rel));
    ancestors.extend(ancestor_prefixes(&item.dest_root, &item.dest_rel));
    for sidecar in &item.sidecars {
        sources.push(collision_key(&sidecar.source_root, &sidecar.source_rel));
        dests.push(collision_key(&sidecar.dest_root, &sidecar.dest_rel));
        ancestors.extend(ancestor_prefixes(&sidecar.dest_root, &sidecar.dest_rel));
    }
    for output in &item.outputs {
        dests.push(collision_key(&output.dest_root, &output.dest_rel));
        ancestors.extend(ancestor_prefixes(&output.dest_root, &output.dest_rel));
    }
    for removal in &item.removals {
        dests.push(collision_key(&removal.dest_root, &removal.dest_rel));
    }
}

#[derive(Debug, Default)]
struct InFlightState {
    track_ids: std::collections::HashSet<String>,
    source_paths: std::collections::HashSet<CollisionKey>,
    dest_paths: std::collections::HashSet<CollisionKey>,
    ancestor_casings: HashMap<CollisionKey, HashMap<String, usize>>,
}

/// In-flight publish conflict registry. Prevents concurrent publishes from
/// overlapping on any track id, source path, destination path, or conflicting
/// folded ancestor directory casing while allowing disjoint bundles (and same-
/// casing sibling publishes) to stage and place in parallel. Never held
/// across filesystem I/O or database calls.
#[derive(Debug, Clone, Default)]
pub struct InFlightRegistry {
    inner: Arc<std::sync::Mutex<InFlightState>>,
}

/// RAII guard releasing claimed track ids, paths, and ancestor casings on drop.
pub struct InFlightGuard {
    registry: InFlightRegistry,
    track_ids: Vec<String>,
    source_paths: Vec<CollisionKey>,
    dest_paths: Vec<CollisionKey>,
    ancestor_casings: Vec<(CollisionKey, String)>,
}

impl InFlightRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim `track_ids`, `source_paths`, and `dest_paths` for one publish.
    /// Fails with a collision error if any track id overlaps an active
    /// publish or if any source/destination path overlaps an active publish's
    /// source or destination paths.
    pub fn try_claim(
        &self,
        track_ids: impl IntoIterator<Item = String>,
        source_paths: impl IntoIterator<Item = CollisionKey>,
        dest_paths: impl IntoIterator<Item = CollisionKey>,
    ) -> Result<InFlightGuard, crate::publish::PublishError> {
        self.try_claim_with_ancestors(track_ids, source_paths, dest_paths, [])
    }

    /// Claim `track_ids`, `source_paths`, `dest_paths`, and directory-creating
    /// `ancestor_paths` for one publish. Parallel publishes targeting the same
    /// exact ancestor spelling are allowed; two publishes targeting different
    /// spellings that fold to the same ancestor key conflict.
    pub fn try_claim_with_ancestors(
        &self,
        track_ids: impl IntoIterator<Item = String>,
        source_paths: impl IntoIterator<Item = CollisionKey>,
        dest_paths: impl IntoIterator<Item = CollisionKey>,
        ancestor_paths: impl IntoIterator<Item = (CollisionKey, String)>,
    ) -> Result<InFlightGuard, crate::publish::PublishError> {
        let mut tracks: Vec<String> = track_ids.into_iter().collect();
        tracks.sort();
        tracks.dedup();
        let mut sources: Vec<CollisionKey> = source_paths.into_iter().collect();
        sources.sort();
        sources.dedup();
        let mut dests: Vec<CollisionKey> = dest_paths.into_iter().collect();
        dests.sort();
        dests.dedup();

        let mut claim_ancestors: HashMap<CollisionKey, String> = HashMap::new();
        for (key, spelling) in ancestor_paths {
            if let Some(existing) = claim_ancestors.get(&key) {
                if existing != &spelling {
                    return Err(crate::publish::folder_case(&spelling, existing));
                }
            } else {
                claim_ancestors.insert(key, spelling);
            }
        }
        let ancestors: Vec<(CollisionKey, String)> = claim_ancestors.into_iter().collect();

        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path_conflict = tracks.iter().any(|id| state.track_ids.contains(id))
            || sources
                .iter()
                .any(|key| state.source_paths.contains(key) || state.dest_paths.contains(key))
            || dests
                .iter()
                .any(|key| state.source_paths.contains(key) || state.dest_paths.contains(key));
        if path_conflict {
            return Err(crate::publish::PublishError::Collision(
                "another managed write is already in progress for one of these files".into(),
            ));
        }
        for (key, spelling) in &ancestors {
            if let Some(active) = state.ancestor_casings.get(key)
                && let Some(other) = active.keys().find(|existing| *existing != spelling)
            {
                return Err(crate::publish::folder_case(spelling, other));
            }
        }
        for id in &tracks {
            state.track_ids.insert(id.clone());
        }
        for key in &sources {
            state.source_paths.insert(key.clone());
        }
        for key in &dests {
            state.dest_paths.insert(key.clone());
        }
        for (key, spelling) in &ancestors {
            *state
                .ancestor_casings
                .entry(key.clone())
                .or_default()
                .entry(spelling.clone())
                .or_insert(0) += 1;
        }
        Ok(InFlightGuard {
            registry: self.clone(),
            track_ids: tracks,
            source_paths: sources,
            dest_paths: dests,
            ancestor_casings: ancestors,
        })
    }

    /// Claim every track id, source path, destination path, and created
    /// ancestor directory touched by `items`.
    pub fn try_claim_items(
        &self,
        items: &[PlanItem],
    ) -> Result<InFlightGuard, crate::publish::PublishError> {
        let mut tracks = Vec::new();
        let mut sources = Vec::new();
        let mut dests = Vec::new();
        let mut ancestors = Vec::new();
        for item in items {
            push_item_claims(item, &mut tracks, &mut sources, &mut dests, &mut ancestors);
        }
        self.try_claim_with_ancestors(tracks, sources, dests, ancestors)
    }

    /// Claim every track id, source path, destination path, and created
    /// ancestor directory touched by `bundle`.
    pub fn try_claim_bundle(
        &self,
        bundle: &PlanBundle,
    ) -> Result<InFlightGuard, crate::publish::PublishError> {
        let mut tracks = Vec::new();
        let mut sources = Vec::new();
        let mut dests = Vec::new();
        let mut ancestors = Vec::new();
        for item in &bundle.items {
            push_item_claims(item, &mut tracks, &mut sources, &mut dests, &mut ancestors);
        }
        if let Some(removal) = &bundle.removal {
            for item in &removal.items {
                tracks.push(item.track_id.clone());
                sources.push(collision_key(&item.seal.root_id, &item.seal.relative_path));
                dests.push(collision_key(&item.seal.root_id, &item.seal.relative_path));
            }
            for sidecar in &removal.sidecars {
                sources.push(collision_key(&sidecar.root_id, &sidecar.relative_path));
                dests.push(collision_key(&sidecar.root_id, &sidecar.relative_path));
            }
        }
        if let Some(put_back) = &bundle.put_back {
            for item in &put_back.items {
                if let Some(track_id) = &item.track_id {
                    tracks.push(track_id.clone());
                }
                dests.push(collision_key(&item.root_id, &item.relative_path));
                ancestors.extend(ancestor_prefixes(&item.root_id, &item.relative_path));
            }
        }
        if let Some(added) = &bundle.added {
            dests.push(collision_key(
                &added.file.root_id,
                &added.file.relative_path,
            ));
            ancestors.extend(ancestor_prefixes(
                &added.file.root_id,
                &added.file.relative_path,
            ));
        }
        self.try_claim_with_ancestors(tracks, sources, dests, ancestors)
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = self
            .registry
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for id in &self.track_ids {
            state.track_ids.remove(id);
        }
        for key in &self.source_paths {
            state.source_paths.remove(key);
        }
        for key in &self.dest_paths {
            state.dest_paths.remove(key);
        }
        for (key, spelling) in &self.ancestor_casings {
            if let Some(active) = state.ancestor_casings.get_mut(key) {
                if let Some(count) = active.get_mut(spelling) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        active.remove(spelling);
                    }
                }
                if active.is_empty() {
                    state.ancestor_casings.remove(key);
                }
            }
        }
    }
}

/// Every distinct root id touched by `items`.
pub(crate) fn items_roots(items: &[PlanItem]) -> Vec<String> {
    let mut roots = Vec::new();
    for item in items {
        roots.push(item.source_root.clone());
        roots.push(item.dest_root.clone());
        for sidecar in &item.sidecars {
            roots.push(sidecar.source_root.clone());
            roots.push(sidecar.dest_root.clone());
        }
        for output in &item.outputs {
            roots.push(output.dest_root.clone());
        }
        for removal in &item.removals {
            roots.push(removal.dest_root.clone());
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// Every distinct root id touched by `bundle`.
pub(crate) fn bundle_roots(bundle: &PlanBundle) -> Vec<String> {
    let mut roots = items_roots(&bundle.items);
    if let Some(removal) = &bundle.removal {
        for item in &removal.items {
            roots.push(item.seal.root_id.clone());
        }
        for sidecar in &removal.sidecars {
            roots.push(sidecar.root_id.clone());
        }
    }
    if let Some(put_back) = &bundle.put_back {
        for item in &put_back.items {
            roots.push(item.root_id.clone());
        }
    }
    if let Some(added) = &bundle.added {
        roots.push(added.file.root_id.clone());
    }
    roots.sort();
    roots.dedup();
    roots
}

/// What identification and contributions ask the outside services
/// through: [`Endpoints::live`] in production, scripted ports in a test.
pub struct Endpoints {
    /// What identification asks MusicBrainz and AcoustID through, built
    /// once the bundle's stores, CPU pool and roots exist.
    pub identify: IdentifyFactory,
    /// What contributions ask Discogs and MusicBrainz through.
    pub contributions: ContribProviders,
}

/// Builds identification's provider port from the bundle's parts.
pub type IdentifyFactory =
    Box<dyn FnOnce(ProviderParts) -> Arc<dyn super::identify::providers::IdentifyProviders>>;

impl Endpoints {
    /// The live clients: MusicBrainz on the source the settings name, read
    /// per request, kept in the one provider cache, AcoustID and Discogs
    /// through their shared clients.
    pub fn live(
        providers: &droppedneedle_providers::Providers,
        mb_source: droppedneedle_providers::musicbrainz::LiveSource,
        clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    ) -> Self {
        use droppedneedle_providers::RequestPriority;

        let cached = |priority: RequestPriority| {
            super::identify::sources::CachedMusicBrainz::new(
                &providers.musicbrainz,
                mb_source.clone(),
                providers.cache.clone(),
                priority,
            )
        };
        let musicbrainz = super::identify::sources::Prioritised::new(
            cached(RequestPriority::BackgroundSync),
            cached(RequestPriority::UserInitiated),
        );
        let acoustid = providers.acoustid.clone();
        let mb_client =
            |priority: RequestPriority| providers.musicbrainz.live(mb_source.clone(), priority);
        // Contributions read MusicBrainz on both lanes (the curator's page
        // and the verification worker) and Discogs through the one Discogs
        // client.
        let contributions = ContribProviders {
            discogs: Arc::new(super::contrib::live::LiveDiscogsContrib::new(
                providers.discogs.clone(),
                clock,
            )),
            musicbrainz: Arc::new(super::contrib::live::LiveMusicBrainzContrib::new(
                mb_client(RequestPriority::UserInitiated),
                mb_client(RequestPriority::BackgroundSync),
            )),
        };
        Self {
            identify: Box::new(move |parts| {
                let fingerprints = super::identify::sources::AcoustIdFingerprints::new(
                    acoustid,
                    parts.library,
                    parts.roots,
                    parts.cpu.clone(),
                    parts.store.clone(),
                );
                Arc::new(super::identify::providers::LiveProviders::new(
                    musicbrainz,
                    parts.store,
                    fingerprints,
                    parts.cpu,
                ))
            }),
            contributions,
        }
    }

    /// Identification asks `identify` instead of building its clients.
    pub fn identify_through(
        identify: Arc<dyn super::identify::providers::IdentifyProviders>,
    ) -> IdentifyFactory {
        Box::new(move |_| identify)
    }
}

/// Shared root-directory lookup for the space probe.
pub(crate) type RootDirs = Arc<dyn Fn() -> HashMap<String, PathBuf> + Send + Sync>;

/// What the identify providers are built from, once the bundle's
/// stores, CPU pool, and roots exist.
pub struct ProviderParts {
    store: Arc<SqliteIdentifyStore>,
    cpu: BlockingPool,
    roots: SharedResolver,
    library: Live<TypedLibrary>,
}

/// Every library route, grouped by who may call it.
pub fn routes() -> droppedneedle_kernel::mount::Routes<LibraryServices> {
    super::http::routes::library_routes()
}

/// Startup recovery report.
#[derive(Debug, Clone, Default)]
pub struct LibraryRecovery {
    /// Per-bundle publish recovery actions.
    pub publish_recoveries: Vec<(String, String)>,
}

// ---------------------------------------------------------------------------
// Bundle.
// ---------------------------------------------------------------------------

/// What runs after a scan that changed the library completes.
pub type ScanCompleted = Arc<dyn Fn() + Send + Sync>;

/// What the library calls outside itself, given at construction.
pub struct LibraryPorts {
    /// Genres, lyrics, covers and AcoustID ids Library Management plans
    /// with.
    pub enrichment: Arc<dyn EnrichmentPort>,
    /// Called after each scan run that changed the library completes
    /// (the library image refresh).
    pub scan_completed: ScanCompleted,
    /// The library's write side, shared with the plugin host's library
    /// writes.
    pub core: LibraryCore,
}

/// Session snapshot prepared lock-free outside `PublishCell`'s `RwLock`.
pub(crate) struct PreparedSession {
    pub(crate) session: crate::publish::session::SessionRoots,
    pub(crate) gen_before: u64,
    pub(crate) revs: (u64, i64),
}

/// Outcome of applying a lock-free [`PreparedSession`] under a held
/// `RwLockWriteGuard<PublishCell>`.
pub(crate) enum ApplyPrepared {
    /// Cell already matched `prep.session` (and `applied_revs` was merged).
    Matched,
    /// Cell was refreshed to `prep.session` and `publish_generation` bumped.
    Installed {
        recoveries: Vec<crate::publish::recovery::BundleRecovery>,
        reopened: bool,
    },
    /// `prep` was stale relative to the live registry, `applied_revs`, or
    /// `publish_generation`; the cell was left untouched.
    Stale,
}

/// Exclusive write guard on `PublishCell` after lock-free session preparation
/// and (when needed) reconciliation.
pub(crate) struct OpenedWrite<'a> {
    pub(crate) guard: std::sync::RwLockWriteGuard<'a, PublishCell>,
    pub(crate) registry: RootRegistry,
    pub(crate) recoveries: Vec<crate::publish::recovery::BundleRecovery>,
    pub(crate) reopened: bool,
}

/// The library's write side: the publish cell, the roots it opens over
/// (with the dirty marks and wakeups a change to them sends the scan)
/// and the recycle bins. Built once, before the plugin
/// host, which adds plugin files through it, and handed to
/// [`LibrarySetup::build`], so the library and the host hold one cell.
#[derive(Clone)]
pub struct LibraryCore {
    pub(crate) ids: Arc<dyn IdGenerator>,
    /// Roots and path rules, re-read on every refresh.
    pub(crate) library: Live<TypedLibrary>,
    pub(crate) registry: Arc<SharedResolver>,
    pub(crate) root_dirs: RootDirs,
    pub(crate) dirty: DirtyScopes,
    pub(crate) wakeups: WorkWakeups,
    pub(crate) watcher_sync: WatcherSync,
    pub(crate) root_activity: RootActivityGate,
    pub(crate) in_flight: InFlightRegistry,
    pub(crate) track_retargeter: Arc<dyn TrackRetargeter>,
    /// Shared IO blocking pool with per-root wedged tracking, used by scans,
    /// folder watcher, and lock-free `prepare_session` wedged-root skips.
    pub(crate) io_pool: BlockingPool,
    pub(crate) publish: Arc<std::sync::RwLock<PublishCell>>,
    pub(crate) placement: crate::publish::session::RootPlacement,
    pub(crate) held_bundles: crate::publish::session::HeldBundles,
    pub(crate) bins: super::publish::bin::BinSource,
    /// The roots last left out of a publish session, so each change logs once.
    pub(crate) left_out: Arc<std::sync::Mutex<Vec<String>>>,
    /// Paired `(live_registry_fingerprint, monotonic_epoch)` updated atomically
    /// with `self.registry.update(...)` so `prepare_session` never observes a
    /// split between the live registry and its epoch. Starts at epoch 1;
    /// epoch 0 is reserved strictly for stale caller-supplied registries.
    pub(crate) registry_state: Arc<std::sync::RwLock<(String, u64)>>,
    /// Monotonic generation bumped under `publish.write()` whenever `cell` updates.
    pub(crate) publish_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Wall time: the kernel clock.
    pub(crate) clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    /// The undo copies, in the folder beside the database.
    pub(crate) blobs: super::publish::BlobStore,
    /// The settings revision whose skipped roots were last logged.
    pub(crate) root_problems_at: Arc<std::sync::atomic::AtomicI64>,
}

impl LibraryCore {
    /// Load the roots and open nothing yet: the cell opens on its first
    /// refresh. A commit queues its follow-up work on `queue`; a
    /// configured recycle bin stays clear of `download_trees`; track
    /// continuations and empty-album forgets keep playback events aligned
    /// through `track_retargeter`.
    pub fn build(
        platform: &droppedneedle_kernel::platform::Platform,
        queue: droppedneedle_kernel::jobs::queue::JobQueue,
        download_trees: super::publish::bin::DownloadTrees,
        track_retargeter: Arc<dyn TrackRetargeter>,
    ) -> Result<Self, String> {
        let settings =
            LibrarySettings::new(&platform.settings, platform.config.timezone.as_deref());
        // The roots load before anything can scan or stream: a restart
        // comes back with exactly the roots the settings hold.
        let revision = *settings.library.subscribe().borrow();
        let section = settings
            .library
            .get()
            .map_err(|error| format!("library roots: {error}"))?;
        let (roots, problems) = super::settings::build_registry(&section);
        let root_problems_at = Arc::new(std::sync::atomic::AtomicI64::new(-1));
        super::settings::log_root_problems(&root_problems_at, revision, &problems);
        let initial_fp = roots.fingerprint().to_owned();
        let registry: Arc<SharedResolver> = Arc::new(SharedResolver::new(roots));
        let root_dirs: RootDirs = {
            let registry = registry.clone();
            Arc::new(move || registry.resolver().registry().root_paths())
        };
        let bins = super::publish::bin::BinSource::new(
            platform.db.clone(),
            platform.clock.clone(),
            settings.management.clone(),
            settings.library.clone(),
            download_trees,
        );
        let blobs = super::publish::BlobStore::new(droppedneedle_kernel::db::UndoDir::new(
            platform.config.undo_dir(),
        ));
        let watcher_sync = WatcherSync::new();
        let root_activity = RootActivityGate::new();
        let in_flight = InFlightRegistry::new();
        let dirty = DirtyScopes::new();
        let wakeups = WorkWakeups::from_shared(platform.db.topic_wakeups());
        let io_pool = BlockingPool::new(IO_WORKERS);
        let publish = PublishCell::new(
            platform.db.clone(),
            queue,
            platform.clock.clone(),
            blobs.clone(),
            watcher_sync.clone(),
            dirty.clone(),
            wakeups.clone(),
            track_retargeter.clone(),
        );
        Ok(Self {
            ids: platform.ids.clone(),
            library: settings.library,
            registry,
            root_dirs,
            dirty,
            wakeups,
            watcher_sync,
            root_activity,
            in_flight,
            track_retargeter,
            io_pool,
            placement: publish.placement(),
            publish: Arc::new(std::sync::RwLock::new(publish)),
            held_bundles: crate::publish::session::HeldBundles::new(platform.db.clone()),
            bins,
            left_out: Arc::default(),
            registry_state: Arc::new(std::sync::RwLock::new((initial_fp, 1))),
            publish_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            clock: platform.clock.clone(),
            blobs,
            root_problems_at,
        })
    }

    /// Live post-cleanup folder digest channel to the folder watcher.
    pub fn watcher_sync(&self) -> &WatcherSync {
        &self.watcher_sync
    }

    /// Per-root scan/publish activity tracker.
    pub fn root_activity(&self) -> &RootActivityGate {
        &self.root_activity
    }

    /// In-flight publish conflict registry.
    pub fn in_flight(&self) -> &InFlightRegistry {
        &self.in_flight
    }

    fn log_left_out(&self, ids: &[String]) {
        let mut logged = self
            .left_out
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if logged.as_slice() == ids {
            return;
        }
        if !ids.is_empty() {
            tracing::warn!(
                roots = ids.join(", "),
                "library folders reached through a link into another library folder take no file changes"
            );
        }
        *logged = ids.to_vec();
    }

    /// Return the current live registry epoch when `fingerprint` matches the
    /// live registry, or `0` (strictly below every live epoch `>= 1`) when
    /// `fingerprint` is stale. Read atomically under `registry_state`.
    fn registry_epoch_for(&self, fingerprint: &str) -> u64 {
        let state = self
            .registry_state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.0 == fingerprint { state.1 } else { 0 }
    }

    fn current_registry_epoch(&self) -> u64 {
        self.registry_state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .1
    }

    fn current_registry(&self) -> RootRegistry {
        let _state = self
            .registry_state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.registry.resolver().registry().clone()
    }

    /// Prepare the publish session snapshot completely outside `publish`'s
    /// `RwLock`, skipping any root already isolated as wedged in `io_pool`.
    pub(crate) fn prepare_session(&self, registry: &RootRegistry) -> PreparedSession {
        use std::sync::atomic::Ordering;
        loop {
            let gen_before = self.publish_generation.load(Ordering::Acquire);
            let reg_epoch_before = self.registry_epoch_for(registry.fingerprint());
            let mgmt_rev_before = self.bins.management_revision();

            let resolved = crate::publish::paths::resolve_roots_skipping(registry, &|path| {
                self.io_pool.is_root_wedged(path)
            });
            let left_out = crate::publish::paths::left_out(&resolved);
            self.log_left_out(&left_out);
            let bins = self.bins.current_over(&resolved).map(|choice| choice.roots);

            let mgmt_rev_after = self.bins.management_revision();
            if mgmt_rev_after != mgmt_rev_before {
                continue;
            }
            let reg_epoch_after = self.registry_epoch_for(registry.fingerprint());
            let effective_reg_epoch = if reg_epoch_before == 0 || reg_epoch_after == 0 {
                0
            } else {
                reg_epoch_after
            };
            let session =
                crate::publish::session::SessionRoots::build(registry, resolved, &left_out, bins);
            return PreparedSession {
                session,
                gen_before,
                revs: (effective_reg_epoch, mgmt_rev_before),
            };
        }
    }

    /// Apply a lock-free [`PreparedSession`] under a held `PublishCell` write
    /// guard, rejecting stale snapshots component-wise and never installing a
    /// stale registry (`prep.revs.0 == 0`) over either an open or unopened cell.
    pub(crate) fn apply_prepared_session(
        &self,
        guard: &mut PublishCell,
        prep: &PreparedSession,
    ) -> Result<ApplyPrepared, crate::publish::PublishError> {
        use std::sync::atomic::Ordering;
        let stale_input = prep.revs.0 < self.current_registry_epoch()
            || prep.revs.1 < self.bins.management_revision();
        let stale_applied = guard
            .applied_revs()
            .is_some_and(|applied| applied.0 > prep.revs.0 || applied.1 > prep.revs.1);
        if guard.matches_session(&prep.session) {
            if stale_input || stale_applied {
                return Ok(ApplyPrepared::Stale);
            }
            guard.merge_applied_revs(prep.revs);
            return Ok(ApplyPrepared::Matched);
        }
        if stale_input
            || stale_applied
            || self.publish_generation.load(Ordering::Acquire) != prep.gen_before
        {
            return Ok(ApplyPrepared::Stale);
        }
        let reopened = guard.needs_refresh(&prep.session);
        let recoveries = guard.refresh_to(prep.session.clone(), &self.root_dirs)?;
        guard.merge_applied_revs(prep.revs);
        self.publish_generation.fetch_add(1, Ordering::AcqRel);
        Ok(ApplyPrepared::Installed {
            recoveries,
            reopened,
        })
    }

    /// Acquire a shared read guard on `publish`, computing session roots and
    /// recycle bins lock-free before touching the `RwLock` and briefly
    /// upgrading to a write lock only when `registry` calls for a refresh.
    pub(crate) fn read_open_publish(
        &self,
        registry: &RootRegistry,
    ) -> Result<std::sync::RwLockReadGuard<'_, PublishCell>, crate::publish::PublishError> {
        use std::borrow::Cow;
        let mut target_registry = Cow::Borrowed(registry);
        loop {
            let prep = self.prepare_session(&target_registry);
            {
                let guard = self
                    .publish
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if prep.revs.0 > 0 && guard.matches_session(&prep.session) {
                    return Ok(guard);
                }
            }
            let applied = {
                let mut guard = self
                    .publish
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                self.apply_prepared_session(&mut guard, &prep)?
            };
            if matches!(applied, ApplyPrepared::Stale) {
                if self.current_registry_epoch() > prep.revs.0 {
                    target_registry = Cow::Owned(self.current_registry());
                }
                continue;
            }
            let guard = self
                .publish
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.matches_session(&prep.session) {
                return Ok(guard);
            }
            if self.current_registry_epoch() > prep.revs.0 {
                target_registry = Cow::Owned(self.current_registry());
            }
        }
    }

    /// Non-blocking counterpart to [`Self::read_open_publish`]: checks lock
    /// contention before running lock-free session preparation, and returns
    /// `Ok(None)` when another caller holds the exclusive write lock or
    /// updated the session concurrently.
    pub(crate) fn try_read_open_publish(
        &self,
        registry: &RootRegistry,
    ) -> Result<Option<std::sync::RwLockReadGuard<'_, PublishCell>>, crate::publish::PublishError>
    {
        // Fast contention pre-check: avoid FS/SQLite prep while a writer holds
        // the exclusive lock.
        match self.publish.try_read() {
            Ok(guard) => drop(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => drop(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        }
        let prep = self.prepare_session(registry);
        {
            let guard = match self.publish.try_read() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            };
            if prep.revs.0 > 0 && guard.matches_session(&prep.session) {
                return Ok(Some(guard));
            }
        }
        {
            let mut guard = match self.publish.try_write() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            };
            if matches!(
                self.apply_prepared_session(&mut guard, &prep)?,
                ApplyPrepared::Stale
            ) {
                return Ok(None);
            }
        }
        let guard = match self.publish.try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        };
        if guard.matches_session(&prep.session) {
            Ok(Some(guard))
        } else {
            Ok(None)
        }
    }

    /// Acquire an exclusive write guard on `publish`, preparing session roots
    /// and recycle bins lock-free before acquiring `.write()`.
    pub(crate) fn write_open_publish(
        &self,
        registry: &RootRegistry,
    ) -> Result<OpenedWrite<'_>, crate::publish::PublishError> {
        use std::borrow::Cow;
        let mut target_registry = Cow::Borrowed(registry);
        loop {
            let prep = self.prepare_session(&target_registry);
            let mut guard = self
                .publish
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match self.apply_prepared_session(&mut guard, &prep)? {
                ApplyPrepared::Matched => {
                    return Ok(OpenedWrite {
                        guard,
                        registry: target_registry.into_owned(),
                        recoveries: Vec::new(),
                        reopened: false,
                    });
                }
                ApplyPrepared::Installed {
                    recoveries,
                    reopened,
                } => {
                    return Ok(OpenedWrite {
                        guard,
                        registry: target_registry.into_owned(),
                        recoveries,
                        reopened,
                    });
                }
                ApplyPrepared::Stale => {
                    drop(guard);
                    if self.current_registry_epoch() > prep.revs.0 {
                        target_registry = Cow::Owned(self.current_registry());
                    }
                }
            }
        }
    }

    /// Like [`Self::write_open_publish`], reading `live_registry()` lock-free
    /// and re-checking the saved library/management revisions under `.write()`
    /// so operations that wait out a writer still run against the settings
    /// saved when they get their turn.
    pub(crate) fn write_open_live_publish(
        &self,
    ) -> Result<OpenedWrite<'_>, crate::publish::PublishError> {
        loop {
            let lib_rev = self.library.revision();
            let registry = self.live_registry();
            let prep = self.prepare_session(&registry);
            let mut guard = self
                .publish
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.library.revision() != lib_rev || self.bins.management_revision() != prep.revs.1
            {
                drop(guard);
                continue;
            }
            match self.apply_prepared_session(&mut guard, &prep)? {
                ApplyPrepared::Matched => {
                    return Ok(OpenedWrite {
                        guard,
                        registry,
                        recoveries: Vec::new(),
                        reopened: false,
                    });
                }
                ApplyPrepared::Installed {
                    recoveries,
                    reopened,
                } => {
                    return Ok(OpenedWrite {
                        guard,
                        registry,
                        recoveries,
                        reopened,
                    });
                }
                ApplyPrepared::Stale => {
                    drop(guard);
                }
            }
        }
    }

    /// Re-read the roots from the settings and swap them in when they
    /// changed. Roots that are new or changed get a dirty mark, so the
    /// next scan pass walks them. A settings read that fails keeps the
    /// current registry.
    pub fn refresh_registry(&self) -> RootRegistry {
        loop {
            let rev_before = self.library.revision();
            let current = self.current_registry();
            let revision = *self.library.subscribe().borrow();
            // An unreadable section keeps the current set; `Live::read` logs it
            // once per revision.
            let Some(section) = self.library.read() else {
                return current;
            };
            let (fresh, problems) = super::settings::build_registry(&section);
            super::settings::log_root_problems(&self.root_problems_at, revision, &problems);
            let changed_from = {
                let mut state = self
                    .registry_state
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if self.library.revision() != rev_before {
                    continue;
                }
                let live = self.registry.resolver().registry().clone();
                if fresh.fingerprint() == state.0 {
                    return live;
                }
                self.registry.update(fresh.clone());
                state.0 = fresh.fingerprint().to_owned();
                state.1 = state.1.saturating_add(1);
                live
            };
            let mut marked = false;
            for root in fresh.roots() {
                if changed_from.resolve(&root.id) != Some(root) {
                    self.dirty.mark(&root.id);
                    marked = true;
                }
            }
            if marked {
                self.wakeups.notify("scan");
            }
            return fresh;
        }
    }

    /// Have the scan loop look at album art and lyrics again soon, so art
    /// a publish just wrote shows without waiting for the folder watcher
    /// to notice it and a scan to run. Unchanged albums cost the sweep one
    /// stat per folder.
    pub fn sweep_soon(&self) {
        self.wakeups.notify(super::jobs::SWEEP_WAKEUP);
        self.wakeups.notify(super::loudness::WAKEUP);
        self.wakeups.notify("scan");
    }

    /// Live root registry: re-read from the settings, never cached.
    pub fn live_registry(&self) -> RootRegistry {
        self.refresh_registry()
    }

    /// The policy revision pages are shown and send back as
    /// `expected_policy_revision`: the saved settings' revision of the
    /// roots and rules, as `GET /settings/library` shows it. The
    /// registry's own fingerprint is a different hash, kept internally.
    /// Touches no file.
    pub fn policy_revision(&self) -> Result<String, ServiceError> {
        let settings = self.library_settings()?;
        Ok(crate::policy::stored_revision(&settings))
    }

    /// The live registry, or `None` when the saved roots and rules no
    /// longer carry `expected` as their policy revision (see
    /// [`Self::policy_revision`]) or the registry does not match them.
    pub fn registry_at(&self, expected: &str) -> Result<Option<RootRegistry>, ServiceError> {
        let settings = self.library_settings()?;
        Ok(self.registry_matching(&settings, Some(expected)))
    }

    /// The live registry when it matches `settings` (and, when given,
    /// `expected` is their policy revision), else `None`. Saved settings
    /// that fail validation still carry the revision the page shows.
    pub(crate) fn registry_matching(
        &self,
        settings: &TypedLibrary,
        expected: Option<&str>,
    ) -> Option<RootRegistry> {
        if expected.is_some_and(|expected| crate::policy::stored_revision(settings) != expected) {
            return None;
        }
        let live = self.live_registry();
        (super::settings::registry_from(settings).fingerprint() == live.fingerprint())
            .then_some(live)
    }

    fn library_settings(&self) -> Result<Arc<Plain<TypedLibrary>>, ServiceError> {
        self.library
            .get()
            .map_err(|error| ServiceError::internal(&error))
    }

    /// The shared root registry the stream gateway resolves local reads
    /// against; every refresh swaps the roots in for all its holders.
    pub fn root_source(&self) -> SharedResolver {
        (*self.registry).clone()
    }
}

/// Trusted proxy and stated public-address config for building MusicBrainz
/// contribution callback URLs without trusting caller-controlled headers.
#[derive(Clone)]
pub struct ContribOrigin {
    /// Proxies whose `X-Forwarded-Host` and `X-Forwarded-Proto` headers are trusted.
    pub trusted_proxies: droppedneedle_kernel::config::TrustedProxies,
    /// Admin-stated public addresses for upgrading TLS-terminating proxies.
    pub stated: droppedneedle_auth::session::stated::StatedAddresses,
}

/// Everything `create_app` needs to mount the library engine, built once.
#[derive(Clone)]
pub struct LibrarySetup {
    /// Id generator for jobs, runs, and preview tokens.
    pub ids: Arc<dyn IdGenerator>,
    /// Live handles on the settings the library reads: roots, schedule
    /// and watcher are read every tick.
    pub settings: LibrarySettings,
    /// Root registry the scan checkpoints and the stream gateway read;
    /// refreshed from the settings on every tick.
    pub registry: Arc<SharedResolver>,
    /// The application database: the library's services read and write
    /// through it.
    pub db: droppedneedle_kernel::db::Db,
    /// Scan store.
    pub scan_store: Arc<SqliteScanStore>,
    /// Scan coordinator over the wired seams.
    pub coordinator: Arc<ScanCoordinator>,
    /// Dirty scope marks (Hook B).
    pub dirty: DirtyScopes,
    /// Work wakeups shared by the supervisor and the watcher.
    pub wakeups: WorkWakeups,
    /// Durable identify state: queue, identities, reviews, pins,
    /// aliases, and the catalog-backed album facts.
    pub identify_store: Arc<SqliteIdentifyStore>,
    /// Identify service.
    pub identify: Arc<IdentifyService>,
    /// Contribution service.
    pub contrib: Arc<ContributionService>,
    /// Origin config for MusicBrainz contribution callbacks.
    pub contrib_origin: ContribOrigin,
    /// Contribution verification worker.
    pub contrib_worker: Arc<VerificationWorker>,
    /// Publish cell (empty until a usable root exists).
    pub publish: Arc<std::sync::RwLock<PublishCell>>,
    /// Placement modes of the open publish session, readable without the
    /// cell.
    pub placement: crate::publish::session::RootPlacement,
    /// Unsettled publish bundles, read from the journal; their tracks
    /// take no new managed writes until a pass settles them.
    pub held_bundles: crate::publish::session::HeldBundles,
    /// Hidden files no journal row names, from the pass after startup.
    pub leftover_files: crate::publish::session::LeftoverFiles,
    /// Shared root-directory lookup.
    pub root_dirs: RootDirs,
    /// The jobs table: a removed album's clean-up is queued here in the
    /// removal's own commit, and a management run's media-server rescans
    /// in the run's last.
    pub jobs: droppedneedle_kernel::jobs::queue::JobQueue,
    /// The recycle bins removals, upgrades and replaced files go to.
    pub bins: super::publish::bin::BinSource,
    /// Wall time: the kernel clock, which recycle-bin expiry reads.
    pub clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    /// Library Management's settings service. The settings page uses this
    /// one too, so an activation dry run and a page save never save over
    /// each other.
    pub management_settings: Arc<LibraryManagementService>,
    /// Genres, lyrics and covers Library Management plans with (the
    /// artwork cache lives with the catalog).
    pub enrichment: Arc<dyn EnrichmentPort>,
    /// The write side the fields above share, which the plugin host holds
    /// too.
    pub core: LibraryCore,
    /// Scan requests, history and controls, and the scan loop's turns.
    pub scans: Scans,
    /// The activity feed.
    pub activity: Activity,
    /// Identification requests and reviews, and the identify loop's turns.
    pub identification: Identification,
    /// Previews, apply, undo, the other managed writes and publish
    /// upkeep.
    pub publishing: Publishing,
    /// Finished downloads brought into the library.
    pub imports: Imports,
    /// Each track's measured loudness, and the loop's passes.
    pub loudness: Loudness,
    /// Each track's sound, the loop's passes and its status.
    pub sound: SoundAnalysis,
    /// Consecutive recovery-wait deferrals per management job id, for
    /// bounded exponential backoff when publish recovery holds an album.
    pub(crate) recovery_defers: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl LibrarySetup {
    /// Build the bundle. Identification and contributions ask through
    /// `endpoints` ([`Endpoints::live`] in production); identification
    /// keeps the release documents it fetches, and AcoustID runs only for
    /// albums whose tags are weak, with the key read from the settings per
    /// job. The publisher and its journal readers still open their own
    /// connections on the platform database's file. What the library calls
    /// outside itself comes in `ports`.
    pub fn build(
        platform: &droppedneedle_kernel::platform::Platform,
        providers: Arc<droppedneedle_providers::Providers>,
        mb_source: droppedneedle_providers::musicbrainz::LiveSource,
        queue: droppedneedle_kernel::jobs::queue::JobQueue,
        endpoints: Endpoints,
        ports: LibraryPorts,
    ) -> Result<Self, String> {
        use droppedneedle_providers::RequestPriority;

        // Downloads being imported look releases up through their own
        // clients on the same limiter and source setting, kept in the one
        // provider cache. Imports are background work; a person waiting (a
        // drop matched by hand) goes ahead of it at the limiter.
        let cached = |priority: RequestPriority| {
            super::identify::sources::CachedMusicBrainz::new(
                &providers.musicbrainz,
                mb_source.clone(),
                providers.cache.clone(),
                priority,
            )
        };
        let imports: super::identify::sources::Prioritised<
            Arc<dyn super::identify::sources::ReleaseSource>,
        > = super::identify::sources::Prioritised::new(
            Arc::new(cached(RequestPriority::BackgroundSync)),
            Arc::new(cached(RequestPriority::UserInitiated)),
        );
        let import_acoustid = providers.acoustid.clone();
        Self::assemble(
            platform,
            endpoints.identify,
            endpoints.contributions,
            queue,
            ports,
            imports,
            import_acoustid,
        )
    }

    fn assemble(
        platform: &droppedneedle_kernel::platform::Platform,
        make_providers: IdentifyFactory,
        contrib_providers: ContribProviders,
        queue: droppedneedle_kernel::jobs::queue::JobQueue,
        ports: LibraryPorts,
        releases: super::identify::sources::Prioritised<
            Arc<dyn super::identify::sources::ReleaseSource>,
        >,
        import_acoustid: droppedneedle_providers::acoustid::AcoustIdClient,
    ) -> Result<Self, String> {
        let db = &platform.db;
        let settings =
            LibrarySettings::new(&platform.settings, platform.config.timezone.as_deref());
        let LibraryPorts {
            enrichment,
            scan_completed,
            core,
        } = ports;
        let scan_store = Arc::new(SqliteScanStore::retargeting(
            db.clone(),
            platform.clock.clone(),
            core.track_retargeter.clone(),
        ));
        let registry = core.registry.clone();
        let root_dirs = core.root_dirs.clone();
        let identify_store = Arc::new(SqliteIdentifyStore::retargeting(
            db.clone(),
            platform.clock.clone(),
            core.track_retargeter.clone(),
        ));
        // Walks, watcher snapshots and tag reads share the one IO pool (and
        // its per-root wedged tracker) built on `LibraryCore`; Chromaprint and
        // release matching stay on a separate CPU pool.
        let io = core.io_pool.clone();
        let cpu = BlockingPool::new(cpu_workers());
        let wakeups = core.wakeups.clone();
        let scan_changed = wakeups.clone();
        let coordinator = Arc::new(ScanCoordinator::new_gated(
            scan_store.clone(),
            io.clone(),
            Arc::new(LoftyTagReader),
            registry.clone(),
            platform.clock.clone(),
            ScanEventPublisher::new(Arc::new(move |event| {
                tracing::debug!(
                    run_id = event.run_id,
                    event = event.event,
                    "library scan event"
                );
                if event.state == crate::scan::models::ScanState::Completed
                    && event.event == "scan.transition"
                    && event.changed
                {
                    scan_changed.notify(super::loudness::WAKEUP);
                    scan_completed();
                }
            })),
            wakeups.clone(),
            core.root_activity.clone(),
        ));
        let providers = make_providers(ProviderParts {
            store: identify_store.clone(),
            cpu: cpu.clone(),
            roots: (*registry).clone(),
            library: settings.library.clone(),
        });
        let identify = Arc::new(IdentifyService::new(IdentifyDeps {
            store: identify_store.clone(),
            providers,
            preferences: settings.editions.clone(),
        }));
        let jobs = queue.clone();
        let (contrib, contrib_worker) = super::contrib::assemble(
            db,
            queue,
            contrib_providers,
            Arc::new(super::contrib::live::IdentifyFollowUp::new(
                identify_store.clone(),
            )),
            platform.clock.clone(),
        );
        let fingerprints: Arc<dyn super::identify::sources::FingerprintSource> =
            Arc::new(super::identify::sources::AcoustIdFingerprints::new(
                import_acoustid,
                settings.library.clone(),
                (*registry).clone(),
                cpu,
                identify_store.clone(),
            ));
        let scans = Scans {
            coordinator: coordinator.clone(),
            scan_store: scan_store.clone(),
            core: core.clone(),
            settings: settings.clone(),
            pool: io,
            watcher_state: Arc::new(std::sync::Mutex::new(WatcherState::new())),
        };
        let activity = Activity {
            coordinator: coordinator.clone(),
            scan_store: scan_store.clone(),
            clock: platform.clock.clone(),
        };
        let identification = Identification {
            db: db.clone(),
            identify_store: identify_store.clone(),
            identify: identify.clone(),
            settings: settings.clone(),
            clock: platform.clock.clone(),
        };
        let publishing = Publishing {
            db: db.clone(),
            core: core.clone(),
            identify_store: identify_store.clone(),
            scan_store: scan_store.clone(),
            settings: settings.clone(),
            previews: Arc::new(std::sync::Mutex::new(HashMap::new())),
            expiry: Arc::default(),
            jobs: jobs.clone(),
        };
        let imports = Imports {
            db: db.clone(),
            core: core.clone(),
            identify_store: identify_store.clone(),
            settings: settings.clone(),
            releases,
            fingerprints,
            enrichment: enrichment.clone(),
        };
        let loudness = Loudness::new(
            db.clone(),
            core.clone(),
            coordinator.clone(),
            platform.clock.clone(),
        );
        let sound = SoundAnalysis::new(
            db.clone(),
            core.clone(),
            coordinator.clone(),
            loudness.clone(),
            settings.sound.clone(),
            platform.clock.clone(),
        );
        Ok(Self {
            ids: platform.ids.clone(),
            management_settings: Arc::new(LibraryManagementService::with_library(
                platform.settings.clone(),
                db.clone(),
                platform.clock.clone(),
            )),
            settings,
            registry,
            db: db.clone(),
            scan_store,
            coordinator,
            dirty: core.dirty.clone(),
            wakeups,
            identify_store,
            identify,
            contrib,
            contrib_origin: ContribOrigin {
                trusted_proxies: platform.config.trusted_proxies.clone(),
                stated: droppedneedle_auth::session::stated::StatedAddresses::new(
                    platform.settings.live(),
                ),
            },
            contrib_worker,
            publish: core.publish.clone(),
            placement: core.placement.clone(),
            held_bundles: core.held_bundles.clone(),
            leftover_files: crate::publish::session::LeftoverFiles::new(
                db.clone(),
                platform.clock.clone(),
            ),
            root_dirs,
            jobs,
            bins: core.bins.clone(),
            clock: platform.clock.clone(),
            enrichment,
            core,
            scans,
            activity,
            identification,
            publishing,
            imports,
            loudness,
            sound,
            recovery_defers: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }
}

/// The library's services, built once over the setup. This is the library
/// router's state: a handler takes the service it calls as its state.
#[derive(Clone)]
pub struct LibraryServices {
    /// What the services are built over, for the loops and the acquire
    /// ports. No route takes it.
    pub setup: LibrarySetup,
    pub scans: Scans,
    pub activity: Activity,
    pub identification: Identification,
    pub publishing: Publishing,
    pub operations: Operations,
    pub repairs: Repairs,
    pub corrections: Corrections,
    pub reconcile: Reconcile,
    pub duplicates: Duplicates,
    pub management: Management,
    pub mutations: Mutations,
    pub contrib: Arc<ContributionService>,
    pub contrib_origin: ContribOrigin,
    pub loudness: Loudness,
    pub sound: SoundAnalysis,
}

impl LibraryServices {
    /// Build every service once over `setup`.
    pub fn build(setup: &LibrarySetup) -> Self {
        let operations = operations(setup);
        Self {
            repairs: Repairs::new(
                setup.db.clone(),
                setup.ids.clone(),
                setup.wakeups.clone(),
                setup.clock.clone(),
            ),
            corrections: Corrections::new(
                setup.db.clone(),
                setup.settings.clone(),
                setup.clock.clone(),
            ),
            reconcile: Reconcile::new(setup.db.clone(), setup.clock.clone()),
            duplicates: Duplicates::new(setup.db.clone()),
            management: Management::new(setup),
            mutations: Mutations::new(setup),
            contrib: setup.contrib.clone(),
            contrib_origin: setup.contrib_origin.clone(),
            loudness: setup.loudness.clone(),
            sound: setup.sound.clone(),
            scans: setup.scans.clone(),
            activity: setup.activity.clone(),
            identification: setup.identification.clone(),
            publishing: setup.publishing.clone(),
            operations,
            setup: setup.clone(),
        }
    }

    /// Startup recovery: publish reconcile (resume-or-compensate, never
    /// half-apply) plus identify job requeue. Scan recovery runs in the
    /// supervisor preamble. Re-running after a clean shutdown is a no-op.
    /// Never fails boot: a publish journal that cannot be reconciled is
    /// logged and left for an administrator, and managed writes stay
    /// closed until it clears.
    pub async fn run_recovery(&self) -> LibraryRecovery {
        let recoveries = self.publishing.recover().await;
        self.identification.recover().await;
        LibraryRecovery {
            publish_recoveries: recoveries,
        }
    }

    /// A repairs worker that has followed nothing up yet. The repairs loop
    /// builds one at start and keeps it.
    pub fn repair_worker(&self) -> RepairWorker {
        let setup = &self.setup;
        RepairWorker::new(
            &self.repairs,
            setup.identify_store.clone(),
            setup.identify.clone(),
            setup.coordinator.clone(),
            setup.settings.library.clone(),
        )
    }

    /// Start the library background loops on `supervisor`. Called after
    /// startup recovery, from inside the runtime.
    pub fn start_loops(
        &self,
        supervisor: &droppedneedle_kernel::jobs::Supervisor,
    ) -> Result<(), droppedneedle_kernel::jobs::AlreadyRunning> {
        super::loops::start_loops(self, supervisor)
    }

    /// Start the identify loop alone on `supervisor`, as [`start_loops`]
    /// starts it. From inside the runtime.
    ///
    /// [`start_loops`]: Self::start_loops
    pub fn start_identification(
        &self,
        supervisor: &droppedneedle_kernel::jobs::Supervisor,
    ) -> Result<(), droppedneedle_kernel::jobs::AlreadyRunning> {
        super::loops::start_identification(self, supervisor)
    }
}

/// The operations service over the setup's identify store and service.
pub(crate) fn operations(setup: &LibrarySetup) -> Operations {
    Operations::new(
        setup.db.clone(),
        setup.identify_store.clone(),
        setup.identify.clone(),
        setup.ids.clone(),
        &setup.settings,
        setup.wakeups.clone(),
        setup.clock.clone(),
    )
}

/// Each service is a sub-state of [`LibraryServices`], so a handler takes
/// `State<Service>` for the one it calls.
macro_rules! substate {
    ($($field:ident: $service:ty),* $(,)?) => {
        $(impl FromRef<LibraryServices> for $service {
            fn from_ref(services: &LibraryServices) -> Self {
                services.$field.clone()
            }
        })*
    };
}

substate!(
    scans: Scans,
    activity: Activity,
    identification: Identification,
    publishing: Publishing,
    operations: Operations,
    repairs: Repairs,
    corrections: Corrections,
    reconcile: Reconcile,
    duplicates: Duplicates,
    management: Management,
    mutations: Mutations,
    contrib: Arc<ContributionService>,
    contrib_origin: ContribOrigin,
    loudness: Loudness,
    sound: SoundAnalysis,
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::ReleaseIdentity;
    use crate::publish::planner::{FileFingerprint, PlanKind, Removal, RemoveItem, RemoveSeal};
    use crate::publish::{PublishError, TagUpdates};
    use crate::tags::AudioFormat;

    fn sample_item(track_id: &str, source_rel: &str, dest_rel: &str) -> PlanItem {
        PlanItem {
            track_id: track_id.to_owned(),
            source_root: "music".to_owned(),
            source_rel: source_rel.to_owned(),
            dest_root: "music".to_owned(),
            dest_rel: dest_rel.to_owned(),
            kind: PlanKind::Move,
            fingerprint: FileFingerprint {
                size: 10,
                sha256: "abc".to_owned(),
                stat: None,
            },
            identity: ReleaseIdentity {
                release_group_mbid: String::new(),
                release_mbid: String::new(),
                recording_mbid: String::new(),
                release_track_mbid: String::new(),
                album_identity_revision: 0,
                mapping_revision: 0,
            },
            override_revision: 0,
            capabilities: Vec::new(),
            format: AudioFormat::Flac,
            managed_updates: TagUpdates::new(),
            sidecars: Vec::new(),
            staged_bytes_estimate: 0,
            adopt: None,
            replaces: None,
            outputs: Vec::new(),
            removals: Vec::new(),
            sealed: None,
            source_stat_revision: None,
            normalize_tags: false,
            raw_header_restore: None,
        }
    }

    fn sample_bundle(items: Vec<PlanItem>, removal: Option<Removal>) -> PlanBundle {
        PlanBundle {
            id: "bundle-1".to_owned(),
            items,
            profile_revision: 1,
            naming_revision: 1,
            policy_revision: 1,
            put_back: None,
            added: None,
            removal,
            from_match: false,
            commit_as_undone: false,
        }
    }

    #[test]
    fn in_flight_ancestor_casings_allow_same_casing_and_reject_conflicting_across_all_claim_paths()
    {
        let registry = InFlightRegistry::new();

        // 1. Same exact ancestor casing runs in parallel across `try_claim_with_ancestors`
        //    and `try_claim_items`.
        let g1 = registry
            .try_claim_with_ancestors(
                ["t-1".to_owned()],
                [],
                [collision_key("music", "beabadoobee/Album A/01.flac")],
                ancestor_prefixes("music", "beabadoobee/Album A/01.flac"),
            )
            .expect("first claim succeeds");
        let item_same = sample_item("t-2", "incoming/02.flac", "beabadoobee/Album B/02.flac");
        let g2 = registry
            .try_claim_items(&[item_same])
            .expect("same casing sibling claim runs in parallel");

        // 2. Conflicting casing via `try_claim_with_ancestors` or `try_claim_bundle` is rejected
        //    with the full conflicting folder prefixes.
        let conflict_import = registry.try_claim_with_ancestors(
            ["t-3".to_owned()],
            [],
            [collision_key("music", "Beabadoobee/Album C/01.flac")],
            ancestor_prefixes("music", "Beabadoobee/Album C/01.flac"),
        );
        match conflict_import {
            Err(PublishError::Collision(detail)) => assert_eq!(
                detail.folder_case.as_deref(),
                Some(&crate::publish::FolderCase {
                    wanted: "Beabadoobee".to_owned(),
                    existing: "beabadoobee".to_owned(),
                })
            ),
            _ => panic!("expected conflicting casing collision"),
        }

        let bundle_conflict = sample_bundle(
            vec![sample_item(
                "t-4",
                "incoming/04.flac",
                "Beabadoobee/Album D/01.flac",
            )],
            None,
        );
        match registry.try_claim_bundle(&bundle_conflict) {
            Err(PublishError::Collision(detail)) => assert_eq!(
                detail.folder_case.as_deref(),
                Some(&crate::publish::FolderCase {
                    wanted: "Beabadoobee".to_owned(),
                    existing: "beabadoobee".to_owned(),
                })
            ),
            _ => panic!("expected conflicting casing collision"),
        }

        // 3. Releasing one of two same-casing guards still blocks conflicting casing until both drop.
        drop(g1);
        match registry.try_claim_bundle(&bundle_conflict) {
            Err(PublishError::Collision(detail)) => assert_eq!(
                detail.folder_case.as_deref(),
                Some(&crate::publish::FolderCase {
                    wanted: "Beabadoobee".to_owned(),
                    existing: "beabadoobee".to_owned(),
                })
            ),
            _ => panic!("expected conflicting casing collision"),
        }
        drop(g2);
        let g3 = registry
            .try_claim_bundle(&bundle_conflict)
            .expect("conflicting casing succeeds once prior guards drop");
        drop(g3);

        // 4. Conflicting casings inside a single claim fail immediately,
        //    naming both full folder prefixes.
        let mut self_conflict = ancestor_prefixes("music", "beabadoobee/A/01.flac");
        self_conflict.extend(ancestor_prefixes("music", "beabadoobee/a/02.flac"));
        match registry.try_claim_with_ancestors(
            ["t-5".to_owned()],
            [],
            [
                collision_key("music", "beabadoobee/A/01.flac"),
                collision_key("music", "beabadoobee/a/02.flac"),
            ],
            self_conflict,
        ) {
            Err(PublishError::Collision(detail)) => assert_eq!(
                detail.folder_case.as_deref(),
                Some(&crate::publish::FolderCase {
                    wanted: "beabadoobee/a".to_owned(),
                    existing: "beabadoobee/A".to_owned(),
                })
            ),
            _ => panic!("expected conflicting casing collision"),
        }

        // 5. Removals never claim ancestor casings, so removing pre-existing twin folders works.
        let removal = Removal {
            reason_code: "REMOVED".to_owned(),
            actor: None,
            items: vec![
                RemoveItem {
                    track_id: "t-rem-1".to_owned(),
                    seal: RemoveSeal {
                        root_id: "music".to_owned(),
                        relative_path: "beabadoobee/Old/01.flac".to_owned(),
                        stat_revision: "1:1".to_owned(),
                        album_id: "album-1".to_owned(),
                        album_revision: None,
                        album_release_group_mbid: None,
                        album_release_mbid: None,
                        mapping_revision: None,
                        recording_mbid: None,
                        release_track_mbid: None,
                    },
                    file: None,
                },
                RemoveItem {
                    track_id: "t-rem-2".to_owned(),
                    seal: RemoveSeal {
                        root_id: "music".to_owned(),
                        relative_path: "Beabadoobee/Old/02.flac".to_owned(),
                        stat_revision: "1:2".to_owned(),
                        album_id: "album-1".to_owned(),
                        album_revision: None,
                        album_release_group_mbid: None,
                        album_release_mbid: None,
                        mapping_revision: None,
                        recording_mbid: None,
                        release_track_mbid: None,
                    },
                    file: None,
                },
            ],
            sidecars: Vec::new(),
            undo: None,
            album_removed: None,
            guard: None,
        };
        let removal_bundle = sample_bundle(Vec::new(), Some(removal));
        let _g_rem = registry
            .try_claim_bundle(&removal_bundle)
            .expect("removal of twin-cased folders must not self-conflict");
    }
}
