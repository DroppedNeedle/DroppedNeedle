//! Listen counts for search results.
//!
//! ListenBrainz answers while it is switched on; otherwise the ids echo back
//! with no counts. ListenBrainz's answers come from the rows Discover keeps,
//! so a search asks only for what no kept row holds. A person is waiting, so
//! every call goes at user priority. A failed call leaves its rows without
//! counts and adds one degradation note for its source: counts are optional,
//! so they never fail a search.

use droppedneedle_kernel::error::PROVIDER_UNAVAILABLE;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{ListenBrainzSettings, ListenSource};
use droppedneedle_media::playback::listening::ListeningStore;
use droppedneedle_providers::listenbrainz::ListenBrainzClient;
use droppedneedle_providers::{ProviderCacheStore, ProviderError, Providers, RequestPriority};

use super::models::{
    AlbumEnrichment, AlbumEnrichmentRequest, ArtistEnrichment, ArtistEnrichmentRequest,
    Degradation, EnrichmentBatchRequest, EnrichmentResponse,
};
use super::ports::{BoxFuture, EnrichmentPort, EnrichmentPortError, MAX_ENRICHMENT_PER_BUCKET};
use crate::discover::listening::shared;

/// The fixed message of a degraded source.
const DEGRADED_MESSAGE: &str = "Enrichment temporarily unavailable";

/// Search-result counts over the ListenBrainz client, with its setting read
/// on every call.
#[derive(Clone)]
pub struct SearchCounts {
    listenbrainz: ListenBrainzClient,
    listenbrainz_settings: Live<ListenBrainzSettings>,
    cache: ProviderCacheStore,
    listening: ListeningStore,
}

impl std::fmt::Debug for SearchCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchCounts").finish_non_exhaustive()
    }
}

impl SearchCounts {
    /// Counts through the providers' ListenBrainz client.
    pub fn new(
        providers: &Providers,
        listenbrainz: Live<ListenBrainzSettings>,
        listening: ListeningStore,
    ) -> Self {
        Self {
            listenbrainz: providers.listenbrainz.clone(),
            listenbrainz_settings: listenbrainz,
            cache: providers.cache.clone(),
            listening,
        }
    }

    /// Whether ListenBrainz reads are switched on for this batch. A section
    /// that does not read answers off rather than standing in its defaults.
    fn listenbrainz_on(&self) -> bool {
        self.listenbrainz_settings
            .read()
            .is_some_and(|settings| settings.reads_enabled)
    }

    /// The person's own ListenBrainz link, lent to the reads that go out.
    fn lender(&self, user_id: &str) -> shared::Lender {
        shared::Lender::Person(self.listening.clone(), user_id.to_owned())
    }

    /// Counts for one batch. Blank ids are skipped and each bucket keeps
    /// its first [`MAX_ENRICHMENT_PER_BUCKET`] rows.
    pub async fn enrich(
        &self,
        user_id: &str,
        request: EnrichmentBatchRequest,
    ) -> EnrichmentResponse {
        let (artists, albums) = trimmed(request);
        let mut notes = Notes::default();
        let (source, artists, albums) = if self.listenbrainz_on() {
            (
                Some(ListenSource::Listenbrainz),
                self.listenbrainz_artists(user_id, artists, &mut notes)
                    .await,
                self.listenbrainz_albums(user_id, albums, &mut notes).await,
            )
        } else {
            (
                None,
                artists.into_iter().map(bare_artist).collect(),
                albums.into_iter().map(bare_album).collect(),
            )
        };
        EnrichmentResponse {
            artists,
            albums,
            source,
            degradations: notes.0,
        }
    }

    /// One anonymous batch call answers every artist count no kept row holds.
    async fn listenbrainz_artists(
        &self,
        _user_id: &str,
        artists: Vec<ArtistEnrichmentRequest>,
        notes: &mut Notes,
    ) -> Vec<ArtistEnrichment> {
        let mbids: Vec<String> = artists
            .iter()
            .map(|item| item.musicbrainz_id.clone())
            .collect();
        let outcome = shared::artist_listen_counts(
            &self.cache,
            &self.listenbrainz,
            &mbids,
            RequestPriority::UserInitiated,
        )
        .await;
        let counts = notes.keep(outcome).unwrap_or_default();
        artists
            .into_iter()
            .map(|item| ArtistEnrichment {
                listen_count: counts.get(&item.musicbrainz_id).copied(),
                ..bare_artist(item)
            })
            .collect()
    }

    /// One call answers whatever of the album bucket no kept row holds.
    async fn listenbrainz_albums(
        &self,
        user_id: &str,
        albums: Vec<AlbumEnrichmentRequest>,
        notes: &mut Notes,
    ) -> Vec<AlbumEnrichment> {
        let mbids: Vec<String> = albums
            .iter()
            .map(|item| item.musicbrainz_id.clone())
            .collect();
        let outcome = shared::listen_counts(
            &self.cache,
            &self.listenbrainz,
            &mbids,
            &self.lender(user_id),
            RequestPriority::UserInitiated,
        )
        .await;
        let counts = notes.keep(outcome).unwrap_or_default();
        albums
            .into_iter()
            .map(|item| AlbumEnrichment {
                listen_count: counts.get(&item.musicbrainz_id).copied(),
                ..bare_album(item)
            })
            .collect()
    }
}

impl EnrichmentPort for SearchCounts {
    fn enrich_batch<'a>(
        &'a self,
        user_id: &'a str,
        request: EnrichmentBatchRequest,
    ) -> BoxFuture<'a, Result<EnrichmentResponse, EnrichmentPortError>> {
        Box::pin(async move { Ok(self.enrich(user_id, request).await) })
    }
}

/// The degradation notes of one batch, one per failed source.
#[derive(Default)]
struct Notes(Vec<Degradation>);

impl Notes {
    /// The answer of a call that succeeded; a failure is logged, noted
    /// once for its source, and reads as no answer. A read that needs an
    /// account the person has not linked is no answer and no failure.
    fn keep<T>(&mut self, outcome: Result<T, ProviderError>) -> Option<T> {
        match outcome {
            Ok(value) => Some(value),
            Err(ProviderError::NotConfigured { .. }) => None,
            Err(error) => {
                let source = error.source();
                tracing::debug!(source, cause = %error, "search counts degraded");
                if !self.0.iter().any(|note| note.source == source) {
                    self.0.push(note(source));
                }
                None
            }
        }
    }
}

/// One fixed degradation note: only the source varies, provider detail
/// never reaches the wire.
fn note(source: &str) -> Degradation {
    Degradation {
        source: source.to_owned(),
        code: PROVIDER_UNAVAILABLE.to_owned(),
        message: DEGRADED_MESSAGE.to_owned(),
    }
}

/// The batch without blank ids, each bucket capped.
fn trimmed(
    request: EnrichmentBatchRequest,
) -> (Vec<ArtistEnrichmentRequest>, Vec<AlbumEnrichmentRequest>) {
    let artists = request
        .artists
        .into_iter()
        .filter(|item| !item.musicbrainz_id.trim().is_empty())
        .take(MAX_ENRICHMENT_PER_BUCKET)
        .collect();
    let albums = request
        .albums
        .into_iter()
        .filter(|item| !item.musicbrainz_id.trim().is_empty())
        .take(MAX_ENRICHMENT_PER_BUCKET)
        .collect();
    (artists, albums)
}

fn bare_artist(item: ArtistEnrichmentRequest) -> ArtistEnrichment {
    ArtistEnrichment {
        musicbrainz_id: item.musicbrainz_id,
        release_group_count: None,
        listen_count: None,
    }
}

fn bare_album(item: AlbumEnrichmentRequest) -> AlbumEnrichment {
    AlbumEnrichment {
        musicbrainz_id: item.musicbrainz_id,
        track_count: None,
        listen_count: None,
    }
}

/// Enrich one batch through the port. A port failure degrades into a note
/// inside a successful response: ids echo back with no counts and source
/// `none`. The cause goes to the log only.
pub async fn enrich_with_degradation(
    port: &dyn EnrichmentPort,
    user_id: &str,
    request: EnrichmentBatchRequest,
) -> EnrichmentResponse {
    let (artists, albums) = trimmed(request);
    let request = EnrichmentBatchRequest {
        artists: artists.clone(),
        albums: albums.clone(),
    };
    match port.enrich_batch(user_id, request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(source = %error.source, cause = %error.message, "search enrichment degraded");
            EnrichmentResponse {
                artists: artists.into_iter().map(bare_artist).collect(),
                albums: albums.into_iter().map(bare_album).collect(),
                source: None,
                degradations: vec![note(&error.source)],
            }
        }
    }
}
