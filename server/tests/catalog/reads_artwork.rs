//! Cover art over a scratch catalog: the scan's art sweep, the local-first
//! order, and the disk cache in front of the Cover Art Archive.

use crate::common::Probe;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::artwork::covers::{self, CoversState};
use droppedneedle_catalog::artwork::{
    ArtworkService, CAA_SOURCE, MISS_TTL_SECS, OUTAGE_TTL_SECS, UNUSABLE_TTL_SECS,
    cache::{ArtworkCache, KeyEntry},
    local::LocalArtwork,
};
use droppedneedle_kernel::clock::SystemClock;
use droppedneedle_kernel::db::{DbError, DbRuntime, Lane};
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_library::scan::SqliteScanStore;
use droppedneedle_providers::coverart::COVER_ART_ARCHIVE_BASE;
use droppedneedle_providers::test_support::ScriptedWire;
use droppedneedle_providers::{ProviderEndpoints, Providers};
use tower::ServiceExt as _;

use crate::common::ScratchDir;
use crate::common::auth::{test_principal, with_test_principal};

const RG: &str = "0a1b2c3d-0000-4000-8000-000000000001";
const ARTIST: &str = "0a1b2c3d-0000-4000-8000-0000000000a1";

/// 1x1 PNG standing in for archive art.
const PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const CDN: &str = "https://archive.org/download/mbid-x/front_500.png";

fn front_url(mbid: &str) -> String {
    format!("{COVER_ART_ARCHIVE_BASE}/release-group/{mbid}/front-500")
}

/// Archive stand-in: by default the front cover redirects to the CDN,
/// which answers with the PNG. Records each URL asked for.
struct FakeArchive {
    wire: Arc<ScriptedWire>,
    providers: Arc<Providers>,
}

impl FakeArchive {
    fn new() -> Self {
        Self::with_front(PNG_BYTES)
    }

    /// An archive whose front cover for [`RG`] is `front`.
    fn with_front(front: &[u8]) -> Self {
        let wire = Arc::new(ScriptedWire::new());
        let providers = Arc::new(Providers::over_wire(
            wire.clone(),
            Arc::new(SystemClock),
            ProviderEndpoints {
                coverart: COVER_ART_ARCHIVE_BASE.to_owned(),
                ..ProviderEndpoints::closed()
            },
        ));
        wire.answer(&front_url(RG), 307, &[("location", CDN)], "");
        wire.answer(CDN, 200, &[("content-type", "image/png")], front);
        Self { wire, providers }
    }

    fn calls(&self) -> Vec<String> {
        self.wire
            .sent()
            .into_iter()
            .map(|sent| sent.url.to_string())
            .collect()
    }
}

struct Rig {
    runtime: DbRuntime,
    archive: FakeArchive,
    /// Declared last so the database closes before the directory goes.
    dir: ScratchDir,
}

/// A catalog with one album, and `seed_track` as its track scanned in the
/// library folder that holds it.
async fn rig(seed_track: Option<&Path>) -> Rig {
    let relative = seed_track.map(|track| track.file_name().unwrap().to_str().unwrap());
    rig_at(seed_track.zip(relative)).await
}

/// [`rig`] with the track's path relative to its library folder spelled
/// out, as the scan records it.
async fn rig_at(seed_track: Option<(&Path, &str)>) -> Rig {
    let dir = ScratchDir::new("reads-artwork");
    let db_path = dir.join("app.db");
    let runtime = crate::common::scratch_runtime(&db_path).await;
    let mut seed = format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
         created_at, updated_at) VALUES ('al1', 'r1', 'g1', 'First Light', 'first light', \
         'Aurora', 'aurora', 'a1', 'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at) \
         VALUES ('al1', 'musicbrainz', '{RG}', 'manual', 1);"
    );
    if let Some((track, relative)) = seed_track {
        seed.push_str(&format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t1', 'al1', 'r1', '{}', '{}', 'h1', \
             1, 1, 's1', 'Opener', 'opener', 'First Light', 'first light', 'flac', 'indexed', \
             'scan', 1, 'automatic');",
            track.display(),
            relative
        ));
    }
    runtime
        .db()
        .write(Lane::Foreground, "artwork seed", move |tx| {
            tx.execute_batch(&seed).map_err(DbError::from)
        })
        .await
        .unwrap();
    Rig {
        runtime,
        archive: FakeArchive::new(),
        dir,
    }
}

impl Rig {
    fn app(&self, prefer_local: bool) -> Router {
        Self::router(self.service(prefer_local))
    }

    fn router(service: Arc<ArtworkService>) -> Router {
        with_test_principal(
            covers::routes()
                .with_state(CoversState::new(service))
                .into_router(),
            test_principal("u-1", Role::User, "s-1", SessionKind::Standard),
        )
    }

    fn service(&self, prefer_local: bool) -> Arc<ArtworkService> {
        let config =
            crate::common::config_store(&self.dir.join(format!("settings-{prefer_local}")));
        config
            .save_secret_blocking(AdvancedSettings {
                prefer_local_cover_art: prefer_local,
                ..AdvancedSettings::default()
            })
            .expect("art preference saves");
        let service = ArtworkService::new(
            ArtworkCache::new(
                self.dir.join("covers"),
                1024 * 1024,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            LocalArtwork::new(
                self.runtime.db().clone(),
                droppedneedle_kernel::db::manual_covers::beside(self.runtime.db().path()),
            ),
            Arc::new(self.archive.providers.coverart.clone()),
            config.live(),
            Arc::new(self.archive.providers.images.clone()),
            Arc::new(NoArtistImages),
        );
        Arc::new(service)
    }
}

async fn get(app: Router, uri: &str) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn archive_cover_is_fetched_once_then_served_from_cache() {
    let rig = rig(None).await;
    let uri = format!("/api/v3/covers/release-group/{RG}?size=500");
    for _ in 0..2 {
        let (status, headers, body) = get(rig.app(true), &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, PNG_BYTES);
        assert_eq!(
            header(&headers, "x-cover-source"),
            Some("cover-art-archive")
        );
    }
    assert_eq!(
        rig.archive.calls(),
        vec![
            format!("https://coverartarchive.org/release-group/{RG}/front-500"),
            "https://archive.org/download/mbid-x/front_500.png".to_owned(),
        ],
        "one fetch (the front plus its redirect hop), then the disk cache"
    );
}

/// The 250 and 375 covers are cut from the archive's 500 file, so the three
/// sizes cost one fetch. An opaque PNG comes back from the cut as a JPEG.
#[tokio::test]
async fn smaller_covers_are_cut_from_the_cached_500() {
    let mut rig = rig(None).await;
    rig.archive = FakeArchive::with_front(&solid_png(RED, 500));
    let mut sides = Vec::new();
    for size in [500, 375, 250] {
        let uri = format!("/api/v3/covers/release-group/{RG}?size={size}");
        let (status, headers, body) = get(rig.app(true), &uri).await;
        assert_eq!(status, StatusCode::OK, "size {size}");
        let cover = image::load_from_memory(&body).unwrap();
        sides.push((
            size,
            cover.width(),
            header(&headers, "content-type").map(str::to_owned),
        ));
    }
    assert_eq!(
        sides,
        vec![
            (500, 500, Some("image/png".to_owned())),
            (375, 375, Some("image/jpeg".to_owned())),
            (250, 250, Some("image/jpeg".to_owned())),
        ]
    );
    assert_eq!(
        rig.archive.calls().len(),
        2,
        "one fetch (the front plus its redirect hop) serves every size"
    );
}

/// How long a cover the archive could not give is remembered, and as
/// what: "no cover" (204) for hours and an image too large to use for
/// minutes, both as "no art"; an outage or a rate limit only as long as the
/// archive asked, as "could not ask", which the route answers 202.
#[tokio::test]
async fn archive_failures_are_remembered_for_as_long_as_they_mean() {
    type Headers = &'static [(&'static str, &'static str)];
    let rows: [(&str, u16, Headers, usize, u64, bool); 6] = [
        ("no cover", 404, &[], 0, MISS_TTL_SECS, false),
        ("outage", 503, &[("retry-after", "3")], 0, 3, true),
        (
            "too large to use",
            200,
            &[("content-type", "image/png")],
            20 * 1024 * 1024 + 1,
            UNUSABLE_TTL_SECS,
            false,
        ),
        ("rate limited", 429, &[("retry-after", "7")], 0, 7, true),
        (
            "web page",
            200,
            &[("content-type", "text/html; charset=utf-8")],
            32,
            OUTAGE_TTL_SECS,
            true,
        ),
        (
            "forbidden HTML",
            403,
            &[("content-type", "text/html")],
            32,
            MISS_TTL_SECS,
            false,
        ),
    ];
    for (index, (name, status, headers, body_len, ttl, unreachable)) in rows.into_iter().enumerate()
    {
        let rig = rig(None).await;
        let mbid = format!("0a1b2c3d-0000-4000-8000-00000000010{index}");
        rig.archive
            .wire
            .answer(&front_url(&mbid), status, headers, vec![0u8; body_len]);
        let before = unix_now();
        let service = rig.service(true);
        let (status, _, _) = get(
            Rig::router(service.clone()),
            &format!("/api/v3/covers/release-group/{mbid}?size=500"),
        )
        .await;
        // A loaded host can outlast the route's wait, which then answers
        // "still warming" while the fetch finishes behind it.
        if unreachable {
            assert_eq!(status, StatusCode::ACCEPTED, "{name}: still warming");
        } else {
            assert!(
                matches!(status, StatusCode::NO_CONTENT | StatusCode::ACCEPTED),
                "{name}: no cover to serve, got {status}"
            );
        }
        // Drain any background flight still landing its failure marker.
        tokio::time::timeout(crate::common::PATIENCE, service.drain_flights())
            .await
            .unwrap_or_else(|_| panic!("{name}: background flight finished"));
        let cache = ArtworkCache::new(
            rig.dir.join("covers"),
            1024 * 1024,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        );
        let key = format!("caa:release-group:{mbid}:500");
        let until = match cache.key(&key).await {
            Some(KeyEntry::Miss { until }) if !unreachable => until,
            Some(KeyEntry::Unreachable { until }) if unreachable => until,
            other => panic!("{name}: the failure is remembered, got {other:?}"),
        };
        let upper = unix_now();
        assert!(
            (before + ttl..=upper + ttl).contains(&until),
            "{name}: remembered for {ttl} s, until {until} (asked at {before})"
        );
    }
}

#[tokio::test]
async fn caa_404_miss_is_shared_across_sizes() {
    let rig = rig(None).await;
    let mbid = "0a1b2c3d-0000-4000-8000-000000000199";
    rig.archive
        .wire
        .answer(&front_url(mbid), 404, &[], Vec::new());

    let (first, _, _) = get(
        rig.app(true),
        &format!("/api/v3/covers/release-group/{mbid}?size=500"),
    )
    .await;
    assert_eq!(first, StatusCode::NO_CONTENT);
    assert_eq!(rig.archive.calls().len(), 1);

    let (second, _, _) = get(
        rig.app(true),
        &format!("/api/v3/covers/release-group/{mbid}?size=1200"),
    )
    .await;
    let (third, _, _) = get(
        rig.app(true),
        &format!("/api/v3/covers/release-group/{mbid}"),
    )
    .await;
    assert_eq!(second, StatusCode::NO_CONTENT);
    assert_eq!(third, StatusCode::NO_CONTENT);
    assert_eq!(
        rig.archive.calls().len(),
        1,
        "404 at size=500 must settle 1200 and full without hitting Cover Art Archive again"
    );
}

/// An archive that cannot be reached says nothing about the art: the cover
/// answers "warming" (202) while it is down, never "no art" (204), and is
/// served once the archive answers again.
#[tokio::test]
async fn a_cover_the_archive_cannot_give_yet_is_warming_until_it_can() {
    use droppedneedle_providers::TransportKind;
    use droppedneedle_providers::executor::Method;
    use droppedneedle_providers::test_support::Scripted;

    let rig = rig(None).await;
    let mbid = "0a1b2c3d-0000-4000-8000-000000000201";
    // The first request's try and its retry fail; the archive then answers.
    let down = Scripted::Transport(TransportKind::Connect);
    for _ in 0..2 {
        rig.archive
            .wire
            .on(Method::Get, &front_url(mbid), down.clone());
    }
    rig.archive
        .wire
        .answer(&front_url(mbid), 307, &[("location", CDN)], "");
    let uri = format!("/api/v3/covers/release-group/{mbid}?size=500");

    for _ in 0..2 {
        let (status, _, _) = get(rig.app(true), &uri).await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "an unreachable archive is not 'no art'"
        );
    }

    // The wait before asking again runs out.
    let cache = ArtworkCache::new(
        rig.dir.join("covers"),
        1024 * 1024,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    cache
        .put_miss(&format!("caa:release-group:{mbid}:500"), 0)
        .await;
    let (status, _, body) = get(rig.app(true), &uri).await;
    assert_eq!(status, StatusCode::OK, "served once the archive answers");
    assert_eq!(body, PNG_BYTES);
}

/// A music app cannot poll a "warming" answer, so its cover request joins a
/// fetch a web page already started and gets the cover, where a web
/// page's poll is answered at once.
#[tokio::test]
async fn a_compat_cover_joins_a_running_fetch() {
    use droppedneedle_catalog::artwork::covers::CoverArt as _;
    use droppedneedle_providers::executor::{Prepared, Wire, WireAnswer, WireError};
    use std::future::Future;
    use tokio::sync::Notify;

    struct GatedWire {
        inner: Arc<ScriptedWire>,
        entered: Arc<Notify>,
        release: tokio::sync::watch::Receiver<bool>,
    }

    impl Wire for GatedWire {
        fn send<'a>(
            &'a self,
            prepared: Prepared<'a>,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<WireAnswer, WireError>> + Send + 'a>>
        {
            Box::pin(async move {
                if prepared.url.as_str().contains("/front-500") {
                    let mut released = self.release.clone();
                    self.entered.notify_one();
                    let _ = tokio::time::timeout(
                        crate::common::PATIENCE,
                        released.wait_for(|done| *done),
                    )
                    .await;
                }
                self.inner.send(prepared).await
            })
        }
    }

    let rig = rig(None).await;
    let entered = Arc::new(Notify::new());
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let wire = Arc::new(GatedWire {
        inner: Arc::clone(&rig.archive.wire),
        entered: Arc::clone(&entered),
        release: release_rx,
    });
    let providers = Arc::new(Providers::over_wire(
        wire,
        Arc::new(SystemClock),
        ProviderEndpoints {
            coverart: COVER_ART_ARCHIVE_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let config = crate::common::config_store(&rig.dir.join("settings-compat-join"));
    config
        .save_secret_blocking(AdvancedSettings {
            prefer_local_cover_art: true,
            ..AdvancedSettings::default()
        })
        .expect("art preference saves");
    let service = Arc::new(ArtworkService::new(
        ArtworkCache::new(rig.dir.join("covers"), 1024 * 1024, Arc::new(SystemClock)),
        LocalArtwork::new(
            rig.runtime.db().clone(),
            droppedneedle_kernel::db::manual_covers::beside(rig.runtime.db().path()),
        ),
        Arc::new(providers.coverart.clone()),
        config.live(),
        Arc::new(providers.images.clone()),
        Arc::new(NoArtistImages),
    ));

    let router = Rig::router(service.clone());
    let page = tokio::spawn(async move {
        get(
            router,
            &format!("/api/v3/covers/release-group/{RG}?size=500"),
        )
        .await
    });
    tokio::time::timeout(crate::common::PATIENCE, entered.notified())
        .await
        .expect("page fetch entered archive wire");

    // A web page polling while the fetch is running is answered 202 at once.
    let (poll_status, _, _) = get(
        Rig::router(service.clone()),
        &format!("/api/v3/covers/release-group/{RG}?size=500"),
    )
    .await;
    assert_eq!(poll_status, StatusCode::ACCEPTED);

    // Compat caller joins the running singleflight instead of returning early.
    let compat_svc = Arc::clone(&service);
    let compat = tokio::spawn(async move { compat_svc.album_cover("al1", Some("500")).await });
    tokio::time::timeout(
        crate::common::PATIENCE,
        service.wait_release_group_cover_followers(RG, Some("500"), 1),
    )
    .await
    .expect("compat joined running singleflight");
    let _ = release_tx.send(true);

    let cover = tokio::time::timeout(crate::common::PATIENCE, compat)
        .await
        .expect("compat cover fetch finishes after release")
        .unwrap()
        .unwrap();
    assert_eq!(
        cover.map(|cover| cover.bytes),
        Some(PNG_BYTES.to_vec()),
        "the app gets the cover"
    );
    let (status, _, _) = tokio::time::timeout(crate::common::PATIENCE, page)
        .await
        .expect("page cover fetch finishes after release")
        .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        rig.archive
            .calls()
            .iter()
            .filter(|url| url.contains("/front-500"))
            .count(),
        1,
        "compat joined the page's singleflight instead of starting a second fetch"
    );
}

const RED: [u8; 3] = [220, 20, 20];
const GREEN: [u8; 3] = [20, 200, 20];
const BLUE: [u8; 3] = [20, 20, 220];
const YELLOW: [u8; 3] = [230, 220, 20];
const MAGENTA: [u8; 3] = [210, 20, 210];

/// A solid square PNG of `side` pixels.
fn solid_png(colour: [u8; 3], side: u32) -> Vec<u8> {
    solid_png_sized(colour, side, side)
}

/// A solid PNG of `width` by `height` pixels.
fn solid_png_sized(colour: [u8; 3], width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(width, height, image::Rgb(colour));
    let mut out = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Gives artist `a1` one album per cover, newest first, each with that
/// file as its folder art. Album `m{i}`'s cover is `files/m{i}/cover.png`.
async fn seed_artist_albums(rig: &Rig, files: &Path, covers: &[Vec<u8>]) {
    let mut seed = String::new();
    for (i, cover) in covers.iter().enumerate() {
        let folder = files.join(format!("m{i}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("cover.png"), cover).unwrap();
        let year = 2020 - i;
        seed.push_str(&format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES ('m{i}', 'r1', 'gm{i}', \
             'Album {i}', 'album {i}', 'Aurora', 'aurora', 'a1', {year}, 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('mt{i}', 'm{i}', 'r1', '{track}', \
             'm{i}/01.flac', 'mh{i}', 1, 1, 's1', 'Opener', 'opener', 'Album {i}', \
             'album {i}', 'flac', 'indexed', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_artwork (local_album_id, source, source_locator, \
             version, updated_at) VALUES ('m{i}', 'folder', '{cover}', 1, 1);",
            track = folder.join("01.flac").display(),
            cover = folder.join("cover.png").display(),
        ));
    }
    rig.runtime
        .db()
        .write(Lane::Foreground, "artist albums", move |tx| {
            tx.execute_batch(&seed).map_err(DbError::from)
        })
        .await
        .unwrap();
}

/// Asks for `a1`'s picture at `size` and checks it is a `size` pixel JPEG
/// mosaic whose quadrants (left to right, top to bottom) show `quadrants`.
async fn assert_mosaic(rig: &Rig, case: &str, size: u32, quadrants: [[u8; 3]; 4]) -> String {
    let (status, headers, body) = get(
        rig.app(true),
        &format!("/api/v3/library/artists/a1/artwork?size={size}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{case}");
    assert_eq!(
        header(&headers, "content-type"),
        Some("image/jpeg"),
        "{case}"
    );
    assert_eq!(header(&headers, "x-cover-source"), Some("mosaic"), "{case}");
    let picture = image::load_from_memory(&body).unwrap().to_rgb8();
    assert_eq!(picture.dimensions(), (size, size), "{case}");
    let (near, far) = (size / 4, size * 3 / 4);
    let points = [(near, near), (far, near), (near, far), (far, far)];
    for ((x, y), want) in points.into_iter().zip(quadrants) {
        let got = picture.get_pixel(x, y).0;
        assert!(
            got.iter()
                .zip(want)
                .all(|(got, want)| got.abs_diff(want) <= 30),
            "{case}: pixel at ({x}, {y}) is {got:?}, wanted {want:?}"
        );
    }
    header(&headers, "etag").unwrap().to_owned()
}

/// An artist with no MusicBrainz link gets a picture drawn from their
/// albums' covers, newest first; each case has its own rig.
#[cfg(unix)]
#[tokio::test]
async fn an_unlinked_artists_picture_is_drawn_from_their_covers() {
    // No album with art (the rig's album has none): 204, and the page shows
    // its placeholder.
    let rig = self::rig(None).await;
    let (status, _, _) = get(rig.app(true), "/api/v3/library/artists/a1/artwork").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "no covers");

    // One album with art: that cover as the album shows it.
    let files = ScratchDir::new("reads-artwork-mosaic-one");
    let rig = self::rig(None).await;
    let cover = solid_png(RED, 300);
    seed_artist_albums(&rig, &files, std::slice::from_ref(&cover)).await;
    let (status, headers, body) = get(rig.app(true), "/api/v3/library/artists/a1/artwork").await;
    assert_eq!(status, StatusCode::OK, "one cover");
    assert_eq!(body, cover, "one cover");
    assert_eq!(
        header(&headers, "x-cover-source"),
        Some("folder"),
        "one cover"
    );

    // Two or three albums with art: the first two crosswise.
    let files = ScratchDir::new("reads-artwork-mosaic-three");
    let rig = self::rig(None).await;
    let covers = [
        solid_png(RED, 300),
        solid_png(GREEN, 300),
        solid_png(BLUE, 300),
    ];
    seed_artist_albums(&rig, &files, &covers).await;
    assert_mosaic(&rig, "three covers", 500, [RED, GREEN, GREEN, RED]).await;

    // Four or more albums with art: a 2x2 of the first four. A cover that
    // does not decode is passed over, not a failed picture.
    let files = ScratchDir::new("reads-artwork-mosaic-four");
    let rig = self::rig(None).await;
    let broken = b"\x89PNG\r\n\x1a\nnot really a picture".to_vec();
    let covers = [
        solid_png(RED, 300),
        broken,
        solid_png(GREEN, 300),
        solid_png(BLUE, 300),
        solid_png(YELLOW, 300),
        solid_png(MAGENTA, 300),
    ];
    seed_artist_albums(&rig, &files, &covers).await;
    assert_mosaic(&rig, "six covers", 250, [RED, GREEN, BLUE, YELLOW]).await;

    // A cover one pixel wide and thousands tall is cut to its centre square
    // before it is scaled, so it costs no more memory than its own pixels
    // and still fills its quadrant.
    let files = ScratchDir::new("reads-artwork-mosaic-sliver");
    let rig = self::rig(None).await;
    let covers = [
        solid_png_sized(YELLOW, 1, 200_000),
        solid_png(RED, 300),
        solid_png(GREEN, 300),
        solid_png(BLUE, 300),
    ];
    seed_artist_albums(&rig, &files, &covers).await;
    assert_mosaic(&rig, "a sliver", 250, [YELLOW, RED, GREEN, BLUE]).await;

    // A cover replaced on disk draws a new mosaic; the old one is not served.
    let files = ScratchDir::new("reads-artwork-mosaic-change");
    let rig = self::rig(None).await;
    let covers = [solid_png(RED, 300), solid_png(GREEN, 300)];
    seed_artist_albums(&rig, &files, &covers).await;
    let before = assert_mosaic(&rig, "before a change", 250, [RED, GREEN, GREEN, RED]).await;
    std::fs::write(files.join("m0").join("cover.png"), solid_png(BLUE, 200)).unwrap();
    let after = assert_mosaic(&rig, "after a change", 250, [BLUE, GREEN, GREEN, BLUE]).await;
    assert_ne!(before, after, "a changed cover");
}

#[tokio::test]
async fn embedded_art_from_the_scan_beats_the_archive_when_preferred() {
    let files = ScratchDir::new("reads-artwork-files");
    let track = files.join("01.flac");
    std::fs::copy("tests/fixtures/library/management_full.flac", &track).unwrap();
    let embedded = droppedneedle_library::tags::read_cover_art(
        droppedneedle_library::tags::TrackFile::new(&files, &track),
    )
    .unwrap()
    .expect("fixture carries art");
    let rig = rig(Some(&track)).await;

    let store = SqliteScanStore::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let first = store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!((first.checked, first.changed), (1, 1));
    let again = store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!(again.checked, 0, "unchanged files are not read again");

    let uri = format!("/api/v3/covers/release-group/{RG}?size=500");
    let (status, headers, body) = get(rig.app(true), &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, embedded);
    assert_eq!(header(&headers, "x-cover-source"), Some("embedded"));
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=300"),
        "library art under a MusicBrainz id is not kept for a day"
    );
    assert!(rig.archive.calls().is_empty(), "local art needs no fetch");

    let (status, headers, body) =
        get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, embedded);
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=31536000, immutable")
    );

    let (_, headers, body) = get(rig.app(false), &uri).await;
    assert_eq!(body, PNG_BYTES, "with the preference off the archive wins");
    assert_eq!(
        header(&headers, "x-cover-source"),
        Some("cover-art-archive")
    );
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=86400, stale-while-revalidate=604800")
    );
}

#[tokio::test]
async fn album_cover_addresses_follow_the_preference_even_after_caching() {
    use droppedneedle_catalog::artwork::covers::CoverArt as _;

    let files = ScratchDir::new("preferred-album-cover");
    let track = files.join("01.flac");
    std::fs::copy("tests/fixtures/library/management_full.flac", &track).unwrap();
    let embedded = droppedneedle_library::tags::read_cover_art(
        droppedneedle_library::tags::TrackFile::new(&files, &track),
    )
    .unwrap()
    .unwrap();
    let rig = rig(Some(&track)).await;
    let scan = SqliteScanStore::new(rig.runtime.db().clone(), Arc::new(SystemClock));
    assert_eq!(scan.refresh_album_artwork(&|| false).unwrap().changed, 1);

    let uri = "/api/v3/covers/album/al1?size=500&v=1";
    let (status, headers, body) = get(rig.app(true), uri).await;
    assert_eq!((status, body), (StatusCode::OK, embedded.clone()));
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=300"),
        "local art with matching version uses the short private cache"
    );
    let etag = header(&headers, "etag").unwrap().to_owned();
    assert!(rig.archive.calls().is_empty());

    // Matching ETag answers 304 Not Modified without resending bytes.
    let not_modified = rig
        .app(true)
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        not_modified
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, max-age=300")
    );

    // Mismatched version forces revalidation.
    let (status, headers, body) =
        get(rig.app(true), "/api/v3/covers/album/al1?size=500&v=99").await;
    assert_eq!((status, body), (StatusCode::OK, embedded.clone()));
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, no-cache"),
        "local art with stale version revalidates"
    );

    // Switching prefer_local off serves remote archive art with the day cache.
    let response = rig
        .app(false)
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("if-none-match", &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, max-age=86400, stale-while-revalidate=604800"),
        "remote archive art uses the day cache"
    );
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 5 * 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        PNG_BYTES
    );

    // Keep local art visible during an archive outage.
    let cache = ArtworkCache::new(rig.dir.join("covers"), 1024 * 1024, Arc::new(SystemClock));
    let archive_key = format!("caa:release-group:{RG}:500");
    cache.forget_keys(std::slice::from_ref(&archive_key)).await;
    cache.put_unreachable(&archive_key, 60).await;
    let (status, headers, body) = get(rig.app(false), uri).await;
    assert_eq!((status, body), (StatusCode::OK, embedded.clone()));
    assert_eq!(header(&headers, "x-cover-source"), Some("embedded"));
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=300")
    );

    // Exact-copy semantics: a sibling album on the same release group without
    // its own local art must never borrow al1's local art.
    let missing_group = "33333333-3333-4333-8333-333333333333";
    rig.archive
        .wire
        .answer(&front_url(missing_group), 404, &[], "");
    rig.runtime
        .db()
        .write(
            Lane::Foreground,
            "switch cover test group and add sibling",
            move |tx| {
                tx.execute(
                    "UPDATE local_album_external_identities SET release_group_mbid = ?1",
                    [missing_group],
                )?;
                tx.execute(
                    "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
                 created_at, updated_at) VALUES ('al2', 'r1', 'g2', 'First Light (Copy)', \
                 'first light (copy)', 'Aurora', 'aurora', 'a1', 'automatic', 2, 2)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, decision_source, selected_at) \
                 VALUES ('al2', 'musicbrainz', ?1, 'manual', 2)",
                    [missing_group],
                )?;
                Ok::<_, DbError>(())
            },
        )
        .await
        .unwrap();
    let (status, _, body) = get(rig.app(false), uri).await;
    assert_eq!((status, body), (StatusCode::OK, embedded));

    let (status, _, _) = get(rig.app(true), "/api/v3/covers/album/al2?size=500").await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "artless sibling album must not borrow another local copy's art"
    );
    assert_eq!(
        rig.service(true)
            .album_cover("al2", Some("500"))
            .await
            .unwrap(),
        None,
        "compat album_cover keeps the same exact-copy rule"
    );
}

/// An album row that could not be read is a failure, not "no art": a
/// compat client would otherwise keep the placeholder for a day after
/// one busy moment.
#[tokio::test]
async fn a_failed_album_read_is_not_answered_as_no_art() {
    use droppedneedle_catalog::artwork::covers::CoverArt as _;

    let rig = rig(None).await;
    let service = rig.service(true);
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "drop art identities",
            |tx| {
                tx.execute_batch("DROP TABLE local_album_external_identities")?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    assert!(service.album_cover("al1", Some("500")).await.is_err());
}

/// Stamp a folder's modification time, so the sweep sees a change however
/// coarse the filesystem's clock is.
fn touch_dir(dir: &Path, secs: u64) {
    std::fs::File::open(dir)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .unwrap();
}

fn art_version(rig: &Rig) -> Option<i64> {
    rig.runtime.db().maybe(
        "SELECT version FROM local_album_artwork WHERE local_album_id = 'al1'",
        [],
    )
}

#[tokio::test]
async fn art_that_comes_back_gets_a_new_version() {
    let files = ScratchDir::new("reads-artwork-version");
    std::fs::copy(
        "tests/fixtures/library/flac_no_tags.flac",
        files.join("01.flac"),
    )
    .unwrap();
    let rig = rig(Some(&files.join("01.flac"))).await;
    let store = SqliteScanStore::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );

    std::fs::write(files.join("cover.png"), PNG_BYTES).unwrap();
    touch_dir(&files, 1_000);
    assert!(store.refresh_album_artwork(&|| false).unwrap().complete);
    assert_eq!(art_version(&rig), Some(1));

    std::fs::remove_file(files.join("cover.png")).unwrap();
    touch_dir(&files, 2_000);
    store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!(art_version(&rig), None, "removed art is cleared");

    let mut other = PNG_BYTES.to_vec();
    other.push(0);
    std::fs::write(files.join("Folder.PNG"), &other).unwrap();
    touch_dir(&files, 3_000);
    store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!(
        art_version(&rig),
        Some(2),
        "a cleared version is never reused"
    );

    let stopped = store.refresh_album_artwork(&|| true).unwrap();
    assert!(!stopped.complete, "a stop request ends the sweep early");
}

/// SQL adding album `album` titled `title` (already folded) with one indexed
/// track `track` at `path`, which the scan records as `relative` below its
/// library folder.
fn album_with_track(album: &str, title: &str, track: &str, path: &Path, relative: &str) -> String {
    format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
         created_at, updated_at) VALUES ('{album}', 'r1', 'g{album}', '{title}', '{title}', \
         'Aurora', 'aurora', 'a1', 'automatic', 1, 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('{track}', '{album}', 'r1', '{path}', \
         '{relative}', 'h{track}', 1, 1, 's1', 'Opener', 'opener', '{title}', '{title}', \
         'flac', 'indexed', 'scan', 1, 'automatic');",
        path = path.display(),
    )
}

/// The source and locator of an album's recorded art, if it has any.
fn recorded_art(rig: &Rig, album: &str) -> Option<(String, String)> {
    rig.runtime.db().maybe_row(
        "SELECT source, source_locator FROM local_album_artwork WHERE local_album_id = ?1",
        [album],
    )
}

/// Runs `sql` as one write on the rig's database.
async fn seed_catalog(rig: &Rig, sql: String) {
    rig.runtime
        .db()
        .write(Lane::Foreground, "catalog seed", move |tx| {
            tx.execute_batch(&sql).map_err(DbError::from)
        })
        .await
        .unwrap();
}

/// Albums of different titles whose tracks sit in one folder with a
/// `Folder.jpg` in it each record their own embedded picture, because that
/// image is no album's alone. Album rows of one title in one folder, such as
/// a compilation split by artist, keep its cover image. An album alone in its
/// folder records its cover image, and an album recorded with that image
/// before its folder became shared is read again.
#[tokio::test]
async fn a_folder_image_shared_by_albums_is_no_ones_cover() {
    let files = ScratchDir::new("reads-artwork-shared");
    let fixture = "tests/fixtures/library/management_full.flac";
    let shared = files.join("Artist");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::copy(fixture, shared.join("01 - One.flac")).unwrap();
    std::fs::copy(fixture, shared.join("02 - Two.flac")).unwrap();
    let comp = files.join("Comp");
    std::fs::create_dir_all(&comp).unwrap();
    std::fs::copy(fixture, comp.join("01 - Comp One.flac")).unwrap();
    std::fs::copy(fixture, comp.join("02 - Comp Two.flac")).unwrap();
    let mut jpeg = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb(BLUE))
        .write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    std::fs::write(comp.join("cover.jpg"), &jpeg).unwrap();
    std::fs::write(shared.join("Folder.jpg"), jpeg).unwrap();
    let solo = files.join("Solo");
    std::fs::create_dir_all(&solo).unwrap();
    std::fs::copy(fixture, solo.join("01.flac")).unwrap();
    std::fs::write(solo.join("cover.png"), solid_png(RED, 8)).unwrap();

    let rig = rig(None).await;
    let sa = album_with_track(
        "sa",
        "one",
        "sta",
        &shared.join("01 - One.flac"),
        "Artist/01 - One.flac",
    );
    let sb = album_with_track(
        "sb",
        "two",
        "stb",
        &shared.join("02 - Two.flac"),
        "Artist/02 - Two.flac",
    );
    let sc = album_with_track("sc", "solo", "stc", &solo.join("01.flac"), "Solo/01.flac");
    let ca = album_with_track(
        "ca",
        "comp",
        "cta",
        &comp.join("01 - Comp One.flac"),
        "Comp/01 - Comp One.flac",
    );
    let cb = album_with_track(
        "cb",
        "comp",
        "ctb",
        &comp.join("02 - Comp Two.flac"),
        "Comp/02 - Comp Two.flac",
    );
    seed_catalog(&rig, format!("{sa}{sc}{ca}{cb}")).await;
    let store = SqliteScanStore::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );

    // sb is not in the catalog yet, so sa is alone in its folder.
    let first = store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!((first.checked, first.changed), (4, 4));
    assert_eq!(
        recorded_art(&rig, "sa"),
        Some((
            "folder".to_owned(),
            shared.join("Folder.jpg").display().to_string()
        )),
        "an album alone in its folder keeps the folder image"
    );
    assert_eq!(
        recorded_art(&rig, "sc"),
        Some((
            "folder".to_owned(),
            solo.join("cover.png").display().to_string()
        )),
        "an album alone in its folder keeps its cover image"
    );
    for album in ["ca", "cb"] {
        assert_eq!(
            recorded_art(&rig, album),
            Some((
                "folder".to_owned(),
                comp.join("cover.jpg").display().to_string()
            )),
            "album rows of one title keep the folder image"
        );
    }

    // Only the catalog changes: sb's file has been in the folder all along,
    // so the folder becomes shared and sa must be read again.
    seed_catalog(&rig, sb).await;
    let second = store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!(
        second.checked, 2,
        "sa and sb only: no other folder is shared"
    );
    assert_eq!(
        recorded_art(&rig, "sa"),
        Some(("embedded".to_owned(), "sta".to_owned())),
        "a folder image shared with another title is nobody's cover"
    );
    assert_eq!(
        recorded_art(&rig, "sb"),
        Some(("embedded".to_owned(), "stb".to_owned())),
    );
    assert_eq!(
        recorded_art(&rig, "sc"),
        Some((
            "folder".to_owned(),
            solo.join("cover.png").display().to_string()
        )),
    );
    let again = store.refresh_album_artwork(&|| false).unwrap();
    assert_eq!(again.checked, 0, "no album is read again");
}

/// A folder image is read only when nothing below the library folder on
/// the way to it is a link: a linked album folder can lead anywhere.
#[cfg(unix)]
#[tokio::test]
async fn folder_art_behind_a_linked_folder_is_not_served() {
    let files = ScratchDir::new("reads-artwork-links");
    let music = files.join("music");
    let outside = files.join("outside");
    std::fs::create_dir_all(music.join("Real")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let mut private = PNG_BYTES.to_vec();
    private.extend_from_slice(b"private");
    std::fs::write(music.join("Real/cover.png"), &private).unwrap();
    std::fs::write(outside.join("cover.png"), &private).unwrap();
    std::os::unix::fs::symlink(&outside, music.join("Linked")).unwrap();
    let rig = rig_at(Some((&music.join("Real/01.flac"), "Real/01.flac"))).await;

    set_folder_art(&rig, &music.join("Real/cover.png"), 1).await;
    let (status, _, body) = get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, private, "a plain folder image is served");

    set_folder_art(&rig, &music.join("Linked/cover.png"), 2).await;
    let (_, headers, body) = get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=2").await;
    assert_ne!(body, private, "nothing is read through the link");
    assert_ne!(header(&headers, "x-cover-source"), Some("folder"));

    std::os::unix::fs::symlink(outside.join("cover.png"), music.join("Real/linked.png")).unwrap();
    set_folder_art(&rig, &music.join("Real/linked.png"), 3).await;
    let (_, headers, body) = get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=3").await;
    assert_ne!(body, private, "a linked folder image is not read");
    assert_ne!(header(&headers, "x-cover-source"), Some("folder"));
}

/// The scan records a track's path below its library folder in NFC while
/// the file keeps its name on disk, often NFD on music copied from a Mac.
/// The library folder is still found, so the art is served, and a link at
/// the first folder below it is still refused.
#[cfg(unix)]
#[tokio::test]
async fn folder_art_is_found_and_checked_under_decomposed_names() {
    let files = ScratchDir::new("reads-artwork-nfd");
    let music = files.join("music");
    let outside = files.join("outside");
    let (artist, album) = ("O\u{308}", "Bjo\u{308}rk");
    let on_disk = music.join(artist).join(album);
    std::fs::create_dir_all(&on_disk).unwrap();
    std::fs::create_dir_all(outside.join(album)).unwrap();
    let mut private = PNG_BYTES.to_vec();
    private.extend_from_slice(b"private");
    std::fs::write(on_disk.join("cover.png"), &private).unwrap();
    std::fs::write(outside.join(album).join("cover.png"), &private).unwrap();
    let rig = rig_at(Some((
        &on_disk.join("01.flac"),
        "\u{d6}/Bj\u{f6}rk/01.flac",
    )))
    .await;

    set_folder_art(&rig, &on_disk.join("cover.png"), 1).await;
    let (status, _, body) = get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, private, "the folder image is served");

    std::fs::remove_dir_all(music.join(artist)).unwrap();
    std::os::unix::fs::symlink(&outside, music.join(artist)).unwrap();
    set_folder_art(&rig, &on_disk.join("cover.png"), 2).await;
    let (_, headers, body) = get(rig.app(true), "/api/v3/library/albums/al1/artwork?v=2").await;
    assert_ne!(body, private, "nothing is read through the link");
    assert_ne!(header(&headers, "x-cover-source"), Some("folder"));
}

/// Point the album's art at the folder image `path`.
async fn set_folder_art(rig: &Rig, path: &Path, version: i64) {
    let locator = path.display().to_string();
    rig.runtime
        .db()
        .write(Lane::Foreground, "folder art", move |tx| {
            tx.execute(
                "INSERT INTO local_album_artwork (local_album_id, source, source_locator, \
                 version, updated_at) VALUES ('al1', 'folder', ?1, ?2, 1) \
                 ON CONFLICT(local_album_id) DO UPDATE SET source_locator = ?1, version = ?2",
                rusqlite::params![locator, version],
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
}

/// The covers on a user's Discover page are fetched in the background once
/// the page is built, so a later visit draws them from disk even when the
/// archive no longer answers. The person follows an artist with a new
/// release, which their page shows. The warm runs on the jobs table, whose
/// runner the admin view lists.
#[tokio::test]
async fn a_built_discover_page_warms_its_covers_onto_disk() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use axum::response::IntoResponse as _;
    use axum::routing::get as route;

    #[derive(Default)]
    struct Archive {
        closed: AtomicBool,
        calls: AtomicUsize,
    }
    let archive = Arc::new(Archive::default());
    let front = archive.clone();
    let stub = Router::new()
        .route(
            &format!("/coverart/release-group/{RG}/front-500"),
            route(move || {
                let front = front.clone();
                async move {
                    front.calls.fetch_add(1, Ordering::SeqCst);
                    if front.closed.load(Ordering::SeqCst) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    ([("content-type", "image/png")], PNG_BYTES).into_response()
                }
            }),
        )
        .fallback(|| async { StatusCode::NOT_FOUND });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    let app =
        crate::common::TestApp::start_with("artwork-warm", crate::common::outbound_at(&origin))
            .await;
    let user = app.login_user("warm").await;
    let auth = [("authorization", user.authorization.as_str())];
    app.seed(format!(
        "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
         artist_name, followed_at, updated_at) VALUES ('{}', '{ARTIST}', '{ARTIST}', \
         'Aurora', 1, 1); \
         INSERT INTO acquire_new_release_feed (release_group_mbid_lower, release_group_mbid, \
         artist_mbid_lower, artist_name, title, first_release_date, discovered_at) \
         VALUES ('{RG}', '{RG}', '{ARTIST}', 'Aurora', 'First Light', '2026-11-01', 1);",
        user.user_id
    ))
    .await;

    let (status, _) = app.call("GET", "/api/v3/discover", &auth, None).await;
    assert_eq!(status, StatusCode::OK);
    app.until("the page's warm job has run", || async {
        app.db()
            .query_row(
                "SELECT state FROM durable_jobs WHERE kind = 'artwork.warm'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|state| state == "done")
    })
    .await;
    assert_eq!(
        archive.calls.load(Ordering::SeqCst),
        1,
        "the warm fetched it"
    );

    archive.closed.store(true, Ordering::SeqCst);
    let (status, headers, body) = app
        .raw(
            "GET",
            &format!("/api/v3/covers/release-group/{RG}?size=250"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, PNG_BYTES);
    assert_eq!(headers["x-cover-source"], "cover-art-archive");
    assert_eq!(archive.calls.load(Ordering::SeqCst), 1, "served from disk");

    let admin = app.login_admin().await;
    let (_, stats) = app
        .call(
            "GET",
            "/api/v3/admin/queue-stats",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert!(
        stats["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["name"] == "job-runner:artwork.warm"),
        "{stats}"
    );
    app.stop().await;
    server.abort();
}

/// A library album whose release group the archive has no cover for says so
/// in its view once the cover cache has that answer, and so do its tracks,
/// so the web UI asks for nothing. An unlinked artist with no album art says
/// so too. Art that exists keeps them asking: another copy of the group with
/// a folder image serves the group's cover and the artist's picture.
#[tokio::test]
async fn a_cover_the_archive_lacks_is_flagged_on_the_library_views() {
    let stub = Router::new().fallback(|| async { StatusCode::NOT_FOUND });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    let app =
        crate::common::TestApp::start_with("artwork-missing", crate::common::outbound_at(&origin))
            .await;
    app.seed(format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
         created_at, updated_at) VALUES \
         ('al1', 'r1', 'g1', 'First Light', 'first light', 'Aurora', 'aurora', 'a1', \
          'automatic', 1, 1), \
         ('al2', 'r1', 'g2', 'First Light', 'first light', 'Aurora', 'aurora', 'a1', \
          'automatic', 2, 2); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at) VALUES \
         ('al1', 'musicbrainz', '{RG}', 'manual', 1), ('al2', 'musicbrainz', '{RG}', 'manual', 2); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES \
         ('t1', 'al1', 'r1', '/m/a/t1.flac', 'a/t1.flac', 'h1', 1, 1, 's1', 'Opener', 'opener', \
          'First Light', 'first light', 'flac', 'indexed', 'scan', 1, 'automatic'), \
         ('t2', 'al2', 'r1', '/m/b/t2.flac', 'b/t2.flac', 'h2', 1, 1, 's2', 'Opener', 'opener', \
          'First Light', 'first light', 'flac', 'indexed', 'scan', 2, 'automatic');"
    ))
    .await;
    let user = app.login_user("art").await;
    let auth = [("authorization", user.authorization.as_str())];
    let art_missing = |path: &'static str| {
        let app = &app;
        let auth = &auth;
        async move {
            let (status, view) = app.call("GET", path, auth, None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {view}");
            view["art_missing"].clone()
        }
    };

    assert_eq!(
        art_missing("/api/v3/library/artists/a1").await,
        true,
        "an unlinked artist with no album art has no picture"
    );

    app.until("the archive says it has no cover", || async {
        let (status, _, _) = app
            .raw(
                "GET",
                &format!("/api/v3/covers/release-group/{RG}?size=250"),
                &auth,
                None,
            )
            .await;
        (status == StatusCode::NO_CONTENT).then_some(())
    })
    .await;
    assert_eq!(art_missing("/api/v3/library/albums/al1").await, true);
    let (status, tracks) = app.call("GET", "/api/v3/library/tracks", &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let track = tracks["items"]
        .as_array()
        .and_then(|items| items.iter().find(|track| track["id"] == "t1"))
        .expect("track listed");
    assert_eq!(track["art_missing"], true, "{track}");

    app.seed(
        "INSERT INTO local_album_artwork (local_album_id, source, source_locator, version, \
         updated_at) VALUES ('al2', 'folder', '/m/b/cover.jpg', 1, 1)",
    )
    .await;
    assert_eq!(
        art_missing("/api/v3/library/albums/al1").await,
        false,
        "another copy's art serves the group's cover"
    );
    assert_eq!(art_missing("/api/v3/library/artists/a1").await, false);

    app.stop().await;
    server.abort();
}

/// Now, by the system clock the cache under test runs on.
fn unix_now() -> u64 {
    use droppedneedle_kernel::clock::Clock as _;
    u64::try_from(droppedneedle_kernel::clock::SystemClock.now_unix()).unwrap_or(0)
}

/// Library Management's edition cover is the archive's front for exactly
/// the matched release, even while the pages prefer the album's own art,
/// and never another edition's: a release the archive has no front for
/// answers none rather than its release group's. The pages, and the
/// cover Library Management uses without the setting, keep the album's
/// own art, and a folder image deleted since the scan gives way to the
/// tracks' picture, which no page keeps for good. A release whose archive
/// answer is pending waits rather than taking its release group's cover,
/// and an original too large to use gives way to the release's 1200
/// rendition; a release with no front costs no second call.
#[tokio::test]
async fn the_edition_cover_is_the_releases_archive_front_only() {
    use droppedneedle_catalog::artwork::CoverPending;
    use droppedneedle_library::tags::{TrackFile, read_cover_art};
    use droppedneedle_providers::RequestPriority;
    const RELEASE: &str = "0a1b2c3d-0000-4000-8000-0000000000aa";
    const BARE: &str = "0a1b2c3d-0000-4000-8000-0000000000bb";
    const PENDING: &str = "0a1b2c3d-0000-4000-8000-0000000000cc";
    const BIG: &str = "0a1b2c3d-0000-4000-8000-0000000000dd";
    let release_front = |mbid: &str| format!("{COVER_ART_ARCHIVE_BASE}/release/{mbid}/front");
    let files = ScratchDir::new("reads-artwork-edition");
    let track = files.join("01.flac");
    std::fs::copy("tests/fixtures/library/management_full.flac", &track).unwrap();
    let folder_image = solid_png(RED, 4);
    std::fs::write(files.join("cover.png"), &folder_image).unwrap();
    let rig = rig(Some(&track)).await;
    rig.runtime
        .db()
        .write(Lane::Foreground, "edition seed", |tx| {
            tx.execute(
                "UPDATE local_album_external_identities SET release_mbid = ?1",
                [RELEASE],
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    let store = SqliteScanStore::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    store.refresh_album_artwork(&|| false).unwrap();
    rig.archive
        .wire
        .answer(&release_front(RELEASE), 307, &[("location", CDN)], "");
    rig.archive.wire.answer(&release_front(BARE), 404, &[], "");
    let service = rig.service(true);

    let usual = service
        .front_cover(RELEASE, RG, None, RequestPriority::BackgroundSync)
        .await
        .expect("answered")
        .expect("a cover");
    assert_eq!(
        (usual.source.as_str(), usual.bytes),
        ("folder", folder_image),
        "the usual cover prefers local art"
    );

    std::fs::remove_file(files.join("cover.png")).unwrap();
    let embedded = read_cover_art(TrackFile::new(&files, &track))
        .unwrap()
        .expect("the fixture carries a picture");
    let stale = service
        .front_cover(RELEASE, RG, None, RequestPriority::BackgroundSync)
        .await
        .expect("answered")
        .expect("a cover");
    assert_eq!(
        (stale.source.as_str(), stale.bytes, stale.version),
        ("embedded", embedded.clone(), None),
        "the tracks' picture stands in for the deleted folder image"
    );
    let version = art_version(&rig).expect("the folder image is still recorded");
    let (status, headers, body) = get(
        rig.app(true),
        &format!("/api/v3/library/albums/al1/artwork?v={version}"),
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, embedded));
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, no-cache"),
        "never kept for good under the folder image's version"
    );
    assert!(rig.archive.calls().is_empty());

    let edition = service
        .edition_front_cover(RELEASE, RequestPriority::BackgroundSync)
        .await
        .expect("answered")
        .expect("the archive has the release's front");
    assert_eq!(edition.bytes, PNG_BYTES);
    assert_eq!(edition.source, "cover-art-archive");

    let none = service
        .edition_front_cover(BARE, RequestPriority::BackgroundSync)
        .await
        .expect("answered");
    assert!(none.is_none(), "no front for the release is no cover");

    // An archive answer still pending for the release: wait, never the
    // release group's cover (here the album's own art).
    let cache = ArtworkCache::new(
        rig.dir.join("covers"),
        1024 * 1024,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    cache
        .put_unreachable(&format!("caa:release:{PENDING}:full"), 30)
        .await;
    assert_eq!(
        service
            .front_cover(PENDING, RG, None, RequestPriority::BackgroundSync)
            .await,
        Err(CoverPending)
    );
    assert_eq!(service.peek_front_cover(PENDING, RG).await, None);

    rig.archive.wire.answer(
        &release_front(BIG),
        200,
        &[("content-type", "image/png")],
        vec![0u8; 20 * 1024 * 1024 + 1],
    );
    rig.archive.wire.answer(
        &format!("{}-1200", release_front(BIG)),
        307,
        &[("location", CDN)],
        "",
    );
    rig.archive
        .wire
        .answer(CDN, 200, &[("content-type", "image/png")], PNG_BYTES);
    let big = service
        .front_cover(BIG, RG, None, RequestPriority::BackgroundSync)
        .await
        .expect("answered")
        .expect("a cover");
    assert_eq!(
        (big.source.as_str(), big.bytes.as_slice()),
        (CAA_SOURCE, PNG_BYTES),
        "the release's 1200 rendition, not the release group's cover"
    );
    let edition = service
        .edition_front_cover(BIG, RequestPriority::BackgroundSync)
        .await
        .expect("answered")
        .map(|cover| cover.bytes);
    assert_eq!(edition.as_deref(), Some(PNG_BYTES));
    for peeked in [
        service.peek_edition_front_cover(BIG).await,
        service.peek_front_cover(BIG, RG).await,
    ] {
        assert_eq!(
            peeked.flatten().map(|cover| cover.bytes).as_deref(),
            Some(PNG_BYTES)
        );
    }

    let calls = rig.archive.calls();
    assert!(
        calls.iter().all(|url| !url.contains("/release-group/")),
        "never another edition's cover: {calls:?}"
    );
    let asked = |mbid: &str| calls.iter().filter(|url| url.contains(mbid)).count();
    assert_eq!(
        (asked(BARE), asked(PENDING), asked(BIG)),
        (1, 0, 2),
        "{calls:?}"
    );
}

/// An artist image source that names no picture: these tests read album
/// covers only.
struct NoArtistImages;

impl droppedneedle_catalog::artwork::ArtistImageSource for NoArtistImages {
    fn candidates<'a>(
        &'a self,
        _artist_mbid: &'a str,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> futures_util::future::BoxFuture<'a, droppedneedle_catalog::artwork::ArtistImageCandidates>
    {
        Box::pin(async { Default::default() })
    }

    fn fill<'a>(&'a self, _artist_mbid: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

#[tokio::test]
async fn fill_artist_image_populates_source_and_skips_portrait_resolve_when_blob_cached() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingArtistImages {
        fill_calls: Arc<AtomicUsize>,
        candidate_calls: Arc<AtomicUsize>,
    }
    impl droppedneedle_catalog::artwork::ArtistImageSource for CountingArtistImages {
        fn candidates<'a>(
            &'a self,
            _artist_mbid: &'a str,
            _priority: droppedneedle_providers::RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            droppedneedle_catalog::artwork::ArtistImageCandidates,
        > {
            self.candidate_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Default::default() })
        }

        fn fill<'a>(&'a self, _artist_mbid: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
            self.fill_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { true })
        }
    }

    let rig = rig(None).await;
    let fill_calls = Arc::new(AtomicUsize::new(0));
    let candidate_calls = Arc::new(AtomicUsize::new(0));
    let config = crate::common::config_store(&rig.dir.join("settings-fill"));
    let cache = ArtworkCache::new(
        rig.dir.join("covers"),
        1024 * 1024,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let mbid = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    cache
        .put(
            Some(&format!("artist:{mbid}")),
            PNG_BYTES.to_vec(),
            "image/png",
        )
        .await;
    let service = ArtworkService::new(
        cache,
        LocalArtwork::new(
            rig.runtime.db().clone(),
            droppedneedle_kernel::db::manual_covers::beside(rig.runtime.db().path()),
        ),
        Arc::new(rig.archive.providers.coverart.clone()),
        config.live(),
        Arc::new(rig.archive.providers.images.clone()),
        Arc::new(CountingArtistImages {
            fill_calls: Arc::clone(&fill_calls),
            candidate_calls: Arc::clone(&candidate_calls),
        }),
    );

    service.fill_artist_image(mbid).await;
    assert_eq!(
        fill_calls.load(Ordering::SeqCst),
        1,
        "fill_artist_image must populate the background AudioDB cache even when a portrait blob is already on disk"
    );
    assert_eq!(
        candidate_calls.load(Ordering::SeqCst),
        0,
        "cached artist portrait blob must still skip resolve_artist_original"
    );
}

async fn post_json(
    app: Router,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, Vec<(String, String)>, serde_json::Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, json)
}

fn admin_router(covers: Arc<dyn covers::CoverArt>) -> Router {
    with_test_principal(
        covers::routes()
            .with_state(CoversState::new(covers))
            .into_router(),
        test_principal("admin-1", Role::Admin, "s-admin", SessionKind::Standard),
    )
}

fn role_router(covers: Arc<dyn covers::CoverArt>, role: Role) -> Router {
    with_test_principal(
        covers::routes()
            .with_state(CoversState::new(covers))
            .into_router(),
        test_principal("u-role", role, "s-role", SessionKind::Standard),
    )
}

/// `refresh_album_cover` evicts a cached 7-day miss marker, fetches fresh cover
/// art from Cover Art Archive, warms `ReleaseGroup Size500` when `Release Full`
/// succeeded, takes the release's 1200 file (as Library Management does) when
/// its original is too large, falls back to release group when release has no
/// cover, and maps `Missing`, `Unavailable`, and `Unlinked` cleanly.
#[tokio::test]
async fn refresh_album_cover_clears_miss_fetches_warms_rg500_and_handles_outcomes() {
    use droppedneedle_catalog::artwork::covers::{CoverRefreshOutcome, RefreshCoverTarget};

    const RG_REFRESH: &str = "0a1b2c3d-0000-4000-8000-0000000000c0";
    const REL: &str = "0a1b2c3d-0000-4000-8000-0000000000c1";
    const REL_MISS: &str = "0a1b2c3d-0000-4000-8000-0000000000c2";
    const RG_FALLBACK: &str = "0a1b2c3d-0000-4000-8000-0000000000c3";
    const RG_NONE: &str = "0a1b2c3d-0000-4000-8000-0000000000c4";
    const RG_DOWN: &str = "0a1b2c3d-0000-4000-8000-0000000000c5";
    const REL_BIG: &str = "0a1b2c3d-0000-4000-8000-0000000000c6";
    const RG_BIG: &str = "0a1b2c3d-0000-4000-8000-0000000000c7";

    let rig = rig(None).await;
    rig.runtime
        .db()
        .write(Lane::Foreground, "refresh seed", |tx| {
            tx.execute_batch(&format!(
                "UPDATE local_album_external_identities SET release_group_mbid = '{RG_REFRESH}', release_mbid = '{REL}' WHERE local_album_id = 'al1';
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                     album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                     created_at, updated_at) VALUES
                     ('al_unlinked', 'r1', 'g_unlinked', 'Unlinked', 'unlinked', 'Aurora', 'aurora', 'a1', 'automatic', 1, 1);"
            ))
            .map_err(DbError::from)
        })
        .await
        .unwrap();

    let rel_png = solid_png(RED, 200);
    let rg500_png = solid_png(BLUE, 500);
    let fallback_png = solid_png(GREEN, 400);
    let cdn_rel = "https://archive.org/download/mbid-rel/front.png";
    let cdn_rg500 = "https://archive.org/download/mbid-rg/front-500.png";
    let cdn_fb = "https://archive.org/download/mbid-fb/front.png";

    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release/{REL}/front"),
        307,
        &[("location", cdn_rel)],
        "",
    );
    rig.archive.wire.answer(
        cdn_rel,
        200,
        &[("content-type", "image/png")],
        rel_png.as_slice(),
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG_REFRESH}/front-500"),
        307,
        &[("location", cdn_rg500)],
        "",
    );
    rig.archive.wire.answer(
        cdn_rg500,
        200,
        &[("content-type", "image/png")],
        rg500_png.as_slice(),
    );

    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release/{REL_MISS}/front"),
        404,
        &[],
        "",
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG_FALLBACK}/front"),
        307,
        &[("location", cdn_fb)],
        "",
    );
    rig.archive.wire.answer(
        cdn_fb,
        200,
        &[("content-type", "image/png")],
        fallback_png.as_slice(),
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG_NONE}/front"),
        404,
        &[],
        "",
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG_DOWN}/front"),
        503,
        &[],
        "",
    );

    let rel_1200_png = solid_png(YELLOW, 300);
    let rg_big_png = solid_png(MAGENTA, 300);
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release/{REL_BIG}/front"),
        200,
        &[("content-type", "image/png")],
        vec![0u8; droppedneedle_catalog::artwork::MAX_REMOTE_BYTES + 1],
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release/{REL_BIG}/front-1200"),
        200,
        &[("content-type", "image/png")],
        rel_1200_png.as_slice(),
    );
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG_BIG}/front-500"),
        200,
        &[("content-type", "image/png")],
        rg_big_png.as_slice(),
    );

    let service = rig.service(true);
    // Seed 7-day miss markers before refresh.
    service
        .cache()
        .put_miss(&format!("caa:release:{REL}:full"), MISS_TTL_SECS)
        .await;
    service
        .cache()
        .put_miss(&format!("caa:release:{REL}:miss"), MISS_TTL_SECS)
        .await;
    service
        .cache()
        .put_miss(
            &format!("caa:release-group:{RG_REFRESH}:500"),
            MISS_TTL_SECS,
        )
        .await;
    service
        .cache()
        .put_miss(
            &format!("caa:release-group:{RG_REFRESH}:miss"),
            MISS_TTL_SECS,
        )
        .await;
    assert!(service.known_missing().release_group_cover(RG_REFRESH));

    // 1. Refresh owned album: clears misses, fetches Release Full + warms RG Size500.
    let found = service
        .refresh_album_cover(RefreshCoverTarget {
            local_album_id: Some("al1".to_owned()),
            ..Default::default()
        })
        .await
        .expect("refresh ok");
    assert_eq!(found.outcome, CoverRefreshOutcome::Found);
    assert!(!found.has_local_art);
    assert!(found.prefer_local_cover_art);
    assert_eq!(
        found.cover_hash.as_deref(),
        Some(droppedneedle_catalog::artwork::cache::sha256_hex(&rel_png).as_str())
    );
    assert!(
        !service.known_missing().release_group_cover(RG_REFRESH),
        "known_missing cleared"
    );

    // Web UI GET /release-group/{RG_REFRESH}?size=500 is already warm (0 extra CAA calls).
    let calls_before = rig.archive.calls().len();
    let (status, _, body) = get(
        Rig::router(service.clone()),
        &format!("/api/v3/covers/release-group/{RG_REFRESH}?size=500"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, rg500_png);
    assert_eq!(
        rig.archive.calls().len(),
        calls_before,
        "release-group 500 was warmed during refresh"
    );

    // A too-large release original gives way to the release's 1200 file,
    // never the group's, and the organizer then reads that same cover.
    let big = service
        .refresh_album_cover(RefreshCoverTarget {
            release_mbid: Some(REL_BIG.to_owned()),
            release_group_mbid: Some(RG_BIG.to_owned()),
            ..Default::default()
        })
        .await
        .expect("too-large refresh ok");
    let rel_1200_hash = droppedneedle_catalog::artwork::cache::sha256_hex(&rel_1200_png);
    assert_eq!(big.outcome, CoverRefreshOutcome::Found);
    assert_eq!(big.cover_hash.as_deref(), Some(rel_1200_hash.as_str()));
    let calls_before = rig.archive.calls().len();
    let edition = service
        .edition_front_cover(
            REL_BIG,
            droppedneedle_providers::RequestPriority::BackgroundSync,
        )
        .await
        .expect("edition cover cached")
        .expect("edition cover found");
    assert_eq!(edition.hash, rel_1200_hash);
    assert_eq!(
        rig.archive.calls().len(),
        calls_before,
        "served from the cache"
    );

    // 2. Release 404 falls back to ReleaseGroup Full and warms RG Size500 locally.
    let fallback = service
        .refresh_album_cover(RefreshCoverTarget {
            release_mbid: Some(REL_MISS.to_owned()),
            release_group_mbid: Some(RG_FALLBACK.to_owned()),
            ..Default::default()
        })
        .await
        .expect("fallback refresh ok");
    assert_eq!(fallback.outcome, CoverRefreshOutcome::Found);
    assert!(
        service
            .cache()
            .holds(&format!("caa:release-group:{RG_FALLBACK}:500")),
        "release-group 500 warmed from Full bytes"
    );

    // 3. Missing (404)
    let missing = service
        .refresh_album_cover(RefreshCoverTarget {
            release_group_mbid: Some(RG_NONE.to_owned()),
            ..Default::default()
        })
        .await
        .expect("missing ok");
    assert_eq!(missing.outcome, CoverRefreshOutcome::Missing);
    assert_eq!(missing.cover_hash, None);

    // 4. Unavailable (503)
    let unavailable = service
        .refresh_album_cover(RefreshCoverTarget {
            release_group_mbid: Some(RG_DOWN.to_owned()),
            ..Default::default()
        })
        .await
        .expect("unavailable ok");
    assert_eq!(unavailable.outcome, CoverRefreshOutcome::Unavailable);
    assert_eq!(unavailable.cover_hash, None);

    // 5. Unlinked local album makes 0 outbound CAA calls.
    let calls_before_unlinked = rig.archive.calls().len();
    let unlinked = service
        .refresh_album_cover(RefreshCoverTarget {
            local_album_id: Some("al_unlinked".to_owned()),
            ..Default::default()
        })
        .await
        .expect("unlinked ok");
    assert_eq!(unlinked.outcome, CoverRefreshOutcome::Unlinked);
    assert_eq!(unlinked.cover_hash, None);
    assert_eq!(
        rig.archive.calls().len(),
        calls_before_unlinked,
        "unlinked album makes zero outbound CAA calls"
    );
}

/// An older in-flight `page:` fetch that started before `refresh_album_cover`
/// is not joined by it and cannot overwrite the refreshed cache entry with
/// stale bytes or a stale 7-day miss marker; nor does the refresh wait on
/// background originals holding every download turn.
#[tokio::test]
async fn stale_inflight_page_fetch_cannot_overwrite_refresh_album_cover() {
    use droppedneedle_catalog::artwork::covers::{
        CoverArt as _, CoverRefreshOutcome, RefreshCoverTarget,
    };
    use droppedneedle_catalog::artwork::remote::RemoteCovers;
    use droppedneedle_providers::coverart::{ArtworkBytes, DownloadSize, EntityKind};
    use droppedneedle_providers::{ProviderError, RequestPriority};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;

    /// Holds the first call for [`RG`] (answering `first_answer`) and every
    /// background call until released; answers the rest at once.
    struct GatedCovers {
        entered: Arc<Semaphore>,
        released: Arc<Semaphore>,
        rg_calls: AtomicUsize,
        first_answer: Option<Vec<u8>>,
        second_answer: Vec<u8>,
    }

    impl RemoteCovers for GatedCovers {
        fn front<'a>(
            &'a self,
            _entity: EntityKind,
            mbid: &'a str,
            _size: DownloadSize,
            priority: RequestPriority,
        ) -> futures_util::future::BoxFuture<'a, Result<Option<ArtworkBytes>, ProviderError>>
        {
            let first_rg = mbid == RG && self.rg_calls.fetch_add(1, Ordering::SeqCst) == 0;
            let held = first_rg || priority == RequestPriority::BackgroundSync;
            let answer = if first_rg {
                self.first_answer.clone()
            } else {
                Some(self.second_answer.clone())
            };
            Box::pin(async move {
                if held {
                    self.entered.add_permits(1);
                    let _ = self.released.acquire().await;
                }
                Ok(answer.map(|bytes| ArtworkBytes {
                    bytes,
                    content_type: "image/png".to_owned(),
                }))
            })
        }
    }

    // Background originals for other releases, enough to take every turn.
    const BUSY: [&str; 2] = [
        "0a1b2c3d-0000-4000-8000-0000000000d1",
        "0a1b2c3d-0000-4000-8000-0000000000d2",
    ];

    let stale_png = solid_png(RED, 200);
    let fresh_png = solid_png(BLUE, 200);
    let fresh_hash = droppedneedle_catalog::artwork::cache::sha256_hex(&fresh_png);

    for (label, stale_answer) in [
        ("stale bytes", Some(stale_png.clone())),
        ("stale 404 miss", None),
    ] {
        let rig = rig(None).await;
        let entered = Arc::new(Semaphore::new(0));
        let released = Arc::new(Semaphore::new(0));
        let remote = Arc::new(GatedCovers {
            entered: Arc::clone(&entered),
            released: Arc::clone(&released),
            rg_calls: AtomicUsize::new(0),
            first_answer: stale_answer,
            second_answer: fresh_png.clone(),
        });
        let config = crate::common::config_store(&rig.dir.join(format!("settings-{label}")));
        let cache = ArtworkCache::new(
            rig.dir.join(format!("covers-{label}")),
            1024 * 1024,
            Arc::new(SystemClock),
        );
        let service = Arc::new(ArtworkService::new(
            cache.clone(),
            LocalArtwork::new(
                rig.runtime.db().clone(),
                droppedneedle_kernel::db::manual_covers::beside(rig.runtime.db().path()),
            ),
            remote,
            config.live(),
            Arc::new(rig.archive.providers.images.clone()),
            Arc::new(NoArtistImages),
        ));

        let busy: Vec<_> = BUSY
            .iter()
            .map(|release| {
                let service = Arc::clone(&service);
                tokio::spawn(async move {
                    service
                        .edition_front_cover(release, RequestPriority::BackgroundSync)
                        .await
                })
            })
            .collect();
        // Start a `page:` fetch of the original refresh asks for, which
        // pauses mid-flight.
        let svc_page = Arc::clone(&service);
        let page_task = tokio::spawn(async move { svc_page.release_group_cover(RG, None).await });
        // A page's original never waits for a background turn (held until
        // the background flights end, past PATIENCE).
        let _all_held = tokio::time::timeout(crate::common::PATIENCE, entered.acquire_many(3))
            .await
            .expect("the page's original does not wait for a background turn");

        // Admin clicks Refresh cover while the old `page:` fetch is still in flight.
        let refreshed = service
            .refresh_album_cover(RefreshCoverTarget {
                release_group_mbid: Some(RG.to_owned()),
                ..Default::default()
            })
            .await
            .expect("refresh completes without blocking on stale page flight");
        assert_eq!(refreshed.outcome, CoverRefreshOutcome::Found, "{label}");
        assert_eq!(refreshed.cover_hash.as_deref(), Some(fresh_hash.as_str()));

        // Now let the old `page:` fetch and the background ones finish, then
        // drain all flights deterministically before inspecting cache entries.
        released.add_permits(8);
        let _ = page_task.await;
        for task in busy {
            let _ = task.await;
        }
        tokio::time::timeout(crate::common::PATIENCE, service.drain_flights())
            .await
            .expect("flights drain");

        let key_500 = format!("caa:release-group:{RG}:500");
        let miss_key = format!("caa:release-group:{RG}:miss");
        assert_eq!(
            cache.key(&format!("caa:release-group:{RG}:full")).await,
            Some(KeyEntry::Hit {
                hash: fresh_hash.clone(),
                content_type: "image/png".to_owned(),
            }),
            "{label}: refreshed original must not be overwritten"
        );
        assert_eq!(
            cache.key(&key_500).await,
            Some(KeyEntry::Hit {
                hash: fresh_hash.clone(),
                content_type: "image/png".to_owned(),
            }),
            "{label}: refreshed 500 entry must not be overwritten"
        );
        assert_eq!(
            cache.key(&miss_key).await,
            None,
            "{label}: stale 404 must not write a 7-day miss marker"
        );
    }
}

/// `POST /api/v3/covers/refresh` enforces admin auth (403 for user/trusted),
/// validates target & MBIDs (400), returns 404 on unknown/retired local album,
/// never counts dangling embedded artwork rows as `has_local_art`, and maps
/// `StoreError::Busy` to 503 `SERVER_BUSY`.
#[tokio::test]
async fn refresh_album_cover_http_route_enforces_admin_validation_and_error_mapping() {
    use droppedneedle_catalog::artwork::covers::RefreshCoverError;
    use droppedneedle_catalog::local::stores::StoreError;
    use droppedneedle_catalog::test_support::FakeCoverArt;

    let rig = rig(None).await;
    rig.runtime
        .db()
        .write(Lane::Foreground, "http refresh seed", |tx| {
            tx.execute_batch(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                     album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                     retired_into_album_id, created_at, updated_at) VALUES
                     ('al_retired', 'r1', 'g_ret', 'Retired', 'retired', 'Aurora', 'aurora', 'a1', 'automatic', 'al1', 1, 1);
                 INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at)
                     VALUES ('al1', 'embedded', 'missing-track-id', 'dead-sha', 1, 10);",
            )
            .map_err(DbError::from)
        })
        .await
        .unwrap();
    rig.archive.wire.answer(
        &format!("{COVER_ART_ARCHIVE_BASE}/release-group/{RG}/front"),
        307,
        &[("location", CDN)],
        "",
    );
    let service = rig.service(true);

    // Non-admin roles (User and Trusted) are refused with 403.
    for role in [Role::User, Role::Trusted] {
        let (status, _, body) = post_json(
            role_router(service.clone(), role),
            "/api/v3/covers/refresh",
            serde_json::json!({ "release_group_mbid": RG }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role:?}: {body}");
    }

    // Empty `{}` and malformed MBID -> 400 INVALID_INPUT.
    let (status, _, body) = post_json(
        admin_router(service.clone()),
        "/api/v3/covers/refresh",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT");

    let (status, _, body) = post_json(
        admin_router(service.clone()),
        "/api/v3/covers/refresh",
        serde_json::json!({ "release_mbid": "not-a-uuid" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT");

    // Unknown or retired local_album_id -> 404 NOT_FOUND.
    for missing_id in ["no-such-album", "al_retired"] {
        let (status, _, body) = post_json(
            admin_router(service.clone()),
            "/api/v3/covers/refresh",
            serde_json::json!({ "local_album_id": missing_id }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing_id}: {body}");
    }

    // Admin POST on album with a dangling embedded artwork row -> 200 with has_local_art == false.
    let (status, _, body) = post_json(
        admin_router(service.clone()),
        "/api/v3/covers/refresh",
        serde_json::json!({ "local_album_id": "al1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "found");
    assert_eq!(
        body["has_local_art"], false,
        "dangling embedded artwork row must not count as servable local art"
    );
    assert_eq!(body["prefer_local_cover_art"], true);
    assert!(body["cover_hash"].is_string());

    // StoreError::Busy -> 503 SERVER_BUSY with Retry-After: 1.
    let busy_covers = Arc::new(FakeCoverArt::empty().with_refresh_result(Err(
        RefreshCoverError::Store(StoreError::Busy("album cover identities".to_owned())),
    )));
    let (status, headers, body) = post_json(
        admin_router(busy_covers),
        "/api/v3/covers/refresh",
        serde_json::json!({ "local_album_id": "al1" }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "SERVER_BUSY");
    assert_eq!(header(&headers, "retry-after"), Some("1"));
}

/// Dropping the raw-MBID indexes on `local_album_external_identities` routes
/// `ART_OF_GROUP`, `ART_OF_RELEASE`, and `GROUP_ART_IN` through the `_lower`
/// twins; uppercase stored or queried MBIDs must still resolve cleanly.
#[tokio::test]
async fn artwork_and_group_art_lookups_match_uppercase_mbids() {
    let rig = rig(None).await;
    let cover_file = rig.dir.join("folder.png");
    std::fs::write(&cover_file, PNG_BYTES).unwrap();
    let cover_str = cover_file.to_string_lossy().into_owned();
    let rg_upper = "0A1B2C3D-0000-4000-8000-00000000AABB";
    let rg_lower = rg_upper.to_ascii_lowercase();
    let rel_upper = "1A2B3C4D-0000-4000-8000-00000000CCDD";
    let rel_lower = rel_upper.to_ascii_lowercase();

    rig.runtime
        .db()
        .write_blocking(Lane::Background, "test.seed_upper_art", |tx| {
            tx.execute(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                 VALUES ('ar-up', 'Upper Artist', 'upper artist', 'person', 1, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, album_artist_name, grouping_source, created_at, updated_at) \
                 VALUES ('al-up', 'r1', 'g-up', 'Upper Album', 'upper album', \
                 'ar-up', 'Upper Artist', 'automatic', 1, 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO local_album_external_identities \
                 (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
                  selected_at) \
                 VALUES ('al-up', 'musicbrainz', ?1, ?2, 'automatic', 1)",
                rusqlite::params![rg_upper, rel_upper],
            )?;
            tx.execute(
                "INSERT INTO local_album_artwork \
                 (local_album_id, source, source_locator, content_hash, version, updated_at) \
                 VALUES ('al-up', 'folder', ?1, 'hash-up', 1, 1)",
                rusqlite::params![cover_str],
            )?;
            Ok::<_, DbError>(())
        })
        .unwrap();

    let local_art = LocalArtwork::new(
        rig.runtime.db().clone(),
        droppedneedle_kernel::db::manual_covers::beside(rig.runtime.db().path()),
    );
    for probe in [rg_lower.as_str(), rg_upper] {
        let found = local_art.by_release_group(probe).await.unwrap();
        assert_eq!(
            found.as_ref().map(|a| a.album_id.as_str()),
            Some("al-up"),
            "ART_OF_GROUP must match {probe}"
        );
    }
    for probe in [rel_lower.as_str(), rel_upper] {
        let found = local_art.by_release(probe).await.unwrap();
        assert_eq!(
            found.as_ref().map(|a| a.album_id.as_str()),
            Some("al-up"),
            "ART_OF_RELEASE must match {probe}"
        );
    }

    let catalog = droppedneedle_catalog::local::store::LocalCatalog::new(rig.runtime.db().clone());
    let with_art = catalog
        .release_groups_with_art(&[
            rg_upper.to_owned(),
            "00000000-0000-4000-8000-000000000000".to_owned(),
        ])
        .await
        .unwrap();
    assert!(
        with_art.contains(&rg_lower),
        "GROUP_ART_IN must return lowercased MBID for uppercase stored/queried id: {with_art:?}"
    );
    assert_eq!(with_art.len(), 1);
}
