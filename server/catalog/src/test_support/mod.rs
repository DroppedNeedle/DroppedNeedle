//! What tests need from the catalog and production never uses: the
//! statement registry, scripted cover art, releases and wrapped data,
//! enrichment with no provider, and a concerts sweep that does not pause.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

mod covers;
pub mod perf;
mod search;
mod version;
mod wrapped;

pub use covers::FakeCoverArt;
pub use search::UnconfiguredEnrichment;
pub use version::FakeReleases;
pub use wrapped::FakeWrappedData;

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::db::statement::StatementFile;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_providers::{Providers, RequestPriority};
use futures_util::future::BoxFuture;

use crate::artwork::cache::ArtworkCache;
use crate::artwork::covers::{CoverBytes, CoverOrigin};
use crate::artwork::local::LocalArtwork;
use crate::artwork::{ArtistImageCandidates, ArtistImageSource, ArtworkService};
use crate::concerts::sweep::ConcertsSweep;

/// The pick record's daily job for `user_id` at `now_ms`, run outside a
/// job. Answers how many rows the retention removed.
pub async fn refresh_pick_outcomes(
    db: &droppedneedle_kernel::db::Db,
    user_id: &str,
    now_ms: i64,
) -> Result<usize, droppedneedle_kernel::jobs::queue::JobError> {
    crate::discover::record::outcomes::run(db, user_id, now_ms, |_| Ok(())).await
}

/// A mixes run for `user_id` claimed before they forget their history: it
/// begins, the forget runs, then `between`, then the run writes what it
/// built.
pub async fn mixes_across_a_forget(
    deps: &crate::discover::services::DiscoverDeps,
    user_id: &str,
    between: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    let began = deps.mixes.forgets_now(user_id);
    crate::discover::forget::forget(deps, user_id)
        .await
        .map_err(|error| error.to_string())?;
    between.await;
    deps.mixes
        .run_from(user_id, began, |_| Ok(()))
        .await
        .map_err(|error| error.to_string())
}

/// `user_id`'s seed artists at `now_ms`, heaviest first, as a page build
/// weighs them from `listening` and `db` under the default settings: each
/// one's MusicBrainz id.
pub async fn seed_artists(
    listening: &crate::discover::listening::ListeningData,
    db: &droppedneedle_kernel::db::Db,
    user_id: &str,
    now_ms: i64,
) -> Vec<String> {
    use crate::discover::queue::{QueueSettings, build::BuildContext, store::QueueDb};
    let policy = listening.policy(user_id).await;
    let settings = QueueSettings::from_advanced(&Default::default());
    let queue_db = QueueDb::new(db.clone());
    let ctx = BuildContext {
        listening,
        db: &queue_db,
        settings: &settings,
        ask: crate::discover::listening::Ask::person(),
        now_ms,
    };
    crate::discover::queue::seeds::weighted_seeds(&ctx, user_id, policy.user(), policy.listening())
        .await
        .into_iter()
        .filter_map(|seed| seed.artist.mbid)
        .collect()
}

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::artwork::sql::registered(),
        crate::collections::sql::registered(),
        crate::collections::rating_sharing::sql::registered(),
        crate::collections::rotation::sql::registered(),
        crate::collections::smart_playlists::sql::registered(),
        crate::concerts::sql::registered(),
        crate::discover::clock::sql::registered(),
        crate::discover::engine::sources::sql::registered(),
        crate::discover::engine::sql::registered(),
        crate::discover::home::sql::registered(),
        crate::discover::later::sql::registered(),
        crate::discover::ownership::sql::registered(),
        crate::discover::page::sql::registered(),
        crate::discover::radio::sql::registered(),
        crate::discover::skips::sql::registered(),
        crate::discover::sql::registered(),
        crate::jam::sql::registered(),
        crate::local::admin_library::sql::registered(),
        crate::local::copies::sql::registered(),
        crate::local::player_favorites::sql::registered(),
        crate::local::rules::albums::sql::registered(),
        crate::local::rules::artists::sql::registered(),
        crate::local::rules::sql::registered(),
        crate::local::sql::registered(),
        crate::local::view::albums::sql::registered(),
        crate::local::view::artists::sql::registered(),
        crate::local::view::sql::registered(),
        crate::local::view::tallies::sql::registered(),
        crate::local::view::tracks::sql::registered(),
        crate::metadata::sql::registered(),
        crate::search::sql::registered(),
        crate::sound::sql::registered(),
        crate::year::sql::registered(),
        crate::youtube::sql::registered(),
    ]
}

impl CoverBytes {
    /// Build one remote result, hashing the bytes.
    pub fn new(bytes: Vec<u8>, content_type: &str, source: &str) -> Self {
        Self {
            hash: crate::artwork::cache::sha256_hex(&bytes),
            bytes,
            content_type: content_type.to_owned(),
            source: source.to_owned(),
            origin: CoverOrigin::Remote,
            version: None,
        }
    }
}

/// An artwork service over `platform` and `providers` that knows no
/// artist images.
pub fn artwork(platform: &Platform, providers: &Providers) -> ArtworkService {
    ArtworkService::new(
        ArtworkCache::new(
            platform.config.cache_dir.join("covers"),
            1024 * 1024,
            Arc::clone(&platform.clock),
        ),
        LocalArtwork::new(platform.db.clone(), platform.config.manual_covers_dir()),
        Arc::new(providers.coverart.clone()),
        platform.settings.live(),
        Arc::new(providers.images.clone()),
        Arc::new(NoArtistImages),
    )
}

struct NoArtistImages;

impl ArtistImageSource for NoArtistImages {
    fn candidates<'a>(
        &'a self,
        _artist_mbid: &'a str,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, ArtistImageCandidates> {
        Box::pin(async { ArtistImageCandidates::default() })
    }

    fn fill<'a>(&'a self, _artist_mbid: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

impl ConcertsSweep {
    /// Skip the pause between artists (tests).
    #[must_use]
    pub fn without_delay(mut self) -> Self {
        self.inter_artist_delay = Duration::ZERO;
        self
    }
}

impl crate::metadata::Catalog {
    /// Wait until every background warm task (`warm_top_songs`, `warm_releases`,
    /// `fill_listen_counts`) has finished and every provider cache write it
    /// queued has landed on disk.
    pub async fn drain_warming(&self) {
        loop {
            let empty = self
                .inner
                .warming
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty();
            if empty {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        self.upstream().cache().forget(&[]).await;
    }
}

impl ArtworkService {
    /// Wait until every in-flight remote cover and artist-image fetch has
    /// finished landing its cache write.
    pub async fn drain_flights(&self) {
        self.flights.drain().await;
        self.artist_flights.drain().await;
    }

    /// Wait until an in-flight page cover fetch for `release_group_mbid` at
    /// `size` (`Some("500")`, `Some("1200")`, or `None` for full) has at least
    /// `min_followers` coalesced waiters.
    pub async fn wait_release_group_cover_followers(
        &self,
        release_group_mbid: &str,
        size: Option<&str>,
        min_followers: usize,
    ) {
        let suffix = size.unwrap_or("full");
        let prefix = format!(
            "page:caa:release-group:{}:{suffix}:",
            release_group_mbid.trim().to_ascii_lowercase()
        );
        self.flights
            .wait_followers_prefix(&prefix, min_followers)
            .await;
    }
}

impl crate::discover::content::LiveContent {
    /// Wait until any in-flight background Discover page build for `user_id`
    /// has finished and released its build claim.
    pub async fn wait_discover_idle(&self, user_id: &str) {
        let mut commits = self.db.commits();
        loop {
            commits.borrow_and_update();
            if self.page.pages.inner.cache.building(user_id).is_none() {
                return;
            }
            tokio::select! {
                changed = commits.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
            }
        }
    }

    /// Wait until any in-flight background Home shelves build for `user_id`
    /// has finished and released its build claim.
    pub async fn wait_home_idle(&self, user_id: &str) {
        let mut commits = self.db.commits();
        loop {
            commits.borrow_and_update();
            if self.home.inner.cache.building(user_id).is_none() {
                return;
            }
            tokio::select! {
                changed = commits.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
            }
        }
    }
}

impl crate::discover::facts::KeptFacts {
    /// Number of callers currently holding or queued on the per-(kind, artist)
    /// singleflight lock (excluding the map's own entry).
    #[must_use]
    pub fn flight_waiters(&self, kind: &str, artist: &str) -> usize {
        let key = format!("{kind}:{artist}");
        let map = self
            .flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&key)
            .map_or(0, |mutex| Arc::strong_count(mutex).saturating_sub(1))
    }
}
