//! Shared harness for Discover, KeptFacts, and ListenBrainz integration tests:
//! scripted listening network (`Script`), `DiscoverInputs`/`DiscoverDeps`/router
//! builders, `AuthRig` + `ScratchDir` bundling (`DiscoverRig`), SQL seed rows
//! for tastes/pools/facts/listens/plays, and HTTP/commit helpers.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_catalog::discover::content::LiveContent;
use droppedneedle_catalog::discover::due::Due;
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::discover::facts::job::FactJobs;
use droppedneedle_catalog::discover::listening::band_links::BandLink;
use droppedneedle_catalog::discover::listening::fresh::FreshFeedReads;
use droppedneedle_catalog::discover::listening::{
    ArtistRow, Ask, FreshRow, JellyfinList, ListenedAlbum, ListeningData, ListeningError,
    ListeningNetwork, LovedTrack, PlayedArtist, RankedAlbum, Read, ScoredArtist, SourceContext,
    StatsRange, TagAlbum, UserMusic, WeeklyPlaylist,
};
use droppedneedle_catalog::discover::ports::BoxFuture;
use droppedneedle_catalog::discover::services::DiscoverDeps;
use droppedneedle_catalog::discover::wiring::{DiscoverInputs, deps_over, live_network};
use droppedneedle_catalog::local::store::LocalCatalog;
use droppedneedle_catalog::metadata::artist::ReleaseGroupItem;
use droppedneedle_kernel::clock::Clock as _;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_providers::listenbrainz::{
    ArtistPopularity, ReleaseGroupCounts, ScoredSimilarArtist,
};
use droppedneedle_providers::{ProviderError, Providers, RequestPriority};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::common::auth::{AuthRig, test_principal, with_test_principal};
use crate::common::bundles::{NoDownloadSource, remotes_resolver};
use crate::common::{Probe, ScratchDir};

pub const DAY: i64 = 86_400_000;
pub const HOUR: i64 = 3_600_000;
pub const MINUTE: i64 = 60_000;
pub const USER: &str = "user-1";
/// MusicBrainz's Various Artists special-purpose id.
pub const VARIOUS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
pub const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
pub const MUSICBRAINZ: &str = "https://musicbrainz.test/ws/2";
pub const USERS: &str = "INSERT INTO auth_users (id, display_name, role, created_at) \
     VALUES ('user-1', 'Ada', 'user', 0), ('user-2', 'Bob', 'user', 0);";
pub const USER_ONE: &str = "INSERT INTO auth_users (id, display_name, role, created_at) \
     VALUES ('user-1', 'Ada', 'user', 0);";

/// A MusicBrainz-shaped id: `n` under `tag`.
pub fn id(tag: u16, n: usize) -> String {
    format!("{n:08x}-{tag:04x}-4000-8000-000000000000")
}

/// A MusicBrainz-shaped id from a single numeric index.
pub fn mbid_num(n: usize) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

/// A MusicBrainz-shaped id with a repeated hex `prefix` character and index `n`.
pub fn mbid(prefix: char, n: u32) -> String {
    let p = prefix.to_string().repeat(4);
    format!("{n:08x}-{p}-4{}-8{}-{}", &p[..3], &p[..3], p.repeat(3))
}

/// A seed artist id (`id(1, n)`).
pub fn seed(n: usize) -> String {
    id(1, n)
}

/// A release-group id with a repeated hex `tag` character and index `n`.
pub fn group(tag: char, n: u8) -> String {
    format!("{n:08x}-{tag}{tag}{tag}{tag}-4000-8000-000000000000")
}

/// Scripted listening answers, the network behind the listening data.
/// Each read answers its field (empty by default).
#[derive(Default)]
pub struct Script {
    pub user: UserMusic,
    pub source: Option<SourceContext>,
    /// The user's ListenBrainz top artists of every range but all time.
    pub user_artists: Vec<ArtistRow>,
    /// The user's ListenBrainz top artists of all time.
    pub user_artists_all_time: Vec<ArtistRow>,
    /// All-time top-artist reads made so far.
    pub all_time_reads: AtomicUsize,
    /// Top-artist reads of every other range made so far.
    pub user_artist_reads: AtomicUsize,
    pub user_albums: Vec<ListenedAlbum>,
    pub sitewide_artists: Vec<ArtistRow>,
    pub sitewide_artist_reads: AtomicUsize,
    pub sitewide_albums: Vec<ListenedAlbum>,
    pub sitewide_album_reads: AtomicUsize,
    pub similar: HashMap<String, Vec<ScoredArtist>>,
    /// ListenBrainz's listener counts, by artist MBID.
    pub listeners: HashMap<String, ArtistPopularity>,
    /// Similar-list reads made so far.
    pub similar_reads: AtomicUsize,
    /// The artists whose similar list was read, in the order asked.
    pub similar_asked: Mutex<Vec<String>>,
    /// The user's top-album reads made so far.
    pub user_album_reads: AtomicUsize,
    /// Listener-count reads made so far.
    pub listener_reads: AtomicUsize,
    pub artist_albums: HashMap<String, Vec<RankedAlbum>>,
    /// The artists whose discography was read, one entry a read.
    pub discography_reads: Mutex<Vec<String>>,
    /// The release groups of each album count read.
    pub count_reads: Mutex<Vec<Vec<String>>>,
    /// MusicBrainz's band links, by artist MBID.
    pub band_links: HashMap<String, Vec<BandLink>>,
    /// The artists whose band links were read, one entry a read.
    pub band_link_reads: Mutex<Vec<String>>,
    pub band_links_down: AtomicBool,
    /// The user's Jellyfin artists.
    pub jellyfin_artists: Vec<ArtistRow>,
    pub genres: Vec<(String, i64)>,
    pub genre_reads: AtomicUsize,
    /// ListenBrainz's sitewide fresh releases.
    pub fresh: Vec<FreshRow>,
    /// Sitewide fresh-release reads made so far.
    pub fresh_reads: AtomicUsize,
    pub loved: Vec<LovedTrack>,
    pub loved_reads: AtomicUsize,
    pub tag_artists: Vec<ArtistRow>,
    pub tag_artists_reads: AtomicUsize,
    pub tag_albums: Vec<TagAlbum>,
    /// The user's ListenBrainz weekly exploration playlist.
    pub weekly: Option<WeeklyPlaylist>,
    pub weekly_reads: AtomicUsize,
    /// Release groups of recordings, by recording MBID.
    pub recording_groups: HashMap<String, String>,
    /// When set, MusicBrainz release lookups never answer.
    pub release_lookups_hang: bool,
    pub fresh_down: AtomicBool,
    /// When set, the sitewide fresh releases answer an empty list.
    pub fresh_empty: AtomicBool,
    pub weekly_down: AtomicBool,
    pub similar_down: AtomicBool,
    pub albums_down: AtomicBool,
    /// When set, ListenBrainz sitewide artist chart fails with Unavailable.
    pub sitewide_down: AtomicBool,
    /// When set, ListenBrainz user top albums fails with Unavailable.
    pub user_albums_down: AtomicBool,
    /// When set, the user's Jellyfin most played fails.
    pub jellyfin_down: AtomicBool,
}

type Answer<'a, T> = Read<'a, T>;

fn ok<T: Send + 'static>(value: T) -> Answer<'static, T> {
    Box::pin(async move { Ok(value) })
}

fn down<T: Send + 'static>(cause: &'static str) -> Answer<'static, T> {
    Box::pin(async move { Err(ListeningError::MediaServer(cause.to_owned())) })
}

impl ListeningNetwork for Script {
    fn source(&self) -> SourceContext {
        self.source.clone().unwrap_or_else(|| SourceContext {
            mode: "official".to_owned(),
            id: "official".to_owned(),
            generation: 0,
        })
    }
    fn accounts<'a>(&'a self, _user_id: &'a str) -> BoxFuture<'a, UserMusic> {
        let user = self.user.clone();
        Box::pin(async move { user })
    }
    fn listenbrainz_ready(&self) -> bool {
        true
    }
    fn sitewide_artists(
        &self,
        _r: StatsRange,
        _c: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'_, Vec<ArtistRow>> {
        self.sitewide_artist_reads.fetch_add(1, Ordering::SeqCst);
        if self.sitewide_down.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ListeningError::Provider(ProviderError::Unavailable {
                    provider: "listenbrainz",
                    retry_after: None,
                }))
            });
        }
        ok(self.sitewide_artists.clone())
    }
    fn sitewide_albums(
        &self,
        _r: StatsRange,
        _c: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'_, Vec<ListenedAlbum>> {
        self.sitewide_album_reads.fetch_add(1, Ordering::SeqCst);
        ok(self.sitewide_albums.clone())
    }
    fn user_artists<'a>(
        &'a self,
        _u: &'a str,
        range: StatsRange,
        _c: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<ArtistRow>> {
        let rows = if range == StatsRange::AllTime {
            self.all_time_reads.fetch_add(1, Ordering::SeqCst);
            self.user_artists_all_time.clone()
        } else {
            self.user_artist_reads.fetch_add(1, Ordering::SeqCst);
            self.user_artists.clone()
        };
        ok(rows)
    }
    fn user_albums<'a>(
        &'a self,
        _u: &'a str,
        _r: StatsRange,
        _c: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<ListenedAlbum>> {
        self.user_album_reads.fetch_add(1, Ordering::SeqCst);
        if self.user_albums_down.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ListeningError::Provider(ProviderError::Unavailable {
                    provider: "listenbrainz",
                    retry_after: None,
                }))
            });
        }
        ok(self.user_albums.clone())
    }
    fn scored_similar<'a>(
        &'a self,
        artist: &'a str,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<ScoredSimilarArtist>> {
        self.similar_reads.fetch_add(1, Ordering::SeqCst);
        self.similar_asked.lock().unwrap().push(artist.to_owned());
        if self.similar_down.load(Ordering::SeqCst) {
            return down("similar artists down");
        }
        let rows = self
            .similar
            .get(artist)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                Some(ScoredSimilarArtist {
                    artist_mbid: row.artist.mbid.clone()?,
                    name: Some(row.artist.name.clone()),
                    score: row.score as i64,
                    reference_mbid: Some(artist.to_owned()),
                })
            })
            .collect();
        ok(rows)
    }
    fn artist_listeners<'a>(
        &'a self,
        artists: &'a [String],
        _p: RequestPriority,
    ) -> Answer<'a, HashMap<String, ArtistPopularity>> {
        self.listener_reads.fetch_add(1, Ordering::SeqCst);
        ok(artists
            .iter()
            .filter_map(|id| Some((id.clone(), *self.listeners.get(id)?)))
            .collect())
    }
    fn band_links<'a>(
        &'a self,
        artist: &'a str,
        _p: RequestPriority,
    ) -> Answer<'a, Option<Vec<BandLink>>> {
        self.band_link_reads.lock().unwrap().push(artist.to_owned());
        if self.band_links_down.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ListeningError::Provider(ProviderError::Unavailable {
                    provider: "musicbrainz",
                    retry_after: None,
                }))
            });
        }
        ok(Some(
            self.band_links.get(artist).cloned().unwrap_or_default(),
        ))
    }
    fn discography<'a>(
        &'a self,
        artist: &'a str,
        _p: RequestPriority,
    ) -> Answer<'a, Option<Vec<ReleaseGroupItem>>> {
        self.discography_reads
            .lock()
            .unwrap()
            .push(artist.to_owned());
        if self.albums_down.load(Ordering::SeqCst) {
            return down("artist albums down");
        }
        let groups = self
            .artist_albums
            .get(artist)
            .into_iter()
            .flatten()
            .map(|row| {
                let album = row.album.clone();
                ReleaseGroupItem {
                    id: album.release_group_mbid,
                    title: Some(album.title),
                    primary_type: album.facts.primary_type,
                    secondary_types: album.facts.secondary_types.unwrap_or_default(),
                    first_release_date: album.facts.first_release_date,
                    artist_name: Some(album.artist_name),
                    credited_artist_mbids: album.facts.credited_artist_mbids.unwrap_or_default(),
                }
            })
            .collect();
        ok(Some(groups))
    }
    fn release_group_counts<'a>(
        &'a self,
        groups: &'a [String],
        _p: RequestPriority,
    ) -> Answer<'a, HashMap<String, ReleaseGroupCounts>> {
        self.count_reads.lock().unwrap().push(groups.to_vec());
        ok(self
            .artist_albums
            .values()
            .flatten()
            .filter(|row| groups.contains(&row.album.release_group_mbid))
            .map(|row| {
                let counts = ReleaseGroupCounts {
                    listen_count: Some(row.listen_count),
                    listeners: row.album.facts.listeners.or(Some(row.listen_count)),
                };
                (row.album.release_group_mbid.clone(), counts)
            })
            .collect())
    }
    fn genres<'a>(&'a self, _u: &'a str, _p: RequestPriority) -> Answer<'a, Vec<(String, i64)>> {
        self.genre_reads.fetch_add(1, Ordering::SeqCst);
        ok(self.genres.clone())
    }
    fn sitewide_fresh_releases(&self, _d: u32, _p: RequestPriority) -> Answer<'_, Vec<FreshRow>> {
        self.fresh_reads.fetch_add(1, Ordering::SeqCst);
        if self.fresh_down.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ListeningError::MediaServer(
                    "fresh releases down".to_owned(),
                ))
            });
        }
        if self.fresh_empty.load(Ordering::SeqCst) {
            return ok(Vec::new());
        }
        ok(self.fresh.clone())
    }
    fn loved<'a>(
        &'a self,
        _u: &'a str,
        _c: u32,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<LovedTrack>> {
        self.loved_reads.fetch_add(1, Ordering::SeqCst);
        ok(self.loved.clone())
    }
    fn weekly_playlist<'a>(
        &'a self,
        _id: &'a str,
        _u: &'a str,
        _p: RequestPriority,
    ) -> Answer<'a, Option<WeeklyPlaylist>> {
        self.weekly_reads.fetch_add(1, Ordering::SeqCst);
        if self.weekly_down.load(Ordering::SeqCst) {
            return down("weekly playlist down");
        }
        ok(self.weekly.clone())
    }
    fn recording_groups<'a>(
        &'a self,
        _id: &'a str,
        recordings: &'a [String],
        _p: RequestPriority,
    ) -> Answer<'a, HashMap<String, String>> {
        ok(recordings
            .iter()
            .filter_map(|recording| {
                let group = self.recording_groups.get(recording)?;
                Some((recording.clone(), group.clone()))
            })
            .collect())
    }
    fn tag_albums<'a>(
        &'a self,
        _t: &'a str,
        _l: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<TagAlbum>> {
        ok(self.tag_albums.clone())
    }
    fn tag_artists<'a>(
        &'a self,
        _t: &'a str,
        _l: u32,
        _o: u32,
        _p: RequestPriority,
    ) -> Answer<'a, Vec<ArtistRow>> {
        self.tag_artists_reads.fetch_add(1, Ordering::SeqCst);
        ok(self.tag_artists.clone())
    }
    fn release_group_of<'a>(
        &'a self,
        _r: &'a str,
        _p: RequestPriority,
    ) -> Answer<'a, Option<String>> {
        if self.release_lookups_hang {
            return Box::pin(std::future::pending());
        }
        ok(None)
    }
    fn jellyfin_artists<'a>(
        &'a self,
        _id: &'a str,
        _list: JellyfinList,
        _l: u32,
    ) -> Answer<'a, Vec<ArtistRow>> {
        ok(self.jellyfin_artists.clone())
    }
    fn jellyfin_plays<'a>(&'a self, _id: &'a str, _l: u32) -> Answer<'a, Vec<PlayedArtist>> {
        if self.jellyfin_down.load(Ordering::SeqCst) {
            return down("jellyfin down");
        }
        ok(Vec::new())
    }
}

/// What production discover is built from, over `rig`'s platform and
/// `providers`, with the listening store on the rig's database.
pub fn discover_inputs(rig: &AuthRig, dir: &Path, providers: Providers) -> DiscoverInputs {
    let platform = &rig.platform;
    DiscoverInputs {
        db: platform.db.clone(),
        catalog: LocalCatalog::new(platform.db.clone()),
        http: platform.http.shared().clone(),
        providers: Arc::new(providers),
        listening: crate::common::listening_store(platform),
        youtube_quota_path: dir.join("youtube_quota.json"),
        discover_warmer: false,
        clock: platform.clock.clone(),
        warm: crate::common::bundles::cover_warm_at(&platform.db, platform.clock.clone()),
        covers: crate::common::bundles::covers_at(platform),
        jobs: JobQueue::new(platform.db.clone(), platform.clock.clone()),
        download_readiness: Arc::new(NoDownloadSource),
        remotes: Arc::new(remotes_resolver(platform)),
        playback: crate::common::playback_store(platform),
        history: crate::common::history_store(platform),
        sound: droppedneedle_library::sound::SoundSearch::new(
            platform.db.clone(),
            rig.config.live(),
        ),
        collections: crate::common::bundles::collections_at(platform).wired(),
        timezone: droppedneedle_catalog::year::ServerZone::utc(),
        facts: Arc::new(KeptFacts::new(platform.db.clone(), platform.clock.clone())),
        events: platform.events.clone(),
    }
}

/// Discover's services as the production builder wires them over `rig`'s
/// platform and `providers`, with the listening network `script` swaps
/// in. Calling it again over the same rig is a restart.
pub fn discover_deps(
    rig: &AuthRig,
    dir: &Path,
    providers: Providers,
    script: impl FnOnce(&mut Arc<dyn ListeningNetwork>),
) -> DiscoverDeps {
    let inputs = discover_inputs(rig, dir, providers);
    let mut network = live_network(&inputs, &rig.config);
    script(&mut network);
    deps_over(inputs, &rig.config, network)
}

/// Closed-provider [`DiscoverDeps`] backed by an empty [`Script`].
pub fn deps(rig: &AuthRig, dir: &Path) -> DiscoverDeps {
    deps_with(rig, dir, Arc::new(Script::default()))
}

/// Closed-provider [`DiscoverDeps`] backed by `script`.
pub fn deps_with(rig: &AuthRig, dir: &Path, script: Arc<Script>) -> DiscoverDeps {
    discover_deps(rig, dir, Providers::closed(), move |slot| *slot = script)
}

/// Discover's routes over `deps`, signed in as `user`.
pub fn routes_for(deps: &DiscoverDeps, user: &str) -> Router {
    let router = droppedneedle_catalog::discover::routes()
        .with_state(deps.clone())
        .into_router();
    with_test_principal(
        router,
        test_principal(
            user,
            Role::User,
            &format!("sess-{user}"),
            SessionKind::Standard,
        ),
    )
}

/// Discover's routes over `deps`, signed in as `user-1`.
pub fn discover_routes(deps: DiscoverDeps) -> Router {
    routes_for(&deps, USER)
}

/// A paired `AuthRig` + `ScratchDir` for Discover tests.
pub async fn auth_rig(tag: &str) -> (AuthRig, ScratchDir) {
    (AuthRig::new(tag).await, ScratchDir::new(tag))
}

/// The fresh releases' reads over a network that has none, for a `Due`
/// that queues no feed read worth making.
pub fn fresh_feed(platform: &Platform) -> FreshFeedReads {
    FreshFeedReads::new(
        Arc::new(Script::default()),
        Providers::closed().cache,
        KeptFacts::new(platform.db.clone(), platform.clock.clone()),
    )
}

/// What queues Discover's work, with the warm cycle `enabled`.
pub fn due(rig: &AuthRig, enabled: bool) -> Due {
    let (db, clock) = (rig.platform.db.clone(), rig.platform.clock.clone());
    Due::new(
        db.clone(),
        JobQueue::new(db.clone(), clock.clone()),
        clock.clone(),
        enabled,
        (
            FactJobs::new(KeptFacts::new(db, clock), Arc::new(Script::default())).due(),
            crate::common::history_store(&rig.platform),
            fresh_feed(&rig.platform),
        ),
    )
}

/// How many queued jobs `user` has of `kind`, clearing that kind's jobs.
pub fn queued_count(db: &Db, kind: &str, user: &str) -> i64 {
    let queued: i64 = db.one(
        "SELECT COUNT(*) FROM durable_jobs WHERE kind = ?1 AND idempotency_key = ?2 \
         AND state = 'queued'",
        [kind, user],
    );
    db.exec("DELETE FROM durable_jobs WHERE kind = ?1", [kind]);
    queued
}

/// Whether `user`'s job of `kind` is queued, clearing that kind's jobs.
pub fn queued(db: &Db, kind: &str, user: &str) -> bool {
    queued_count(db, kind, user) > 0
}

/// Whether a visit by Ada (`user-1`) now queues a job of `kind`.
pub async fn due_on_visit(rig: &AuthRig, kind: &str) -> bool {
    let db = &rig.platform.db;
    db.exec("DELETE FROM durable_jobs WHERE kind = ?1", [kind]);
    due(rig, false).visit(USER).await;
    queued(db, kind, USER)
}

/// Whether a visit by Ada now queues her pool build.
pub async fn pool_due(rig: &AuthRig) -> bool {
    due_on_visit(rig, "discover.pool").await
}

/// Run the pool job once for `user`.
pub async fn build_pool(deps: &DiscoverDeps, user: &str) {
    deps.pool
        .run_once(user, |_| Ok(()))
        .await
        .expect("the pool job runs");
}

/// Run the taste job once for `user`.
pub async fn build_taste(deps: &DiscoverDeps, user: &str) {
    deps.taste
        .run_once(user, |_| Ok(()))
        .await
        .expect("the taste job runs");
}

/// Run the mixes job once for `user`.
pub async fn build_mixes(deps: &DiscoverDeps, user: &str) {
    deps.mixes
        .run_once(user, |_| Ok(()))
        .await
        .expect("mixes built");
}

/// Run the weekly set job once for `user`.
pub async fn build_weekly(deps: &DiscoverDeps, user: &str) {
    deps.weekly
        .run_once(user, |_| Ok(()))
        .await
        .expect("the weekly set job runs");
}

/// Ada's stored pool release groups, in rank order.
pub fn stored(db: &Db) -> Vec<String> {
    db.column(
        "SELECT release_group_mbid_lower FROM catalog_discover_candidates \
         WHERE user_id = 'user-1' ORDER BY rank",
        [],
    )
}

/// Ada's stored pool release groups and kinds, in rank order.
pub fn stored_kinds(db: &Db) -> Vec<(String, String)> {
    db.rows(
        "SELECT release_group_mbid_lower, kind FROM catalog_discover_candidates \
         WHERE user_id = 'user-1' ORDER BY rank",
        [],
    )
}

/// Toggle sound analysis in `rig.config`.
pub fn sound_on(rig: &AuthRig, on: bool) {
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: on,
            sound_analysis_paused: false,
        })
        .expect("sound analysis saved");
}

/// Unit vector pointing at `degrees` in the `(0, 1)` plane (200 f32s).
pub fn vec_at_f32(degrees: f64) -> Vec<f32> {
    let radians = degrees.to_radians();
    let mut vector = vec![0.0f32; 200];
    vector[0] = radians.cos() as f32;
    vector[1] = radians.sin() as f32;
    vector
}

/// [`vec_at_f32`] encoded as little-endian bytes.
pub fn vec_at(degrees: f64) -> Vec<u8> {
    vec_at_f32(degrees)
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Keep, as the refresh job would have, every similar-artists list and
/// count `script` answers and the album list of every artist it names, so
/// a build reads them.
pub async fn keep_facts_of(rig: &AuthRig, script: Arc<Script>) {
    let seeds: Vec<String> = script.similar.keys().cloned().collect();
    let mut artists: Vec<String> = script
        .similar
        .values()
        .flatten()
        .filter_map(|row| row.artist.mbid.clone())
        .chain(script.artist_albums.keys().cloned())
        .chain(seeds.iter().cloned())
        .chain(
            script
                .user_artists
                .iter()
                .filter_map(|row| row.mbid.clone()),
        )
        .collect();
    artists.sort();
    artists.dedup();
    let listening = ListeningData::new(
        script,
        Providers::closed().cache,
        KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone()),
    );
    let ask = Ask::person();
    listening
        .similar_artists_each(USER, &seeds, 100, &ask)
        .await;
    for artist in &artists {
        let _ = listening.artist_albums(USER, artist, 100, &ask).await;
    }
}

/// Send one request to `app`, returning status and parsed JSON (`Value::Null`
/// when empty or non-JSON).
pub async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).expect("request builds"))
        .await
        .expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body reads");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `GET uri` expecting `200 OK`, returning its JSON body.
pub async fn get_ok(app: &Router, uri: &str) -> Value {
    let (status, body) = call(app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// The content of section `key` on `page`, and its state object without `zone`
/// (`Value::Null` when plainly built).
pub fn section<'a>(page: &'a Value, key: &str) -> (&'a Value, Value) {
    let content = page["sections"]
        .as_array()
        .and_then(|sections| sections.iter().find(|section| section["key"] == key))
        .map_or(&Value::Null, |section| &section["content"]);
    let mut state = page["section_states"]
        .as_array()
        .and_then(|states| states.iter().find(|state| state["key"] == key))
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(state) = state.as_object_mut() {
        state.remove("zone");
    }
    (content, state)
}

/// The user's saved discover page, once no build is running.
pub async fn settled_page(content: &LiveContent, user: &str, app: &Router, what: &str) -> Value {
    tokio::time::timeout(crate::common::PATIENCE, async {
        let mut rechecked = false;
        loop {
            let (_, page) = call(app, "GET", "/api/v3/discover", None).await;
            if page["refreshing"] == false && page["generated_at"].is_number() {
                return page;
            }
            if page["refreshing"] == true {
                content.wait_discover_idle(user).await;
                rechecked = false;
            } else if !rechecked {
                // A fast build can complete between `cache.load` and `cache.building`
                // inside `GET /api/v3/discover`; one recheck reads the saved page.
                content.wait_discover_idle(user).await;
                rechecked = true;
            } else {
                panic!("discover page settled without a build ({what}): {page}");
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never happened: {what}"))
}

/// The page once a build newer than `before` has landed and settled.
pub async fn page_after(
    content: &LiveContent,
    user: &str,
    app: &Router,
    before: &Value,
    what: &str,
) -> Value {
    tokio::time::timeout(crate::common::PATIENCE, async {
        let mut rechecked = false;
        loop {
            let (_, page) = call(app, "GET", "/api/v3/discover", None).await;
            if page["refreshing"] == false
                && page["generated_at"].is_number()
                && page["generated_at"] != before["generated_at"]
            {
                return page;
            }
            if page["refreshing"] == true {
                content.wait_discover_idle(user).await;
                rechecked = false;
            } else if !rechecked {
                content.wait_discover_idle(user).await;
                rechecked = true;
            } else {
                panic!("discover page settled without advancing past before ({what}): {page}");
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never happened: {what}"))
}

/// Ask `check` after every commit to `db` until it answers, with a short
/// fallback poll so in-memory completions right after a commit cannot stall.
pub async fn after_commits<T, F, Fut>(db: &Db, what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let mut commits = db.commits();
    let deadline = tokio::time::Instant::now() + crate::common::PATIENCE;
    loop {
        commits.borrow_and_update();
        if let Some(found) = check().await {
            return found;
        }
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            panic!("never happened: {what}");
        };
        let poll = remaining.min(Duration::from_millis(50));
        tokio::select! {
            changed = commits.changed() => changed.expect("the database is open"),
            () = tokio::time::sleep(poll) => {}
        }
    }
}

/// Execute `sql` in one foreground write transaction.
pub async fn insert(db: &Db, sql: String) {
    db.write(Lane::Foreground, "test.seed", move |tx| {
        tx.execute_batch(&sql)?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed rows");
}

/// Seed the default user `user-1` (Ada).
pub async fn seed_user(db: &Db) {
    insert(db, USER_ONE.to_owned()).await;
}

/// `user` was last seen at `at_ms`: their one session was used then.
pub async fn seen_at(db: &Db, user: &str, at_ms: i64) {
    let user = user.to_owned();
    let end = at_ms + 365 * DAY;
    db.write(Lane::Foreground, "test.seen", move |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
             VALUES (?1, ?1, 'user', 0)",
            [&user],
        )?;
        tx.execute(
            "INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at, \
             last_seen_at, revoked) VALUES (?1, ?1, ?1, 0, ?2, ?3, 0) \
             ON CONFLICT (id) DO UPDATE SET last_seen_at = excluded.last_seen_at",
            rusqlite::params![user, end, at_ms],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seen");
}

/// `user` was seen now: a session of theirs was used.
pub async fn seen_now(rig: &AuthRig, user: &str) {
    seen_at(&rig.platform.db, user, rig.clock().now_ms()).await;
}

/// The library holds `groups`: one album with a file for each.
pub async fn own(db: &Db, groups: &[String]) {
    let mut seed = String::from(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a1', 'Someone', 'someone', 'group', 1, 1);",
    );
    for (n, group) in groups.iter().enumerate() {
        seed.push_str(&format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('al{n}', 'r1', 'g{n}', 'Owned', 'owned', 'a1', 'automatic', 1, 1); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('al{n}', 'musicbrainz', '{group}', 'manual', 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t{n}', 'al{n}', 'r1', '/music/t{n}.flac', \
             't{n}.flac', 'h{n}', 1, 1, 's{n}', 'Song', 'song', 'Owned', 'owned', 'flac', \
             'indexed', 'scan', 1, 'automatic');"
        ));
    }
    insert(db, seed).await;
}

/// A library artist row plus its MusicBrainz external identity.
pub fn library_artist(id: &str, name: &str, mbid: &str, kind: &str) -> String {
    format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('{id}', '{name}', lower('{name}'), '{kind}', 1, 1); \
         INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('{id}', 'musicbrainz', '{mbid}', 'manual', 1);"
    )
}

/// `count` plays by `user` of local artist `artist`, one minute apart at `at`.
pub fn plays(user: &str, artist: &str, count: usize, at: i64) -> String {
    (0..count)
        .map(|n| {
            format!(
                "INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
                 artist_name, played_at) VALUES ('{user}-{artist}-{n}-{at}', '{user}', '{artist}', \
                 'Song', 'Someone', {});",
                at - MINUTE * n as i64
            )
        })
        .collect()
}

/// `count` imported listens for `user` of `artist` (`name`), one minute apart
/// starting at `at` (step `-MINUTE * n`), with `imported_at`.
pub fn listens(
    user: &str,
    artist: &str,
    name: &str,
    count: i64,
    at: i64,
    imported_at: i64,
) -> String {
    (0..count)
        .map(|n| {
            format!(
                "INSERT INTO media_imported_listens (user_id, listened_at, artist_mbid, \
                 artist_name, track_name, imported_at) VALUES ('{user}', {}, '{artist}', \
                 '{name}', 'Song {n}', {imported_at});",
                at - MINUTE * n
            )
        })
        .collect()
}

/// One fetch row: the fact answered `outcome` at `at`.
pub fn fetched(artist: &str, kind: &str, source: &str, outcome: &str, at: i64) -> String {
    format!(
        "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at, \
         failures, due_at, read_at) VALUES ('{artist}', '{kind}', '{source}', '{outcome}', {at}, \
         0, {due}, {at}) ON CONFLICT (artist_mbid, kind, source) DO UPDATE SET \
         outcome = excluded.outcome, fetched_at = excluded.fetched_at, wanted_at = NULL, \
         want_order = NULL;",
        due = at + 30 * DAY
    )
}

/// `seed`'s kept labs list, `neighbours` best first by their raw score.
pub fn list(seed: &str, neighbours: &[(String, f64)], at: i64) -> String {
    let mut rows: String = neighbours
        .iter()
        .enumerate()
        .map(|(rank, (neighbour, score))| {
            format!(
                "INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, \
                 neighbour_mbid, neighbour_name, score) VALUES ('{seed}', 'listenbrainz_labs', \
                 {rank}, '{neighbour}', 'Artist {}', {score});",
                &neighbour[..8]
            )
        })
        .collect();
    rows += &fetched(seed, "neighbours", "listenbrainz_labs", "found", at);
    rows
}

/// `artist`'s kept listener count.
pub fn counted(artist: &str, listeners: i64, at: i64) -> String {
    format!(
        "INSERT INTO catalog_artist_listeners (artist_mbid, listeners, listens) \
         VALUES ('{artist}', {listeners}, {listeners});"
    ) + &fetched(artist, "listeners", "listenbrainz", "found", at)
}

/// One kept album row: its release group, primary type, secondary types
/// and credited artists (both JSON) and listeners.
pub struct Album<'a> {
    pub group: &'a str,
    pub primary: &'a str,
    pub secondary: &'a str,
    pub credited: String,
    pub listeners: i64,
}

/// `artist`'s kept album list, counted; "nothing there" when `albums` is empty.
pub fn albums(artist: &str, albums: &[Album<'_>], at: i64) -> String {
    let mut rows: String = albums
        .iter()
        .enumerate()
        .map(|(position, album)| {
            format!(
                "INSERT INTO catalog_artist_albums (artist_mbid, release_group_mbid, position, \
                 title, artist_name, primary_type, secondary_types, first_release_date, \
                 credited_artist_mbids, listeners, listens) VALUES ('{artist}', '{group}', \
                 {position}, 'Title of {group}', 'Credit of {group}', '{primary}', \
                 '{secondary}', '2016', '{credited}', {listeners}, {listeners});",
                group = album.group,
                primary = album.primary,
                secondary = album.secondary,
                credited = album.credited,
                listeners = album.listeners,
            )
        })
        .collect();
    let outcome = if albums.is_empty() { "none" } else { "found" };
    rows += &fetched(artist, "albums", "musicbrainz", outcome, at);
    rows += &fetched(artist, "album_counts", "listenbrainz", "found", at);
    rows
}

pub fn album<'a>(
    group: &'a str,
    primary: &'a str,
    secondary: &'a str,
    credited: &[&str],
) -> Album<'a> {
    Album {
        group,
        primary,
        secondary,
        credited: serde_json::to_string(credited).expect("ids"),
        listeners: 500,
    }
}

/// One `catalog_taste_builds` row (with optional `history_from_at` / `history_to_at`).
pub fn taste_build_sql(
    user: &str,
    built_at: i64,
    plays: i64,
    imported: i64,
    artists_played: usize,
    seeds: usize,
    history: (Option<i64>, Option<i64>),
) -> String {
    let opt = |v: Option<i64>| v.map_or_else(|| "NULL".to_owned(), |n| n.to_string());
    format!(
        "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
         imported_listens_counted, artists_played, seeds, history_from_at, history_to_at, \
         incomplete) VALUES ('{user}', {built_at}, {plays}, {imported}, {artists_played}, \
         {seeds}, {from}, {to}, 0);",
        from = opt(history.0),
        to = opt(history.1),
    )
}

/// One `catalog_taste_groups` row.
pub fn taste_group_sql(
    user: &str,
    group_no: i64,
    anchor_mbid: &str,
    anchor_name: &str,
    share: f64,
) -> String {
    format!(
        "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, \
         anchor_name, share, recent_share, trend) VALUES ('{user}', {group_no}, \
         '{anchor_mbid}', '{anchor_name}', {share}, {share}, 'steady');"
    )
}

/// One `catalog_taste_artists` row (`group_no = Some(g)` marks `is_seed = 1`).
pub fn taste_artist_sql(
    user: &str,
    mbid: &str,
    name: &str,
    plays: i64,
    imported: i64,
    weight: f64,
    group_no: Option<i64>,
) -> String {
    match group_no {
        Some(group) => format!(
            "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
             plays, imported_listens, months_active, weight, is_seed, group_no) \
             VALUES ('{user}', '{mbid}', '{mbid}', '{name}', {plays}, {imported}, 1, \
             {weight}, 1, {group});"
        ),
        None => format!(
            "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
             plays, imported_listens, months_active, weight, is_seed) \
             VALUES ('{user}', '{mbid}', '{mbid}', '{name}', {plays}, {imported}, 1, \
             {weight}, 0);"
        ),
    }
}

/// One album of a scripted pool: its release group, its artist and the
/// seed whose labs list leads to it.
pub type Pooled<'a> = (String, String, &'a str);

/// `user`'s taste build of `seeds` (id, name) in one group, and their pool
/// of `albums` in rank order, each found through its seed's labs list.
pub fn pool_of(user: &str, seeds: &[(&str, &str)], albums: &[Pooled<'_>]) -> String {
    let (n, found) = (seeds.len(), albums.len());
    let anchor = seeds.first().map_or("", |seed| seed.0);
    let mut rows = taste_build_sql(user, 1, 10, 0, n, n, (None, None))
        + &taste_group_sql(user, 0, anchor, "Anchor", 1.0)
        + &format!(
            "INSERT INTO catalog_discover_pool_builds (user_id, built_at, incomplete, waiting_for, \
             seeds_used, neighbours_found, known_left_out, hubs_left_out, artists_ranked, \
             artists_without_album, new_artist_candidates, source_pick_candidates, gap_candidates, \
             shelf_candidates, fresh_candidates, thread_candidates) \
             VALUES ('{user}', 1, 0, '[]', {n}, {found}, 0, NULL, {found}, 0, {found}, 0, 0, 0, 0, 0);"
        );
    for (seed, name) in seeds {
        rows += &taste_artist_sql(user, seed, name, 5, 0, 1.0, Some(0));
    }
    for (rank, (group, by, seed)) in albums.iter().enumerate() {
        let name = seeds
            .iter()
            .find(|(id, _)| id == seed)
            .map_or("", |(_, name)| *name);
        rows += &format!(
            "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, rank, \
             kind, title, artist_mbid, artist_name, credited_artist_mbids, support, group_no, \
             group_support) VALUES ('{user}', '{group}', {rank}, 'new_artist', 'Album {rank}', \
             '{by}', 'Artist {rank}', '[\"{by}\"]', 1.0, 0, 1.0); \
             INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
             path_no, kind, source, artist_mbid, artist_name, artist_plays, artist_weight, \
             artist_albums_owned, link_strength, link_rank, link_of, named_by_labs) \
             VALUES ('{user}', '{group}', 0, 'seed', 'listenbrainz_labs', \
             '{seed}', '{name}', 5, 1.0, 0, 1.0, 1, 10, 1);"
        );
    }
    rows
}
