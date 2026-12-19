//! The read side: a user's concerts, cities, unseen count and city search.
//!
//! Concerts are feed rows for the user's follows (or the whole feed in
//! library sweep scope, where the shared library's gigs belong to
//! everyone), narrowed to the user's saved cities, with one gig listed by
//! several sources folded into one. One user's candidates number in the
//! hundreds at most, so the city filter and the fold run here rather than
//! in SQL. A user with no cities sees nothing; the page walks them
//! into adding one.

use std::sync::Arc;

use super::matching::{MatchedConcert, dedupe, filter_to_cities};
use super::models::{
    CitySearchResponse, CitySearchResult, Concert, ConcertsResponse, EventCitiesResponse,
    EventCity, EventCityInput, MAX_CITIES,
};
use super::providers::Sources;
use super::store::{ConcertsStore, StoreError};
use super::{ActiveSources, today};
use crate::local::view::LibraryView;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::{EventsSettings, EventsSweepScope};
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::error::ProviderError;

/// City search length bounds in characters.
const SEARCH_CHARS: std::ops::RangeInclusive<usize> = 2..=100;

/// Why a concerts call failed.
#[derive(Debug, thiserror::Error)]
pub enum ConcertsError {
    /// The request itself is wrong. The message is user-facing.
    #[error("{0}")]
    InvalidInput(String),
    /// The geocoder failed; an empty list would read as "no such city".
    #[error("city search unavailable: {0}")]
    SearchUnavailable(ProviderError),
    /// The database stayed locked past its busy timeout.
    #[error("database busy during {0}")]
    Busy(String),
    /// Anything else. The text goes to the log only.
    #[error("{0}")]
    Internal(String),
}

impl From<StoreError> for ConcertsError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy(operation) => Self::Busy(operation),
            StoreError::Internal(cause) => Self::Internal(cause),
        }
    }
}

/// The concerts read service.
#[derive(Clone)]
pub struct ConcertsService {
    store: ConcertsStore,
    settings: Live<EventsSettings>,
    sources: Arc<Sources>,
    clock: Arc<dyn Clock>,
}

impl ConcertsService {
    /// Service over the shared store, settings, sources and clock.
    pub fn new(
        store: ConcertsStore,
        settings: Live<EventsSettings>,
        sources: Arc<Sources>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            settings,
            sources,
            clock,
        }
    }

    /// The events settings for this call; `None` when no source is ready.
    fn active(&self) -> Option<ActiveSources> {
        ActiveSources::read(&self.settings)
    }

    /// The user's upcoming gigs in their cities from currently active
    /// sources, one row per gig, date ascending. Empty without cities or
    /// active sources.
    async fn gigs_for(
        &self,
        view: &LibraryView,
        active: &ActiveSources,
    ) -> Result<Vec<MatchedConcert>, ConcertsError> {
        let user_id = view.user_id();
        let cities = self.store.cities(user_id).await?;
        if cities.is_empty() {
            return Ok(Vec::new());
        }
        let user = (active.scope != EventsSweepScope::Library).then_some(user_id);
        let min_date = today(self.clock.as_ref()).to_string();
        let candidates: Vec<_> = self
            .store
            .concerts(user, view, &min_date)
            .await?
            .into_iter()
            .filter(|row| active.is_active(row.event.source))
            .collect();
        Ok(dedupe(filter_to_cities(candidates, &cities), &active.order))
    }

    /// Upcoming gigs in the user's cities, date ascending.
    pub async fn list(&self, view: &LibraryView) -> Result<ConcertsResponse, ConcertsError> {
        let Some(active) = self.active() else {
            return Ok(ConcertsResponse {
                configured: false,
                total: 0,
                items: Vec::new(),
            });
        };
        let items: Vec<Concert> = self
            .gigs_for(view, &active)
            .await?
            .into_iter()
            .map(concert_view)
            .collect();
        Ok(ConcertsResponse {
            configured: true,
            total: items.len(),
            items,
        })
    }

    /// Gigs in the user's cities first seen since they last looked.
    pub async fn unseen_count(&self, view: &LibraryView) -> Result<usize, ConcertsError> {
        let Some(active) = self.active() else {
            return Ok(0);
        };
        let gigs = self.gigs_for(view, &active).await?;
        if gigs.is_empty() {
            return Ok(0);
        }
        let seen_at = self.store.seen_at(view.user_id()).await?;
        Ok(gigs
            .iter()
            .filter(|gig| gig.concert.first_seen > seen_at)
            .count())
    }

    /// Stamp the user's seen marker.
    pub async fn mark_seen(&self, user_id: &str) -> Result<(), ConcertsError> {
        Ok(self.store.mark_seen(user_id, self.clock.now_ms()).await?)
    }

    /// The user's cities in picker order.
    pub async fn cities(&self, user_id: &str) -> Result<EventCitiesResponse, ConcertsError> {
        Ok(EventCitiesResponse {
            items: self.store.cities(user_id).await?,
        })
    }

    /// Replace the user's cities with the picker's list. Blank names are
    /// dropped, the list is capped at [`MAX_CITIES`] and radii clamp to
    /// 1-500 km; coordinates out of range reject the whole save.
    pub async fn replace_cities(
        &self,
        user_id: &str,
        items: Vec<EventCityInput>,
    ) -> Result<EventCitiesResponse, ConcertsError> {
        let mut cities = Vec::with_capacity(items.len().min(MAX_CITIES));
        for item in items {
            let city = EventCity::new(
                item.city_name.trim().to_owned(),
                item.latitude,
                item.longitude,
                item.radius_km,
                item.country_code,
            )
            .map_err(|invalid| ConcertsError::InvalidInput(invalid.to_string()))?;
            if !city.city_name.is_empty() && cities.len() < MAX_CITIES {
                cities.push(city);
            }
        }
        self.store.replace_cities(user_id, cities).await?;
        self.cities(user_id).await
    }

    /// City suggestions from the geocoder.
    pub async fn search_cities(&self, query: &str) -> Result<CitySearchResponse, ConcertsError> {
        if !SEARCH_CHARS.contains(&query.chars().count()) {
            return Err(ConcertsError::InvalidInput(
                "q must be 2 to 100 characters".to_owned(),
            ));
        }
        let found = self
            .sources
            .cities(query, RequestPriority::UserInitiated)
            .await
            .map_err(ConcertsError::SearchUnavailable)?;
        Ok(CitySearchResponse {
            items: found
                .into_iter()
                .filter(|city| !city.name.is_empty())
                .map(|city| CitySearchResult {
                    name: city.name,
                    latitude: city.latitude,
                    longitude: city.longitude,
                    country_code: city.country_code,
                    country: city.country,
                    region: city.admin1,
                })
                .collect(),
        })
    }
}

fn concert_view(matched: MatchedConcert) -> Concert {
    let MatchedConcert {
        concert,
        matched_city,
        distance_km,
    } = matched;
    let event = concert.event;
    Concert {
        artist_mbid: concert.artist_mbid,
        artist_name: event.artist_name,
        event_name: event.event_name,
        local_date: event.local_date,
        status: event.status,
        source: event.source,
        source_event_id: event.source_event_id,
        matched_city,
        venue_name: event.venue_name,
        city: event.city,
        region: event.region,
        country_code: event.country_code,
        starts_at: event.start_text,
        ticket_url: event.ticket_url,
        distance_km,
    }
}
