//! Concerts: upcoming gigs for followed artists, near the cities each user
//! picks.
//!
//! A daily sweep ([`sweep`]) walks the followed artists through each
//! enabled events source and keeps one shared feed in SQLite ([`store`]).
//! The routes ([`handlers`]) read that feed through [`service`], narrow it
//! to the caller's cities, fold one gig listed by several sources into one,
//! keep the caller's city list, count what is new since they last looked,
//! and proxy city search to the Open-Meteo geocoder. [`providers`] holds
//! each source's rules and the geocoder, all sent through the provider
//! executor. [`events`] is the seam for the `concerts_new` push.
//!
//! Settings come from the `events` section and are read per call (routes)
//! or per run (sweep), so a key change applies without a restart.
//!
//! Dates are UTC: "today" decides which gigs are upcoming and which past
//! rows to prune. The container pins `TZ=UTC`, so local time and UTC agree in
//! production.

pub mod events;
pub mod handlers;
pub mod matching;
pub mod models;
pub mod providers;
pub mod service;
pub(crate) mod sql;
pub mod store;
pub mod sweep;

use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::secret_sections::{
    EventSource, EventsSettings, EventsSweepScope,
};
use droppedneedle_kernel::runtime_config::{Live as LiveSettings, Plain, Secret};
use droppedneedle_providers::Providers;

pub use events::{ConcertsEvents, ConcertsNew};
pub use service::ConcertsService;
pub use sweep::ConcertsSweep;

/// The concerts bundle on `AppState`: the routes plus the sweep the jobs
/// bundle runs.
#[derive(Clone)]
pub struct ConcertsSetup {
    store: store::ConcertsStore,
    settings: LiveSettings<EventsSettings>,
    sources: Arc<providers::Sources>,
    events: Arc<dyn ConcertsEvents>,
    clock: Arc<dyn Clock>,
}

impl ConcertsSetup {
    /// Production wiring over the platform's database, events settings,
    /// event hub and clock, with the providers' events clients.
    pub fn from_platform(platform: &Platform, providers: &Providers) -> Self {
        Self::new(
            platform.db.clone(),
            platform.settings.live(),
            providers,
            Arc::new(platform.events.clone()),
            platform.clock.clone(),
        )
    }

    /// Wiring from parts; tests point the providers at local fakes and
    /// record `concerts_new` through `events`.
    pub fn new(
        db: Db,
        settings: LiveSettings<EventsSettings>,
        providers: &Providers,
        events: Arc<dyn ConcertsEvents>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store: store::ConcertsStore::new(db),
            settings,
            sources: Arc::new(providers::Sources::new(providers)),
            events,
            clock,
        }
    }

    /// The sweep the events watcher and the settings kick run.
    pub fn sweep(&self) -> ConcertsSweep {
        ConcertsSweep::new(
            self.store.clone(),
            self.settings.clone(),
            Arc::clone(&self.sources),
            Arc::clone(&self.events),
            Arc::clone(&self.clock),
        )
    }

    /// The service the concerts routes run on.
    pub fn service(&self) -> ConcertsService {
        ConcertsService::new(
            self.store.clone(),
            self.settings.clone(),
            Arc::clone(&self.sources),
            Arc::clone(&self.clock),
        )
    }
}

/// The events settings that matter for one call or run.
#[derive(Debug, Clone)]
pub(crate) struct ActiveSources {
    /// Each source that is on and keyed, with its key.
    pub sources: Vec<(EventSource, Secret)>,
    /// Which artists the sweep covers.
    pub scope: EventsSweepScope,
}

impl ActiveSources {
    /// The ready sources, or `None` when the feature is off or no source
    /// is both enabled and keyed.
    pub fn read(settings: &LiveSettings<EventsSettings>) -> Option<Self> {
        let settings = read_settings(settings)?;
        if !settings.enabled {
            return None;
        }
        let sources: Vec<(EventSource, Secret)> = EventSource::ALL
            .into_iter()
            .filter_map(|source| {
                let (on, key) = match source {
                    EventSource::Ticketmaster => (
                        settings.ticketmaster_enabled,
                        &settings.ticketmaster_api_key,
                    ),
                    EventSource::Skiddle => (settings.skiddle_enabled, &settings.skiddle_api_key),
                };
                (on && !key.is_empty()).then(|| (source, key.clone()))
            })
            .collect();
        (!sources.is_empty()).then_some(Self {
            sources,
            scope: settings.sweep_scope,
        })
    }

    /// The configured sweep scope and source order, whether or not a
    /// source is ready.
    pub fn view(settings: &LiveSettings<EventsSettings>) -> (EventsSweepScope, Vec<EventSource>) {
        read_settings(settings).map_or_else(
            || (EventsSweepScope::default(), EventSource::ALL.to_vec()),
            |settings| (settings.sweep_scope, settings.source_order.clone()),
        )
    }
}

fn read_settings(settings: &LiveSettings<EventsSettings>) -> Option<Arc<Plain<EventsSettings>>> {
    settings
        .get()
        .inspect_err(|error| tracing::debug!(%error, "cannot read events settings; concerts off"))
        .ok()
}

/// `clock`'s UTC date.
pub(crate) fn today(clock: &dyn Clock) -> time::Date {
    time::OffsetDateTime::from_unix_timestamp(clock.now_unix())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .date()
}
