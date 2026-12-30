//! Shared test doubles: a fixed-id generator proving the trait seam, the
//! whole app for journeys, the auth rig with its test sign-in layer, and a
//! scratch directory that removes itself.

// Each test binary uses part of this module.
#![allow(dead_code, unused_imports)]

pub mod acquire;
mod app;
pub mod app_passwords;
pub mod auth;
pub mod auth_fakes;
pub mod bundles;
pub mod compat;
pub mod library;
pub mod logs;
pub mod platform;
pub mod plugin_fakes;
pub mod probe;
pub mod replay;
pub mod sources;

pub use app::{Login, TestApp};
pub use platform::TestPlatform;
pub use probe::Probe;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header::RETRY_AFTER};
use droppedneedle_kernel::{http_client::HttpClientFactory, ids::IdGenerator};

/// The longest a test waits for something the app does in its own time.
/// Every wait returns the moment what it waits for is seen, so a fast host
/// never comes near this; it only bounds a wait on a host loaded enough to
/// make a minute-long step plausible.
pub const PATIENCE: Duration = Duration::from_secs(120);

/// Fixed id used across tests. A valid UUID so id-format assertions hold.
pub const FIXED_ID: &str = "123e4567-e89b-12d3-a456-426614174000";

/// Fake id generator returning one fixed value.
#[derive(Debug, Clone)]
pub struct FixedIdGenerator {
    id: String,
}

impl FixedIdGenerator {
    pub fn new(id: &str) -> Self {
        Self { id: id.to_owned() }
    }
}

impl IdGenerator for FixedIdGenerator {
    fn new_id(&self) -> String {
        self.id.clone()
    }
}

fn test_http() -> HttpClientFactory {
    HttpClientFactory::new().expect("test client factory builds")
}

/// A fresh directory under the system temp dir, removed with everything in
/// it when dropped. Wraps [`droppedneedle_kernel::test_support::ScratchDir`]
/// for infallible test setup.
#[derive(Debug)]
pub struct ScratchDir(droppedneedle_kernel::test_support::ScratchDir);

impl ScratchDir {
    /// Create `<tmp>/dn-it-<tag>-<pid>-<seq>-<uuid>`.
    pub fn new(tag: &str) -> Self {
        Self(
            droppedneedle_kernel::test_support::ScratchDir::new(&format!("it-{tag}"))
                .expect("scratch dir creates"),
        )
    }
}

impl std::ops::Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        self.0.as_ref()
    }
}

/// A file a test made or a fixture, read beneath its own folder: the
/// folders tests read hold no links.
pub fn track_file(path: &Path) -> droppedneedle_library::tags::TrackFile<'_> {
    let folder = path.parent().expect("a file has a folder");
    droppedneedle_library::tags::TrackFile::new(folder, path)
}

/// `router` under the request wrapper: minted UUID request ids and the 5xx
/// boundary with default compat error framing, for a test that serves its own
/// routes without booting [`TestApp`].
pub fn request_scope(router: axum::Router) -> axum::Router {
    let boundary = droppedneedle::middleware::Boundary::new(
        Arc::new(droppedneedle_kernel::ids::UuidGenerator),
        Arc::new(|| None),
        |path, head, query, status, retry_after| {
            droppedneedle_compat::http::server_error_response(
                path,
                head,
                query,
                status,
                retry_after,
                &droppedneedle_compat::subsonic::Settings::default(),
            )
        },
    );
    router.layer(axum::middleware::from_fn_with_state(
        boundary,
        droppedneedle::middleware::request_scope,
    ))
}

/// Wait for something the app does in its own time. `check` is asked
/// again and again until it answers, for up to [`PATIENCE`]; `what`
/// names the wait if it never does.
pub async fn until<T, F>(what: &str, mut check: impl FnMut() -> F) -> T
where
    F: std::future::Future<Output = Option<T>>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = check().await {
            return found;
        }
        assert!(Instant::now() < deadline, "never happened: {what}");
        // Slower than the request limiter refills, so a check may ask
        // the app each time round.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Ask again while the app answers busy (503 with `Retry-After`), waiting
/// as long as it says, the way a client does. A busy answer means the
/// request was not carried out, so asking again is safe. For the requests
/// a test only needs to get through, such as signing in, on a host slow
/// enough that a pooled connection takes longer than its limit to free.
pub async fn through_busy<T, F>(mut ask: impl FnMut() -> F) -> (StatusCode, HeaderMap, T)
where
    F: std::future::Future<Output = (StatusCode, HeaderMap, T)>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        let answer = ask().await;
        let retry_after = answer
            .1
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
            .map(Duration::from_secs);
        let Some(wait) = retry_after.filter(|wait| {
            answer.0 == StatusCode::SERVICE_UNAVAILABLE && Instant::now() + *wait < deadline
        }) else {
            return answer;
        };
        tokio::time::sleep(wait).await;
    }
}

/// Run `sql`, which breaks the schema (a table renamed away so a store read
/// fails), as one job write. A rename re-parses the whole schema, which can
/// outrun even the job budget on a loaded host; that write rolled back, so
/// it runs again.
pub async fn break_schema(db: &droppedneedle_kernel::db::Db, sql: &'static str) {
    use droppedneedle_kernel::db::{DbError, Lane};
    let deadline = Instant::now() + PATIENCE;
    loop {
        let written = db
            .write(Lane::Background, "test.break", move |tx| {
                tx.execute_batch(sql)?;
                Ok::<_, DbError>(())
            })
            .await;
        match written {
            Ok(()) => return,
            Err(DbError::TxTimeout { .. } | DbError::Busy { .. }) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("the schema breaks: {error}"),
        }
    }
}

/// Write a private copy of the migrated database to `path`, which must not
/// exist yet. The migrations run once per test binary, not once per test.
/// The library view of account `user_id` on the whole library: what a
/// person reads with nothing removed.
pub fn whole_view(user_id: &str) -> droppedneedle_catalog::local::view::LibraryView {
    droppedneedle_catalog::local::view::LibraryView::mine(
        &droppedneedle_auth::Principal::acting_for(
            user_id,
            droppedneedle_auth::Role::User,
            droppedneedle_auth::LibrarySetting::WHOLE,
            None,
        ),
    )
}

pub fn migrated_db(path: &Path) {
    droppedneedle_kernel::test_support::template::copy_to(path).expect("migrated database copies");
}

/// A private migrated database file, to probe with [`Probe`]. Hold the
/// guard: dropping it removes the file.
pub fn migrated_file(tag: &str) -> (PathBuf, ScratchDir) {
    let dir = ScratchDir::new(tag);
    let path = dir.join("app.db");
    migrated_db(&path);
    (path, dir)
}

/// Open `config` with short backoff while the database reports busy,
/// bounded by [`PATIENCE`].
pub async fn open_runtime_patient(
    config: &droppedneedle_kernel::db::DbConfig,
) -> droppedneedle_kernel::db::DbRuntime {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match droppedneedle_kernel::db::open_runtime(config).await {
            Ok(runtime) => return runtime,
            Err(error) if busy_open(&error) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("runtime opens: {error}"),
        }
    }
}

/// The production runtime on a fresh migrated database at `path`, with
/// patient limits: a write or read waits up to a minute for its turn and a
/// write may run that long, so a loaded host slows a test instead of
/// answering `Busy`. A test that checks a limit opens its own runtime.
pub async fn scratch_runtime(path: &Path) -> droppedneedle_kernel::db::DbRuntime {
    use droppedneedle_kernel::db::{DbConfig, LaneLimits, TEST_PATIENCE};

    migrated_db(path);
    let config = DbConfig::new(
        path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_lane_limits(LaneLimits::patient())
    .with_read_wait(TEST_PATIENCE);
    open_runtime_patient(&config).await
}

/// Whether opening a database failed only because it was busy: a lock
/// held. Nothing was started yet, so opening again is safe.
pub fn busy_open(error: &droppedneedle_kernel::db::DbError) -> bool {
    use droppedneedle_kernel::db::{DbError, rusqlite_is_busy};
    match error {
        DbError::Busy { .. } => true,
        DbError::Rusqlite(error) => rusqlite_is_busy(error),
        _ => false,
    }
}

/// A started loop supervisor over a fresh scratch runtime. Hold the guard:
/// dropping it removes the database.
pub async fn scratch_supervisor(
    tag: &str,
) -> (
    droppedneedle_kernel::jobs::Supervisor,
    droppedneedle_kernel::db::DbRuntime,
    ScratchDir,
) {
    let dir = ScratchDir::new(tag);
    let runtime = scratch_runtime(&dir.join("app.db")).await;
    let supervisor = droppedneedle_kernel::jobs::Supervisor::new(
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        droppedneedle_kernel::jobs::CancellationToken::new(),
    );
    (supervisor, runtime, dir)
}

/// Wait for the entry of loop `name` to satisfy `check`, and return it.
/// Ticks may run on blocking threads, so the bound is wall-clock time; the
/// wait yields instead of sleeping, so a paused clock does not move while
/// it waits.
pub async fn loop_row(
    supervisor: &droppedneedle_kernel::jobs::Supervisor,
    name: &str,
    check: impl Fn(&droppedneedle_kernel::jobs::LoopRecord) -> bool,
) -> droppedneedle_kernel::jobs::LoopRecord {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let rows = supervisor.loops();
        if let Some(row) = rows.into_iter().find(|row| row.name == name && check(row)) {
            return row;
        }
        assert!(Instant::now() < deadline, "loop {name} never matched");
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The playback store over `platform`, as bootstrap builds it once for the
/// catalog and the media bundle to share.
pub fn playback_store(
    platform: &droppedneedle_kernel::platform::Platform,
) -> std::sync::Arc<droppedneedle_media::playback::sqlite::PlaybackStore> {
    std::sync::Arc::new(droppedneedle_media::playback::sqlite::PlaybackStore::new(
        platform.db.clone(),
        platform.ids.clone(),
        listening_store(platform),
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            platform.db.clone(),
            platform.clock.clone(),
        ),
    ))
}

/// The listening history store over `platform`, as bootstrap builds it,
/// with every provider closed. Its rows are in the database, so two built
/// over one platform agree.
pub fn history_store(
    platform: &droppedneedle_kernel::platform::Platform,
) -> std::sync::Arc<droppedneedle_media::history::HistoryStore> {
    std::sync::Arc::new(droppedneedle_media::history::HistoryStore::new(
        platform,
        droppedneedle_media::history::HistoryParts {
            jobs: droppedneedle_kernel::jobs::queue::JobQueue::new(
                platform.db.clone(),
                platform.clock.clone(),
            ),
            job_clock: platform.clock.clone(),
            listening: listening_store(platform),
            listenbrainz: droppedneedle_providers::Providers::closed().listenbrainz,
            budget: std::sync::Arc::new(droppedneedle_catalog::discover::facts::KeptFacts::new(
                platform.db.clone(),
                platform.clock.clone(),
            )),
        },
    ))
}

/// The listening store over `platform`, as bootstrap builds it.
pub fn listening_store(
    platform: &droppedneedle_kernel::platform::Platform,
) -> droppedneedle_media::playback::listening::ListeningStore {
    droppedneedle_media::playback::listening::ListeningStore::new(
        platform.db.clone(),
        platform.crypto.clone(),
        platform.clock.clone(),
    )
}

/// Reads inputs for production-shaped rigs over `platform`: covers and the
/// YouTube quota under its app folder and the listening store on its
/// database. Nothing dials out unless a test asks for a cover or a chart.
pub fn catalog_inputs(
    platform: &droppedneedle_kernel::platform::Platform,
) -> droppedneedle_catalog::wiring::CatalogInputs {
    let http = test_http();
    let dir = &platform.config.root_app_dir;
    droppedneedle_catalog::wiring::CatalogInputs {
        covers_dir: dir.join("covers"),
        cover_cache_max_bytes: Some(16 * 1024 * 1024),
        http: http.shared().clone(),
        providers: Arc::new(droppedneedle_providers::Providers::closed()),
        listening: listening_store(platform),
        youtube_quota_path: dir.join("youtube_quota.json"),
        discover_warmer: false,
    }
}

/// Every outside service with a fixed address on the discard port, where
/// nothing listens, and no ffmpeg, so nothing transcodes.
pub fn closed_outbound() -> droppedneedle::bootstrap::Outbound {
    outbound_at("http://127.0.0.1:9")
}

/// Every outside service with a fixed address at its own path under one
/// origin.
pub fn outbound_at(origin: &str) -> droppedneedle::bootstrap::Outbound {
    let at = |path: &str| format!("{origin}/{path}");
    droppedneedle::bootstrap::Outbound {
        listenbrainz: at("listenbrainz"),
        listenbrainz_labs: at("listenbrainz-labs"),
        lastfm: at("lastfm/"),
        audiodb: at("audiodb"),
        wikidata: at("wikidata"),
        wikipedia: at("wikipedia-{lang}"),
        commons: at("commons"),
        itunes: at("itunes/search"),
        cover_art_archive: at("coverart"),
        discogs: at("discogs"),
        lrclib: at("lrclib"),
        github_releases: at("releases"),
        github_api: at("github"),
        github_codeload: at("codeload"),
        youtube: at("youtube"),
        youtube_oembed: at("youtube-oembed"),
        acoustid: at("acoustid"),
        pwned_passwords: at("pwned/range/"),
        soundiiz: at("soundiiz/go/import-playlist"),
        sonos_control: at("sonos-control"),
        sonos_login: at("sonos-login"),
        plex_tv: at("plex"),
        spotify_api: at("spotify"),
        spotify_links: at("spotify-links"),
        spotify_accounts: at("spotify-accounts"),
        spotify_cover_cdn: Some(at("spotify-cdn")),
        ticketmaster: at("ticketmaster"),
        skiddle: at("skiddle"),
        jambase: at("jambase"),
        geocoding: at("geocoding"),
        musicbrainz: at("musicbrainz"),
        brainzmash: at("brainzmash"),
        identify_providers: droppedneedle::bootstrap::Port::live(),
        contribution_providers: droppedneedle::bootstrap::Port::live(),
        ffmpeg: None,
        // Closed: the discard port answers nothing.
        setup_candidates: droppedneedle::setup::SetupCandidates::all_at("http://127.0.0.1:9"),
        setup_mounts: Vec::new(),
    }
}

/// The committed program that stands in for ffmpeg: it checks the shape of
/// the transcode command and answers one line,
/// `ffmpeg stand-in: <muxer> <bitrate>`.
pub fn ffmpeg_stand_in() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testkit/ffmpeg/ffmpeg")
}

/// The settings of the server `config` describes, while it is stopped:
/// its database (a migrated copy is placed first when there is none) and
/// its key (minted when there is none), as the server's first start
/// would leave them.
pub fn app_settings(
    config: &droppedneedle_kernel::config::AppConfig,
) -> droppedneedle_kernel::runtime_config::ConfigStore {
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, LegacyConfig};
    std::fs::create_dir_all(config.config_dir()).expect("config dir creates");
    std::fs::create_dir_all(&config.cache_dir).expect("cache dir creates");
    if !config.library_db_path.exists() {
        migrated_db(&config.library_db_path);
    }
    let (crypto, _) = Crypto::load_or_generate(&config.config_dir()).expect("key loads");
    let db = droppedneedle_kernel::db::Db::open_for_tests(&config.library_db_path)
        .expect("database opens");
    ConfigStore::open_blocking(
        db,
        crypto,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        &LegacyConfig::None,
    )
    .expect("settings open")
}

/// A settings store over its own database in `dir`, with a fixed test key.
/// A `config.json` the test wrote in `dir` first is copied in, as at a
/// first start. Calling it again on the same `dir` reopens the same rows.
pub fn config_store(dir: &Path) -> Arc<droppedneedle_kernel::runtime_config::ConfigStore> {
    Arc::new(
        droppedneedle_kernel::runtime_config::ConfigStore::scratch(
            dir,
            droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32])
                .expect("test key"),
        )
        .expect("config store opens"),
    )
}
