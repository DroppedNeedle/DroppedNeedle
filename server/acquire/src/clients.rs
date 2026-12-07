//! The acquisition clients, built from the saved settings: the slskd
//! repository, the Usenet queue (SABnzbd or NZBGet), the indexers and
//! Deemix, as download sources for the worker and as inputs for the health
//! probes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::deemix::client::{DeemixClient, DeemixError};
use crate::deemix::source::{DeemixParts, DeemixSource};
use crate::downloads::journal::Journal;
use crate::downloads::sources::DownloadSource;
use crate::downloads::worker::SourceSet;
use crate::probes::{DeemixInputs, ProbeInputs};
use crate::slskd::{DownloadPolicy as SlskdPolicy, ReqwestSlskdHttp, SlskdClient, SlskdRepository};
use crate::sources::{SlskdSource, UsenetSource};
use crate::target::Targets;
use crate::usenet::newznab::{NewznabIndexer, NewznabIndexerEntry};
use crate::usenet::nzbget::{NzbgetClient, NzbgetQueue};
use crate::usenet::policy::UsenetPolicy;
use crate::usenet::prowlarr::{ProwlarrClient, ProwlarrIndexer};
use crate::usenet::queue::{UsenetClients, UsenetQueue};
use crate::usenet::sabnzbd::{SabnzbdClient, SabnzbdQueue};
use crate::wiring::{ClientLives, DeemixWiring, usenet_indexers};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::secret_sections::{
    DownloadClients, NewznabIndexer as ConfigIndexer, ProwlarrConnection, SlskdConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    DeemixConnection, DownloadPolicy, UsenetBackendSetting,
};
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_providers::newznab::NewznabIndexers;
use tokio::sync::watch;

/// The settings one client set is built from.
pub(crate) struct ClientSettings {
    pub(crate) slskd: SlskdConnection,
    pub(crate) sabnzbd: DownloadClients,
    pub(crate) indexers: Vec<ConfigIndexer>,
    pub(crate) prowlarr: ProwlarrConnection,
    /// `None` when the download policy does not read.
    pub(crate) policy: Option<DownloadPolicy>,
    /// Stored revision of `DownloadPolicy`, when readable.
    pub(crate) policy_revision: Option<i64>,
    pub(crate) backend: UsenetBackendSetting,
    /// Library root folders (the mount probe compares filesystems).
    pub(crate) library_roots: Vec<PathBuf>,
    /// The Deemix connection; a section that does not read is Deemix off.
    pub(crate) deemix: DeemixConnection,
}

/// How long one Deemix call from a download may take. A queue read is
/// at most 32 MB.
const DEEMIX_TIMEOUT: Duration = Duration::from_secs(30);

/// One built set of clients for the current settings.
pub struct ClientSet {
    /// Download sources for the worker.
    pub sources: SourceSet,
    /// Health probe inputs.
    pub probe_inputs: Arc<ProbeInputs>,
}

/// A built client set and the change notices of the sections it was
/// built from.
struct Built {
    notices: Vec<watch::Receiver<i64>>,
    set: Arc<ClientSet>,
}

/// Acquisition clients over the live settings. The set is rebuilt only
/// after a section it was built from changes, so per-client caches survive
/// between uses while a saved setting takes effect on the next use.
pub struct LiveClients {
    /// The factory's client that follows no redirect, for SABnzbd's client
    /// to fetch an NZB straight from a Prowlarr or plugin release's link,
    /// which checks each hop itself.
    no_redirect: reqwest::Client,
    /// The factory's client that follows a redirect only on the same host,
    /// for slskd, SABnzbd, Prowlarr and NZBGet: their key or sign-in rides
    /// in a header or the query, which a redirect elsewhere would carry to
    /// another address.
    same_host: reqwest::Client,
    /// The factory's client that follows no redirect and resolves only
    /// public addresses, for an NZB link once a hop has come from the
    /// internet.
    public_no_redirect: reqwest::Client,
    /// Newznab indexers, called through the providers' executor.
    newznab: NewznabIndexers,
    pub(crate) settings: ClientLives,
    slskd_downloads: PathBuf,
    journal: Arc<Journal>,
    built: Mutex<Option<Built>>,
    /// Plugin sources and usenet-targeting plugin indexers join the
    /// pipeline through the host.
    plugins: Arc<PluginHost>,
    targets: Arc<Targets>,
    /// The Deemix session and what every Deezer source is given, kept
    /// across rebuilds.
    deemix: DeemixWiring,
}

impl LiveClients {
    /// Clients over the live sections. `slskd_downloads` is the slskd
    /// downloads mount (`SLSKD_DOWNLOADS_PATH`); `newznab` hands out the
    /// indexers' clients; `no_redirect` follows no redirect, `same_host`
    /// only one on the same host, and `public_no_redirect` no redirect and
    /// only a public address. `deemix` holds the one Deemix session every
    /// Deezer source shares.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        no_redirect: reqwest::Client,
        same_host: reqwest::Client,
        public_no_redirect: reqwest::Client,
        newznab: NewznabIndexers,
        settings: ClientLives,
        slskd_downloads: PathBuf,
        journal: Arc<Journal>,
        targets: Arc<Targets>,
        plugins: Arc<PluginHost>,
        deemix: DeemixWiring,
    ) -> Self {
        Self {
            no_redirect,
            same_host,
            public_no_redirect,
            newznab,
            settings,
            slskd_downloads,
            journal,
            built: Mutex::new(None),
            plugins,
            targets,
            deemix,
        }
    }

    /// What each task fetches, shared by every source.
    pub fn targets(&self) -> &Arc<Targets> {
        &self.targets
    }

    /// The built-in sources for the current settings plus one source per
    /// enabled plugin download client.
    pub fn sources_with_plugins(
        &self,
        policy: &DownloadPolicy,
    ) -> crate::downloads::worker::SourceSet {
        let built = self.current().sources.clone();
        let keys = self.plugins.download_source_keys();
        if keys.is_empty() {
            return built;
        }
        let mut usenet = UsenetPolicy::from_saved(policy);
        usenet.policy_revision = Some(self.settings.policy_revision());
        let release_policy = crate::plugin_source::ReleasePolicy {
            usenet,
            ignored_terms: policy.ignored_terms.clone(),
            required_terms: policy.required_terms.clone(),
            auto_accept: policy.preflight_score_auto_accept,
            manual_min: policy.preflight_score_manual_min,
        };
        let mut sources: Vec<Arc<dyn DownloadSource>> = built.iter().cloned().collect();
        for key in keys {
            sources.push(Arc::new(crate::plugin_source::PluginDownloadSource::new(
                Arc::clone(&self.plugins),
                key,
                self.journal.clone(),
                release_policy.clone(),
                self.targets.clone(),
            )));
        }
        Arc::new(sources)
    }

    /// The client set for the current settings.
    pub fn current(&self) -> Arc<ClientSet> {
        self.deemix.checks.after_saves();
        let mut built = match self.built.lock() {
            Ok(built) => built,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(built) = built.as_ref()
            && !built
                .notices
                .iter()
                .any(|notice| notice.has_changed().unwrap_or(false))
        {
            return built.set.clone();
        }
        // Subscribed before the read, so a change that lands during the
        // build is seen on the next use.
        let notices = self.settings.subscribe();
        let set = Arc::new(self.build(&self.settings.read()));
        *built = Some(Built {
            notices,
            set: set.clone(),
        });
        set
    }

    fn build(&self, settings: &ClientSettings) -> ClientSet {
        // The probes still see the saved clients while the download policy
        // does not read; nothing searches or downloads.
        let readable = settings.policy.is_some();
        let mut usenet_policy =
            UsenetPolicy::from_saved(&settings.policy.clone().unwrap_or_default());
        usenet_policy.policy_revision = settings.policy_revision;
        // Without a readable policy nothing searches; the repository then
        // only answers the probes.
        let mut slskd_policy = settings
            .policy
            .as_ref()
            .map(SlskdPolicy::from_saved)
            .unwrap_or_default();
        slskd_policy.policy_revision = settings.policy_revision;
        let slskd_repo = slskd_repository(
            &self.same_host,
            &settings.slskd,
            &self.slskd_downloads,
            slskd_policy,
            self.journal.db().clock().clone(),
        );
        let sab_queue = sabnzbd_queue(
            &self.same_host,
            &self.no_redirect,
            &self.public_no_redirect,
            &settings.sabnzbd,
            &usenet_policy,
        );
        let newznab = Arc::new(newznab_indexer(&self.newznab, &settings.indexers));
        let prowlarr = Arc::new(prowlarr_indexer(&self.same_host, &settings.prowlarr));
        let mut sources: Vec<Arc<dyn DownloadSource>> = Vec::new();
        if let Some(repo) = slskd_repo.clone()
            && readable
            && settings.slskd.enabled
        {
            sources.push(Arc::new(SlskdSource::new(
                repo,
                self.journal.clone(),
                self.targets.clone(),
            )));
        }
        let nzbget_queue = nzbget_queue(
            &self.same_host,
            &self.no_redirect,
            &self.public_no_redirect,
            &settings.sabnzbd,
            &usenet_policy,
        );
        // New jobs go to SABnzbd when it is configured and turned on, else
        // to NZBGet when it is. The other client stays reachable while it
        // is set up, so a job it took is followed to the end.
        let clients = &settings.sabnzbd;
        let sab = sab_queue.clone().map(UsenetQueue::Sabnzbd);
        let nzbget = nzbget_queue.clone().map(UsenetQueue::Nzbget);
        let usenet = if let Some(adds) = sab.clone().filter(|_| clients.sabnzbd.enabled) {
            Some((
                UsenetClients::new(adds, nzbget),
                clients.sabnzbd.category.clone(),
            ))
        } else {
            nzbget.filter(|_| clients.nzbget.enabled).map(|adds| {
                (
                    UsenetClients::new(adds, sab),
                    clients.nzbget.category.clone(),
                )
            })
        };
        if let Some((queues, category)) = usenet
            && readable
        {
            sources.push(Arc::new(UsenetSource::new(
                queues,
                usenet_indexers(settings.backend, &newznab, &prowlarr, &self.plugins),
                usenet_policy,
                self.journal.clone(),
                Some(category),
                self.targets.clone(),
            )));
        }
        if readable && settings.deemix.enabled && !settings.deemix.url.is_empty() {
            match self.deemix_source(&settings.deemix) {
                Ok(source) => sources.push(Arc::new(source)),
                Err(error) => {
                    tracing::warn!(%error, "the Deemix address is not usable; Deezer is not a download source");
                }
            }
        }
        let probe_inputs = Arc::new(ProbeInputs {
            slskd: slskd_repo,
            slskd_enabled: settings.slskd.enabled,
            slskd_mount_base: self.slskd_downloads.clone(),
            slskd_subpath: settings.slskd.downloads_subpath.clone(),
            library_roots: settings.library_roots.clone(),
            sabnzbd: sab_queue,
            nzbget: nzbget_queue,
            sabnzbd_section: settings.sabnzbd.clone(),
            deemix: DeemixInputs {
                checks: self.deemix.checks.clone(),
                section: settings.deemix.clone(),
            },
        });
        ClientSet {
            sources: Arc::new(sources),
            probe_inputs,
        }
    }

    /// Deezer through the Deemix the section sets up, on the kept session.
    fn deemix_source(&self, section: &DeemixConnection) -> Result<DeemixSource, DeemixError> {
        let client = DeemixClient::new(
            self.no_redirect.clone(),
            &section.url,
            self.deemix.session.clone(),
            DEEMIX_TIMEOUT,
        )?;
        Ok(DeemixSource::new(DeemixParts {
            client,
            previews: self.deemix.previews.clone(),
            journal: self.journal.clone(),
            targets: self.targets.clone(),
            policy: self.deemix.policy.clone(),
            downloads_mount: PathBuf::from(section.downloads_mount.trim()),
            neighbours: self.deemix.neighbours.clone(),
            clock: self.deemix.clock.clone(),
            memory: self.deemix.memory.clone(),
        }))
    }
}

/// slskd repository, when the section configures one. The mount is
/// `SLSKD_DOWNLOADS_PATH` plus the confined subpath from settings, and
/// `policy` holds the saved quality band and recipe the picks follow.
fn slskd_repository(
    http: &reqwest::Client,
    section: &SlskdConnection,
    downloads: &Path,
    policy: SlskdPolicy,
    clock: Arc<dyn Clock>,
) -> Option<Arc<SlskdRepository<ReqwestSlskdHttp>>> {
    if section.url.is_empty() || section.api_key.expose().is_empty() {
        return None;
    }
    let transport = ReqwestSlskdHttp::new(http.clone(), &section.url, section.api_key.expose());
    let client = SlskdClient::new(transport);
    let mount = crate::landing::DownloadsFolder::with_subpath(
        downloads.to_path_buf(),
        &section.downloads_subpath,
    );
    let mut repo = SlskdRepository::new(
        client,
        &section.url,
        section.api_key.expose(),
        mount,
        policy,
        clock,
    );
    if !section.slskd_incomplete_mount.trim().is_empty() {
        repo = repo.with_incomplete_mount(PathBuf::from(section.slskd_incomplete_mount.trim()));
    }
    Some(Arc::new(repo))
}

/// SABnzbd queue, when the section configures one. Its API goes through
/// `same_host`, and an NZB fetched from its link through `no_redirect`,
/// then `public_no_redirect` once a hop came from the internet.
fn sabnzbd_queue(
    http: &reqwest::Client,
    no_redirect: &reqwest::Client,
    public_no_redirect: &reqwest::Client,
    section: &DownloadClients,
    policy: &UsenetPolicy,
) -> Option<Arc<SabnzbdQueue>> {
    let sab = &section.sabnzbd;
    if sab.url.is_empty() || sab.api_key.expose().is_empty() {
        return None;
    }
    let client = SabnzbdClient::new(
        http.clone(),
        no_redirect.clone(),
        public_no_redirect.clone(),
        &sab.url,
        sab.api_key.expose(),
        3,
        Duration::from_secs(1),
    );
    Some(Arc::new(SabnzbdQueue::new(
        client,
        &sab.url,
        sab.api_key.expose(),
        PathBuf::from(sab.downloads_mount.clone()),
        policy.clone(),
    )))
}

/// NZBGet queue, when the section configures one. NZBGet may run without a
/// control password, so the URL alone configures it. Its API goes through
/// `same_host`, and an NZB fetched from its link through `no_redirect`,
/// then `public_no_redirect` once a hop came from the internet.
fn nzbget_queue(
    http: &reqwest::Client,
    no_redirect: &reqwest::Client,
    public_no_redirect: &reqwest::Client,
    section: &DownloadClients,
    policy: &UsenetPolicy,
) -> Option<Arc<NzbgetQueue>> {
    let nzbget = &section.nzbget;
    if nzbget.url.is_empty() {
        return None;
    }
    let client = NzbgetClient::new(
        http.clone(),
        no_redirect.clone(),
        public_no_redirect.clone(),
        &nzbget.url,
        &nzbget.username,
        nzbget.password.expose(),
        3,
        Duration::from_secs(1),
    );
    Some(Arc::new(NzbgetQueue::new(
        client,
        &nzbget.url,
        PathBuf::from(nzbget.downloads_mount.clone()),
        policy.clone(),
    )))
}

/// Native indexer fan-out over the configured entries.
fn newznab_indexer(indexers: &NewznabIndexers, entries: &[ConfigIndexer]) -> NewznabIndexer {
    let entries = entries
        .iter()
        .map(|entry| NewznabIndexerEntry {
            client: indexers.client(&entry.id, &entry.name, &entry.url, entry.api_key.expose()),
            id: entry.id.clone(),
            name: entry.name.clone(),
            categories: entry.categories.iter().map(|cat| *cat as i32).collect(),
            enabled: entry.enabled,
            priority: entry.priority.max(0) as u32,
            limit: 100,
        })
        .collect();
    NewznabIndexer::new(
        entries,
        Duration::from_secs(300),
        Duration::from_secs(24 * 3600),
    )
}

/// Prowlarr fan-out over the single connection.
fn prowlarr_indexer(http: &reqwest::Client, section: &ProwlarrConnection) -> ProwlarrIndexer {
    let client = if section.url.is_empty() || section.api_key.expose().is_empty() {
        None
    } else {
        Some(ProwlarrClient::new(
            http.clone(),
            &section.url,
            section.api_key.expose(),
            "prowlarr",
        ))
    };
    ProwlarrIndexer::new(
        client,
        vec![3000, 3010, 3040],
        section.enabled,
        Duration::from_secs(300),
        Duration::from_secs(300),
        Duration::from_secs(30),
    )
}
