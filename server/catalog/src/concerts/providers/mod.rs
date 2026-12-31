//! The outside services the concerts feature calls. Each events source
//! has a file of its own that resolves an artist to the source's own
//! artist entity and maps its events onto feed rows; [`Sources`] picks the
//! file by [`EventSource`]. The city picker's geocoder sits beside them.
//!
//! Pacing, retries and rests after rate limits or a run of failures are
//! the provider executor's, on each service's rate row. API keys are not
//! stored here: callers pass the key they read from settings for this run.

pub(crate) mod jambase;
mod skiddle;
mod ticketmaster;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use droppedneedle_providers::Providers;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::geocoding::{DEFAULT_CITY_COUNT, GeoCity, GeocodingClient};
use droppedneedle_providers::jambase::{
    BilledOutcome, JamBaseClient, JbArtist, SOURCE as JAMBASE_SOURCE,
};
use droppedneedle_providers::skiddle::SkiddleClient;
use droppedneedle_providers::ticketmaster::TicketmasterClient;

pub(crate) use jambase::DailyBudget;

use super::matching::{EventRow, MatchBasis, SweepArtist};
use super::models::EventSource;
use super::sweep::{FETCH_TIMEOUT, MAX_ARTISTS_PER_DAY};

/// How long a city search result stays cached in memory (7 days).
const CITY_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 3_600);
/// Upper bound on cached city search queries.
const CITY_CACHE_MAX_ENTRIES: usize = 256;

/// An artist resolved to a source's own artist entities. No ids means
/// the source does not list the artist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// How the ids were matched.
    pub basis: MatchBasis,
    /// The source's artist ids.
    pub ids: Vec<String>,
}

/// The concerts feature's view of the events sources and the geocoder.
#[derive(Debug)]
pub struct Sources {
    ticketmaster: TicketmasterClient,
    skiddle: SkiddleClient,
    jambase: JamBaseClient,
    geocoding: GeocodingClient,
    city_cache: Mutex<HashMap<String, (Instant, Vec<GeoCity>)>>,
}

impl Sources {
    /// Sources over the providers' one client of each service.
    pub fn new(providers: &Providers) -> Self {
        Self {
            ticketmaster: providers.ticketmaster.clone(),
            skiddle: providers.skiddle.clone(),
            jambase: providers.jambase.clone(),
            geocoding: providers.geocoding.clone(),
            city_cache: Mutex::new(HashMap::new()),
        }
    }

    /// How many artists `source` may check in one day and how many billed
    /// calls the period still allows past its reserve.
    pub async fn daily_budget(
        &self,
        source: EventSource,
        key: &str,
        now_ms: i64,
    ) -> Result<DailyBudget, ProviderError> {
        match source {
            EventSource::Ticketmaster | EventSource::Skiddle => Ok(DailyBudget {
                daily: MAX_ARTISTS_PER_DAY,
                remaining_spendable: usize::MAX,
            }),
            EventSource::Jambase => jambase::daily_budget(&self.jambase, key, now_ms).await,
        }
    }

    /// Resolve an artist on a search-based `source`.
    pub async fn resolve(
        &self,
        source: EventSource,
        key: &str,
        artist: &SweepArtist,
    ) -> Result<Resolution, ProviderError> {
        match source {
            EventSource::Ticketmaster => {
                ticketmaster::resolve(&self.ticketmaster, key, artist).await
            }
            EventSource::Skiddle => skiddle::resolve(&self.skiddle, key, artist).await,
            EventSource::Jambase => Err(ProviderError::Invalid {
                provider: JAMBASE_SOURCE,
                reason: "jambase resolves in its dedicated sweep path",
            }),
        }
    }

    /// Upcoming events on a search-based `source` for a resolved artist.
    pub async fn events(
        &self,
        source: EventSource,
        key: &str,
        artist: &SweepArtist,
        resolution: &Resolution,
    ) -> Result<Vec<EventRow>, ProviderError> {
        match source {
            EventSource::Ticketmaster => {
                ticketmaster::events(&self.ticketmaster, key, artist, resolution).await
            }
            EventSource::Skiddle => skiddle::events(&self.skiddle, key, artist, resolution).await,
            EventSource::Jambase => Err(ProviderError::Invalid {
                provider: JAMBASE_SOURCE,
                reason: "jambase fetches events in its dedicated sweep path",
            }),
        }
    }

    /// One JamBase artist-by-id call, with whether it was billed.
    pub async fn jambase_artist_by_id(
        &self,
        key: &str,
        qualified_id: &str,
    ) -> Result<BilledOutcome<Option<JbArtist>>, ProviderError> {
        jambase::artist_by_id(&self.jambase, key, qualified_id).await
    }

    /// One JamBase artist name-search call, with whether it was billed.
    pub async fn jambase_search_artists(
        &self,
        key: &str,
        name: &str,
    ) -> Result<BilledOutcome<Vec<JbArtist>>, ProviderError> {
        jambase::search_artists(&self.jambase, key, name).await
    }

    /// Cities matching a search, best first, cached in memory for 7 days.
    pub async fn cities(
        &self,
        query: &str,
        priority: RequestPriority,
    ) -> Result<Vec<GeoCity>, ProviderError> {
        let key = query.trim().to_ascii_lowercase();
        let now = Instant::now();
        if let Ok(cache) = self.city_cache.lock()
            && let Some((stored_at, cities)) = cache.get(&key)
            && now.saturating_duration_since(*stored_at) < CITY_CACHE_TTL
        {
            return Ok(cities.clone());
        }
        let cities = self
            .geocoding
            .search_cities(query, DEFAULT_CITY_COUNT, priority)
            .await?;
        if let Ok(mut cache) = self.city_cache.lock() {
            if cache.len() >= CITY_CACHE_MAX_ENTRIES {
                cache.retain(|_, (stored_at, _)| {
                    now.saturating_duration_since(*stored_at) < CITY_CACHE_TTL
                });
                if cache.len() >= CITY_CACHE_MAX_ENTRIES
                    && let Some(oldest) = cache
                        .iter()
                        .min_by_key(|(_, (stored_at, _))| *stored_at)
                        .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest);
                }
            }
            cache.insert(key, (now, cities.clone()));
        }
        Ok(cities)
    }
}

/// A background call declines at once, sending nothing, while the
/// provider rests after a run of failed calls (an outage: waiting would
/// only meet the next failure and re-arm the rest), or rests longer than
/// [`FETCH_TIMEOUT`], after which the fetch gives up anyway (a spent daily
/// allowance). The sweep records the artist as failed and keeps its
/// listings, never as having no gigs. A shorter rest the provider asked
/// for is waited out, and user-facing calls follow the executor's rule.
fn rested(
    provider: &'static str,
    cooling: Duration,
    after_failures: bool,
    priority: RequestPriority,
) -> Result<(), ProviderError> {
    if priority.is_user_facing() || cooling.is_zero() {
        return Ok(());
    }
    if after_failures {
        return Err(ProviderError::Unavailable {
            provider,
            retry_after: Some(cooling),
        });
    }
    if cooling <= FETCH_TIMEOUT {
        return Ok(());
    }
    Err(ProviderError::RateLimited {
        provider,
        retry_after: Some(cooling),
    })
}
