//! [`MixSources`] over the one ListenBrainz client and the per-user link
//! store, read only while an admin leaves ListenBrainz reads on. A read
//! that goes out lends the user's own link, which ListenBrainz needs for an
//! artist's top songs. Popularity, similar-artist and album answers are
//! public, so their keys carry no token. Similar artists are Discover's
//! kept facts, read from their rows only and never fetched here; a
//! recording's album shares the rows Discover keeps.
//!
//! A mix's reads run at background priority: the weekly sweep is
//! scheduled, and a manual refresh runs in a spawned task whose result
//! reaches the user as an event, so no request waits on it. The playlist
//! reads take their caller's priority: a playlist import is a person's
//! own press.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::mix::MixSources;
use super::sql;
use droppedneedle_catalog::discover::facts::{KeptFacts, unsent};
use droppedneedle_catalog::discover::listening::shared::{self, Lender};
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{ListenBrainzSettings, listenbrainz_reads_on};
use droppedneedle_media::history::ReadBudget;
use droppedneedle_media::playback::listening::ListeningStore;
use droppedneedle_providers::listenbrainz::playlists::{
    PlaylistPage, RecommendationPlaylist, RecommendationTrack, RecommendedRecording, UserPlaylist,
};
use droppedneedle_providers::listenbrainz::{
    ListenBrainzClient, ListenBrainzCredentials, RECORDING_BATCH, SimilarArtist, TopRecording,
    artist_top_recordings_key, recording_group_key,
};
use droppedneedle_providers::{ProviderCacheStore, ProviderError, RequestPriority};

/// The priority of the Weekly Mix's other reads.
const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;

/// Live ListenBrainz reads for the mix builder.
pub struct LiveMixSources {
    client: ListenBrainzClient,
    cache: ProviderCacheStore,
    links: ListeningStore,
    db: Db,
    facts: Arc<KeptFacts>,
    switch: Live<ListenBrainzSettings>,
}

impl LiveMixSources {
    /// Sources over the ListenBrainz client and answer cache, the link
    /// store, the database holding `user_connections` and the shared kept
    /// facts, read while `switch` leaves ListenBrainz reads on.
    pub fn new(
        client: ListenBrainzClient,
        cache: ProviderCacheStore,
        links: ListeningStore,
        db: Db,
        facts: Arc<KeptFacts>,
        switch: Live<ListenBrainzSettings>,
    ) -> Self {
        Self {
            client,
            cache,
            links,
            db,
            facts,
            switch,
        }
    }

    /// The user's own link, read only when a fetch goes out.
    fn lender(&self, user_id: &str) -> Lender {
        Lender::Person(self.links.clone(), user_id.to_owned())
    }

    /// Record real background ListenBrainz outbound calls against the shared
    /// daily read budget without blocking on `room() == 0`.
    async fn count_background(&self, priority: RequestPriority, calls: u64) {
        if !priority.is_user_facing() && calls > 0 {
            <KeptFacts as ReadBudget>::count(&*self.facts, calls).await;
        }
    }
}

/// A failed read becomes an error carrying ListenBrainz's reason.
fn settle<T>(result: Result<T, ProviderError>) -> Result<T, String> {
    result.map_err(|error| error.to_string())
}

impl MixSources for LiveMixSources {
    fn reads_on(&self) -> bool {
        listenbrainz_reads_on(&self.switch)
    }

    fn identity<'a>(&'a self, user_id: &'a str) -> BoxFuture<'a, Option<ListenBrainzCredentials>> {
        Box::pin(async move {
            let creds = self.links.listenbrainz_credentials(user_id).await;
            creds.username.is_some().then_some(creds)
        })
    }

    fn linked_users(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            self.db
                .read("mix.linked_users", |conn| {
                    let mut statement = conn.prepare_cached(sql::LISTENBRAINZ_USERS.text())?;
                    let rows = statement.query_map([], |row| row.get(0))?;
                    Ok::<_, DbError>(rows.collect::<rusqlite::Result<Vec<String>>>()?)
                })
                .await
                .map_err(|error| format!("listenbrainz links read failed: {error}"))
        })
    }

    fn recommendation_playlists<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendationPlaylist>, String>> {
        Box::pin(async move {
            let username = creds.username.as_deref().unwrap_or_default();
            let result = self
                .client
                .recommendation_playlists(username, creds, PRIORITY)
                .await;
            if !username.is_empty() && !result.as_ref().is_err_and(unsent) {
                self.count_background(PRIORITY, 1).await;
            }
            settle(result)
        })
    }

    fn user_playlists<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<UserPlaylist>, ProviderError>> {
        Box::pin(async move {
            let username = creds.username.as_deref().unwrap_or_default();
            let result = self.client.user_playlists(username, creds, priority).await;
            if !username.is_empty() && !result.as_ref().is_err_and(unsent) {
                self.count_background(priority, 1).await;
            }
            result
        })
    }

    fn playlist<'a>(
        &'a self,
        playlist_id: &'a str,
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<PlaylistPage>, ProviderError>> {
        Box::pin(async move {
            let result = self.client.playlist(playlist_id, creds, priority).await;
            if !playlist_id.is_empty() && !result.as_ref().is_err_and(unsent) {
                self.count_background(priority, 1).await;
            }
            result
        })
    }

    fn recommended_recordings<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendedRecording>, String>> {
        // Read only when ListenBrainz lists no playlist of this week, once a
        // build: this GET and the one lookup POST below, two calls about
        // every six days per linked user, plus two per refresh by hand. A
        // build that comes out empty is tried again the next day, so it
        // costs up to two a day. Not cached: the next build wants the list
        // as it is then. Builds for one user are serialized, so no two ask
        // at once.
        Box::pin(async move {
            let username = creds.username.as_deref().unwrap_or_default();
            let result = self
                .client
                .recommended_recordings(username, creds, PRIORITY)
                .await;
            if !username.is_empty() && !result.as_ref().is_err_and(unsent) {
                self.count_background(PRIORITY, 1).await;
            }
            settle(result)
        })
    }

    fn recording_tracks<'a>(
        &'a self,
        recording_mbids: &'a [String],
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<HashMap<String, RecommendationTrack>, String>> {
        // Not cached: each build deals other recordings.
        Box::pin(async move {
            let unique_count = recording_mbids
                .iter()
                .map(|mbid| mbid.trim())
                .filter(|mbid| !mbid.is_empty())
                .collect::<HashSet<_>>()
                .len();
            let result = self
                .client
                .recording_tracks(recording_mbids, creds, PRIORITY)
                .await;
            if unique_count > 0 && !result.as_ref().is_err_and(unsent) {
                self.count_background(PRIORITY, unique_count.div_ceil(RECORDING_BATCH) as u64)
                    .await;
            }
            settle(result)
        })
    }

    fn release_groups<'a>(
        &'a self,
        recording_mbids: &'a [String],
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<HashMap<String, String>, ProviderError>> {
        Box::pin(async move {
            let background_batches = if priority.is_user_facing() {
                0
            } else {
                let (_, missing) = self
                    .cache
                    .held_each::<String>(recording_mbids, recording_group_key)
                    .await;
                let unique_missing = missing
                    .iter()
                    .map(|mbid| mbid.trim())
                    .filter(|mbid| !mbid.is_empty())
                    .collect::<HashSet<_>>()
                    .len();
                unique_missing.div_ceil(RECORDING_BATCH) as u64
            };
            let result = self
                .client
                .cached_recording_groups(&self.cache, recording_mbids, creds, priority)
                .await;
            if background_batches > 0 && !result.as_ref().is_err_and(unsent) {
                self.count_background(priority, background_batches).await;
            }
            result
        })
    }

    fn similar_artists<'a>(
        &'a self,
        _user_id: &'a str,
        artist_mbids: &'a [String],
        limit: usize,
    ) -> BoxFuture<'a, Vec<Result<Vec<SimilarArtist>, String>>> {
        Box::pin(async move {
            shared::similar_artists_each(&self.facts, &self.client, artist_mbids, limit, PRIORITY)
                .await
                .into_iter()
                .map(|rows| {
                    Ok(settle(rows)?
                        .into_iter()
                        .filter_map(|row| {
                            Some(SimilarArtist {
                                artist_mbid: row.artist.mbid?,
                                artist_name: row.artist.name,
                                listen_count: row.artist.listen_count.unwrap_or_default(),
                            })
                        })
                        .collect())
                })
                .collect()
        })
    }

    fn top_recording<'a>(
        &'a self,
        user_id: &'a str,
        artist_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<TopRecording>, ProviderError>> {
        Box::pin(async move {
            let key = artist_top_recordings_key(artist_mbid);
            if let Some(cached) = self.cache.peek_fresh::<Vec<TopRecording>>(&key).await {
                return Ok(cached.and_then(|rows| rows.into_iter().next()));
            }
            let creds = self.lender(user_id).credentials().await;
            let result = self
                .client
                .cached_artist_top_recordings(&self.cache, artist_mbid, &creds, PRIORITY)
                .await;
            match &result {
                Ok((_, true)) => self.count_background(PRIORITY, 1).await,
                Err(error) if !unsent(error) => self.count_background(PRIORITY, 1).await,
                _ => {}
            }
            Ok(result?.0.into_iter().next())
        })
    }
}

/// The production builder: live ListenBrainz reads through the one
/// ListenBrainz client, while `switch` leaves them on.
pub fn live_builder(
    requests: &super::RequestsState,
    providers: &droppedneedle_providers::Providers,
    listening: ListeningStore,
    playlists: droppedneedle_catalog::collections::store::playlists::PlaylistStore,
    events: droppedneedle_kernel::events::EventHub,
    facts: Arc<KeptFacts>,
    switch: Live<ListenBrainzSettings>,
) -> Arc<super::mix::PersonalMixBuilder> {
    let db = requests.library.db().clone();
    let sources = Arc::new(LiveMixSources::new(
        providers.listenbrainz.clone(),
        providers.cache.clone(),
        listening.clone(),
        db,
        facts,
        switch,
    ));
    Arc::new(super::mix::PersonalMixBuilder::new(
        sources,
        listening,
        playlists,
        requests.clone(),
        events,
    ))
}
