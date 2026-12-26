//! Release polling for the flows loops: [`MusicBrainzReleasePoll`] caches a
//! followed artist's MusicBrainz release groups in `ProviderCacheStore` for 7
//! days and overlays Discover's daily `fresh_feed` on top, so daily ticks make
//! 0 MusicBrainz calls during the week while preserving every pending release.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::flows::seams::{ObservedRelease, PolledArtist, ReleasePoll};
use droppedneedle_catalog::discover::listening::fresh::{self, FreshFeed, STALE_AFTER_MS};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_providers::musicbrainz::cache as mb_cache;
use droppedneedle_providers::musicbrainz::{LiveSource, MusicBrainzView};
use droppedneedle_providers::{ProviderCacheStore, RequestPriority};

/// Pages read per artist at most: 1,000 release groups covers all but a
/// handful of artists, and bounds one poll's provider work.
const MAX_RELEASE_PAGES: u32 = 10;
/// Weekly MusicBrainz reconciliation window over canonical `artist_rgs` rows.
const FOLLOW_POLL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3_600);
/// How long a decoded `FreshFeed` stays in memory across artists in a tick.
const FRESH_MEMO_MS: i64 = 10 * 60_000;

/// The artist's release groups and name from a 7-day cached MusicBrainz browse
/// overlaid with Discover's daily `fresh_feed`.
pub struct MusicBrainzReleasePoll {
    client: MusicBrainzView,
    cache: ProviderCacheStore,
    clock: Arc<dyn Clock>,
    fresh_memo: Mutex<Option<(i64, Arc<FreshFeed>)>>,
}

impl MusicBrainzReleasePoll {
    /// Poll over one client with shared provider cache and clock.
    pub fn new(client: MusicBrainzView, cache: ProviderCacheStore, clock: Arc<dyn Clock>) -> Self {
        Self {
            client,
            cache,
            clock,
            fresh_memo: Mutex::new(None),
        }
    }

    async fn fresh_feed(&self) -> Option<Arc<FreshFeed>> {
        let now_ms = self.clock.now_ms();
        {
            let guard = self
                .fresh_memo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((loaded_at, feed)) = guard.as_ref()
                && now_ms.saturating_sub(*loaded_at) < FRESH_MEMO_MS
                && now_ms.saturating_sub(feed.read_at) <= STALE_AFTER_MS
            {
                return Some(Arc::clone(feed));
            }
        }
        let feed: FreshFeed = self.cache.peek(&fresh::key()).await.flatten()?;
        if now_ms.saturating_sub(feed.read_at) > STALE_AFTER_MS {
            return None;
        }
        let feed = Arc::new(feed);
        let mut guard = self
            .fresh_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((now_ms, Arc::clone(&feed)));
        Some(feed)
    }

    async fn fresh_feed_releases(&self, followed: &str) -> Option<PolledArtist> {
        let feed = self.fresh_feed().await?;
        let mut out = PolledArtist::default();
        for row in &feed.rows {
            if !row
                .artist_mbids
                .iter()
                .any(|id| id.eq_ignore_ascii_case(followed))
            {
                continue;
            }
            if out.artist_name.is_none()
                && row.artist_mbids.len() == 1
                && !row.artist_name.trim().is_empty()
            {
                out.artist_name = Some(row.artist_name.trim().to_owned());
            }
            out.releases.push(ObservedRelease {
                rg_mbid: row.release_group_mbid.clone(),
                title: row.title.clone(),
                first_release_date: Some(row.release_date.clone()).filter(|d| !d.is_empty()),
                primary_type: row.primary_type.clone(),
                secondary_types: row.secondary_type.clone().into_iter().collect(),
            });
        }
        Some(out)
    }

    async fn browse_musicbrainz(&self, artist_mbid: &str) -> Result<PolledArtist, String> {
        let namespace = self
            .client
            .cache_namespace()
            .ok_or_else(|| "musicbrainz settings cannot be read".to_owned())?;
        let outcome = mb_cache::cached_artist_release_groups_within(
            &self.cache,
            &self.client,
            &namespace,
            artist_mbid,
            FOLLOW_POLL_MAX_AGE,
            MAX_RELEASE_PAGES,
        )
        .await
        .map_err(|error| error.to_string())?;
        let mut polled = PolledArtist {
            from_cache: outcome.from_cache,
            ..PolledArtist::default()
        };
        if let Some(groups) = outcome.value {
            if !groups.complete {
                tracing::debug!(artist_mbid = %artist_mbid, "follow poll read the page cap for this artist");
            }
            polled.artist_name = groups.artist_name;
            polled.releases = groups
                .items
                .into_iter()
                .map(|group| ObservedRelease {
                    rg_mbid: group.id,
                    title: group.title.unwrap_or_default(),
                    first_release_date: group.first_release_date,
                    primary_type: group.primary_type,
                    secondary_types: group.secondary_types,
                })
                .collect();
        }
        Ok(polled)
    }
}

impl ReleasePoll for MusicBrainzReleasePoll {
    fn poll_releases<'a>(
        &'a self,
        artist_mbid: &'a str,
    ) -> BoxFuture<'a, Result<PolledArtist, String>> {
        Box::pin(async move {
            let followed = artist_mbid.to_lowercase();
            let mut polled = self.browse_musicbrainz(artist_mbid).await?;
            // Overlay Discover's daily fresh_feed on top of the 7-day cached
            // MusicBrainz browse so new releases surface immediately while
            // keeping all cached MusicBrainz rows (including upcoming pending
            // releases) intact.
            if let Some(fresh_polled) = self.fresh_feed_releases(&followed).await {
                if polled.artist_name.is_none() {
                    polled.artist_name = fresh_polled.artist_name;
                }
                let mut seen: HashSet<String> = polled
                    .releases
                    .iter()
                    .map(|row| row.rg_mbid.to_lowercase())
                    .collect();
                for row in fresh_polled.releases {
                    if seen.insert(row.rg_mbid.to_lowercase()) {
                        polled.releases.push(row);
                    }
                }
            }
            Ok(polled)
        })
    }
}

/// The production poll: background priority on the shared limiter, the
/// configured MusicBrainz source read per request, failures counted
/// toward system health.
pub fn live_release_poll(
    providers: &droppedneedle_providers::Providers,
    source: LiveSource,
) -> MusicBrainzReleasePoll {
    MusicBrainzReleasePoll::new(
        providers
            .musicbrainz
            .live(source, RequestPriority::BackgroundSync),
        providers.cache.clone(),
        providers.cache.clock(),
    )
}
