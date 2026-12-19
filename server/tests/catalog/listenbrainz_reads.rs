//! ListenBrainz reads follow the admin's switch: on unless an admin turns
//! them off, an old stored instance account never turns them off, and a
//! section that does not read reads nothing. A read lends the person's own
//! link when they have one, genre answers are kept, and Discover reads
//! nothing from ListenBrainz while it is off.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, Uri};
use axum::middleware;
use axum::response::IntoResponse;
use droppedneedle_auth::session::middleware::require_session;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::discover::listening::{Ask, ListeningData};
use droppedneedle_catalog::discover::models::PromptService;
use droppedneedle_catalog::discover::wiring::live_network;
use droppedneedle_catalog::enrichment::library::LiveEnrichment;
use droppedneedle_catalog::lyrics::OnlineLyrics;
use droppedneedle_catalog::metadata::library::LocalCatalog;
use droppedneedle_catalog::metadata::upstream::{LiveCatalogSettings, Upstream};
use droppedneedle_catalog::metadata::{self, Catalog, CatalogDeps};
use droppedneedle_catalog::search::enrichment::SearchCounts;
use droppedneedle_catalog::search::models::{ArtistEnrichmentRequest, EnrichmentBatchRequest};
use droppedneedle_kernel::http_client::HttpClientFactory;
use droppedneedle_kernel::runtime_config::sections::{ListenBrainzSettings, ListenSource};
use droppedneedle_library::management::enrich::{EnrichmentPort as _, GenreAnswer};
use droppedneedle_providers::executor::Method;
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::{
    ProviderEndpoints, Providers, RequestPriority, ReqwestWire, listenbrainz,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::auth::AuthRig;
use crate::common::{PATIENCE, ScratchDir};
use crate::discover_queue::{discover_deps, discover_inputs};

const USER: &str = "user-ada";
/// OK Computer, the release group the recorded genre answer is for.
const ALBUM: &str = "b1392450-e666-3926-a536-22c65f834433";
const COUNTS: &str = include_str!("../fixtures/listenbrainz/popularity_artist_post.json");
const GROUPS: &str = include_str!("../fixtures/listenbrainz/top_release_groups_radiohead.json");
const GENRES: &str = include_str!("../fixtures/listenbrainz/release_group_metadata.json");
const SITEWIDE: &str = include_str!("../fixtures/listenbrainz/sitewide_artists.json");
/// Radiohead, whose top albums the recorded answer holds.
const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const MUSICBRAINZ: &str = "https://musicbrainz.test/ws/2";
/// Five of Radiohead's release groups, as recorded from a browse.
const BROWSE: &str = include_str!("../fixtures/musicbrainz/browse_release_groups_radiohead.json");
const GROUP_COUNTS: &str =
    include_str!("../fixtures/listenbrainz/popularity_release_group_radiohead_post.json");

/// The recorded browse page as a whole discography of five.
fn whole_discography() -> String {
    let mut page: serde_json::Value = serde_json::from_str(BROWSE).expect("fixture parses");
    page["release-group-count"] = 5.into();
    page.to_string()
}

fn endpoints() -> ProviderEndpoints {
    ProviderEndpoints {
        listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
        listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
        musicbrainz: MUSICBRAINZ.to_owned(),
        brainzmash: MUSICBRAINZ.to_owned(),
        ..ProviderEndpoints::closed()
    }
}

fn seed(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

fn lb(path: &str) -> String {
    format!("{}/1/{path}", listenbrainz::DEFAULT_BASE_URL)
}

fn labs() -> String {
    format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL)
}

/// A labs list naming Radiohead alone, in the recorded rows' shape.
fn like_radiohead() -> String {
    serde_json::json!([{"artist_mbid": RADIOHEAD, "name": "Radiohead", "score": 10,
        "reference_mbid": null}])
    .to_string()
}

/// The catalog, search counts and genre lookups over `rig`'s live
/// settings, sending to a scripted ListenBrainz.
struct Reads {
    catalog: Catalog,
    counts: SearchCounts,
    genres: LiveEnrichment,
    wire: Arc<ScriptedWire>,
}

impl Reads {
    fn new(rig: &AuthRig) -> Self {
        Self::over(rig, &[whole_discography()])
    }

    /// The reads with MusicBrainz answering Radiohead's discography with
    /// `discographies` in turn, the last one again after that.
    fn over(rig: &AuthRig, discographies: &[String]) -> Self {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer(
            &lb(&format!(
                "popularity/top-release-groups-for-artist/{RADIOHEAD}"
            )),
            200,
            &[],
            GROUPS,
        );
        wire.answer(&lb("metadata/release_group/"), 200, &[], GENRES);
        wire.on(
            Method::Post,
            &lb("popularity/artist"),
            Scripted::Answer {
                status: 200,
                headers: Vec::new(),
                body: COUNTS.as_bytes().to_vec(),
            },
        );
        for discography in discographies {
            wire.answer(
                &format!("{MUSICBRAINZ}/release-group"),
                200,
                &[],
                discography.clone(),
            );
        }
        wire.on(
            Method::Post,
            &lb("popularity/release-group"),
            Scripted::Answer {
                status: 200,
                headers: Vec::new(),
                body: GROUP_COUNTS.as_bytes().to_vec(),
            },
        );
        let providers = Arc::new(Providers::unpaced_at(wire.clone(), endpoints()));
        let listening = crate::common::listening_store(&rig.platform);
        let upstream = || {
            Upstream::new(
                providers.clone(),
                Arc::new(LiveCatalogSettings::new(&rig.config)),
                listening.clone(),
            )
        };
        let catalog = Catalog::new(
            upstream(),
            LocalCatalog::new(rig.platform.db.clone()),
            crate::common::bundles::quiet_page_sources(
                &rig.platform.db,
                rig.platform.clock.clone(),
            ),
        );
        let counts = SearchCounts::new(&providers, rig.config.live(), listening.clone());
        let genres = LiveEnrichment::new(
            upstream(),
            droppedneedle_catalog::test_support::artwork(&rig.platform, &providers),
            OnlineLyrics::new(&providers, rig.config.live()),
            providers.acoustid.clone(),
            rig.config.live(),
        );
        Self {
            catalog,
            counts,
            genres,
            wire,
        }
    }

    /// Queue `body` as labs' next answer; the last one queued repeats.
    fn labs(&self, body: &str) {
        self.wire.answer(&labs(), 200, &[], body);
    }

    /// Requests sent to ListenBrainz and its labs host so far.
    fn sent(&self) -> usize {
        self.wire
            .sent()
            .iter()
            .filter(|sent| {
                let url = sent.url.as_str();
                url.starts_with(listenbrainz::DEFAULT_BASE_URL)
                    || url.starts_with(listenbrainz::LABS_BASE_URL)
            })
            .count()
    }

    /// The authorization headers of the listener-count reads so far.
    fn lent(&self) -> Vec<Option<String>> {
        self.lent_to("popularity/artist")
    }

    /// The authorization headers of the reads to paths ending `path`.
    fn lent_to(&self, path: &str) -> Vec<Option<String>> {
        self.wire
            .sent()
            .iter()
            .filter(|sent| sent.url.path().ends_with(path))
            .map(|sent| {
                sent.headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                    .map(|(_, value)| value.clone())
            })
            .collect()
    }
}

/// With no row, or an old row whose instance account is switched off,
/// recommendations read ListenBrainz. Switched off, the album and artist
/// shelves say so, genres answer "off", search has no ListenBrainz counts
/// and nothing is sent. A row that does not read sends nothing either, and
/// genres stay unanswered so the work waits. Switched back on, the shelf
/// the off answers left empty fills.
#[tokio::test]
async fn listenbrainz_reads_are_on_unless_switched_off() {
    let rig = AuthRig::new("listenbrainz-reads").await;
    rig.seed_user("ada", Role::User).await;
    let reads = Reads::new(&rig);
    let store = |text: &str| {
        rig.config
            .replace_stored_for_test("listenbrainz_settings", text)
            .expect("stored");
    };

    for (case, stored, n) in [
        ("no row", None, 1),
        (
            "old instance account",
            Some(r#"{"enabled": false, "username": "x", "user_token": ""}"#),
            2,
        ),
    ] {
        if let Some(text) = stored {
            store(text);
        }
        reads.labs(&like_radiohead());
        let before = reads.sent();
        let similar = reads
            .catalog
            .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(n), 4)
            .await
            .unwrap();
        assert_eq!(
            (similar.source, similar.configured),
            (ListenSource::Listenbrainz, true),
            "{case}"
        );
        assert!(!similar.albums.is_empty(), "{case}");
        assert!(reads.sent() > before, "{case}: ListenBrainz was asked");
    }

    for (case, stored) in [
        ("switched off", r#"{"reads_enabled": false}"#),
        ("does not read", r#"{"reads_enabled": "yes"}"#),
    ] {
        store(stored);
        let before = reads.sent();
        let similar = reads
            .catalog
            .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(9), 4)
            .await
            .unwrap();
        assert_eq!(
            (similar.source, similar.configured),
            (ListenSource::Listenbrainz, false),
            "{case}"
        );
        let section = reads
            .catalog
            .similar_artists(
                &crate::common::whole_view(USER),
                &seed(9),
                5,
                None,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
        assert_eq!(
            (section.source, section.configured),
            (ListenSource::Listenbrainz, false),
            "{case}"
        );
        let counts = reads
            .counts
            .enrich(
                USER,
                EnrichmentBatchRequest {
                    artists: vec![ArtistEnrichmentRequest {
                        musicbrainz_id: seed(9),
                        name: "Someone".to_owned(),
                    }],
                    albums: Vec::new(),
                },
            )
            .await;
        assert_eq!(counts.source, None, "{case}");
        let genres = reads.genres.listenbrainz_genres(ALBUM, false).await;
        if case == "switched off" {
            assert_eq!(genres, Ok(GenreAnswer::Off), "{case}");
        } else {
            assert!(genres.is_err(), "{case}: genres stay unanswered");
        }
        assert_eq!(reads.sent(), before, "{case}: nothing reached ListenBrainz");
    }

    store("{}");
    let before = reads.sent();
    let back_on = reads
        .catalog
        .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(9), 4)
        .await
        .unwrap();
    assert!(back_on.configured);
    assert!(!back_on.albums.is_empty(), "no empty answer was kept");
    assert!(reads.sent() > before, "ListenBrainz was asked");
}

/// Similar artists' counts are public facts: the read goes out with no
/// one's link, from a linked person's page or an unlinked one's.
#[tokio::test]
async fn similar_artist_counts_lend_no_link() {
    let rig = AuthRig::new("listenbrainz-lend").await;
    rig.seed_user("ada", Role::User).await;
    rig.seed_user("bob", Role::User).await;
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(USER, "ada-lb", "ada-token")
        .await
        .expect("link");
    let reads = Reads::new(&rig);
    // Each artist has a neighbour of its own, so each read counts one.
    let asks = [(USER, seed(3), seed(30)), ("user-bob", seed(4), seed(40))];
    for (_, artist, neighbour) in &asks {
        reads.labs(
            &serde_json::json!([{"artist_mbid": neighbour, "name": "Someone",
                "score": 10, "reference_mbid": artist}])
            .to_string(),
        );
    }
    for (user, artist, _) in &asks {
        reads
            .catalog
            .similar_artists(
                &crate::common::whole_view(user),
                artist,
                5,
                None,
                RequestPriority::UserInitiated,
            )
            .await
            .unwrap();
    }
    assert_eq!(reads.lent(), [None, None], "no token is sent");
}

/// Artist top albums work keyless via MusicBrainz discography + anonymous
/// ListenBrainz popularity counts (no token lent, no `needs_account`).
/// ListenBrainz's own top-recordings endpoint still requires a linked account:
/// when keyless Deezer also has nothing, an unlinked read sends nothing to
/// ListenBrainz, keeps nothing under the shared key, and reports
/// `needs_account` so a linked person reading next still fetches from
/// ListenBrainz.
#[tokio::test]
async fn an_unlinked_read_keeps_nothing_a_linked_one_needs() {
    let rig = AuthRig::new("listenbrainz-unlinked").await;
    rig.seed_user("ada", Role::User).await;
    rig.seed_user("bob", Role::User).await;
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(USER, "ada-lb", "ada-token")
        .await
        .expect("link");
    let reads = Reads::new(&rig);
    reads.wire.answer(
        &lb(&format!("popularity/top-recordings-for-artist/{RADIOHEAD}")),
        200,
        &[],
        serde_json::json!([
            {
                "recording_mbid": "11111111-1111-4111-8111-111111111111",
                "recording_name": "Creep",
                "artist_name": "Radiohead",
                "release_mbid": "22222222-2222-4222-8222-222222222222",
                "release_name": "Pablo Honey",
                "total_listen_count": 50000
            }
        ])
        .to_string(),
    );
    reads.wire.on(
        Method::Post,
        &lb("metadata/recording/"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        },
    );
    let artist = RADIOHEAD;

    // Keyless top albums: works without a token, lends no token, and does not
    // pollute ListenBrainz's linked `top_album_refs` cache key.
    let unlinked_albums = reads
        .catalog
        .top_albums(
            &crate::common::whole_view("user-bob"),
            artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(unlinked_albums.source, ListenSource::Listenbrainz);
    assert!(!unlinked_albums.albums.is_empty(), "{unlinked_albums:?}");
    assert!(unlinked_albums.needs_account.is_empty());
    assert_eq!(
        reads.lent_to("popularity/release-group"),
        [None],
        "keyless top albums sends no token"
    );

    // A linked user visiting next still fetches ListenBrainz's full
    // `top-release-groups-for-artist` with their own token (unpolluted).
    let linked_albums = reads
        .catalog
        .top_albums(
            &crate::common::whole_view(USER),
            artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(linked_albums.source, ListenSource::Listenbrainz);
    assert!(!linked_albums.albums.is_empty(), "{linked_albums:?}");
    assert!(linked_albums.needs_account.is_empty());
    assert_eq!(
        reads.lent_to(&format!(
            "popularity/top-release-groups-for-artist/{RADIOHEAD}"
        )),
        [Some("Token ada-token".to_owned())],
        "unlinked keyless top albums must not pollute the linked ListenBrainz cache key"
    );

    // Top songs with Deezer closed: unlinked sends nothing to ListenBrainz
    // and keeps nothing under ListenBrainz's shared top-songs key.
    let sent_before_songs = reads.sent();
    let unlinked_songs = reads
        .catalog
        .top_songs(
            "user-bob",
            artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert!(unlinked_songs.songs.is_empty());
    assert_eq!(
        (
            &unlinked_songs.needs_account,
            &unlinked_songs.unavailable_sources
        ),
        (&vec![ListenSource::Listenbrainz], &Vec::new()),
        "an account is needed when keyless Deezer also has nothing, nothing is down"
    );
    assert_eq!(
        reads.sent(),
        sent_before_songs,
        "nothing was sent to ListenBrainz without a token"
    );

    let linked_songs = reads
        .catalog
        .top_songs(
            USER,
            artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(linked_songs.source, ListenSource::Listenbrainz);
    assert!(!linked_songs.songs.is_empty(), "{linked_songs:?}");
    assert!(linked_songs.needs_account.is_empty());
    assert_eq!(
        reads.lent_to(&format!("popularity/top-recordings-for-artist/{RADIOHEAD}")),
        [Some("Token ada-token".to_owned())],
        "nothing was kept under the shared ListenBrainz key, so the linked read went out"
    );
}

/// No album list lends a token, the listening data's or the album page's,
/// for a linked person or anyone else. With ListenBrainz reads off the
/// list still answers, newest first, and nothing is sent to ListenBrainz.
#[tokio::test]
async fn album_lists_lend_no_token_and_answer_with_listenbrainz_off() {
    let rig = AuthRig::new("listenbrainz-album-lists").await;
    rig.seed_user("ada", Role::User).await;
    rig.seed_user("bob", Role::User).await;
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(USER, "ada-lb", "ada-token")
        .await
        .expect("link");
    let reads = Reads::new(&rig);
    let dir = ScratchDir::new("listenbrainz-album-lists");
    // Its own provider cache; the kept list is cleared before the album
    // page reads, so that read is sent too.
    let inputs = discover_inputs(
        &rig,
        &dir,
        Providers::unpaced_at(reads.wire.clone(), endpoints()),
    );
    let listening = ListeningData::new(
        live_network(&inputs, &rig.config),
        inputs.providers.cache.clone(),
        KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone()),
    );

    for user in [USER, "user-bob"] {
        let albums = listening
            .artist_albums(user, RADIOHEAD, 10, &Ask::person())
            .await
            .expect("the albums read");
        assert_eq!(albums.len(), 5, "{user}");
    }
    droppedneedle_catalog::discover::facts::clear(&rig.platform.db)
        .await
        .expect("kept facts cleared");
    reads.labs(&like_radiohead());
    let similar = reads
        .catalog
        .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(1), 4)
        .await
        .unwrap();
    assert!(!similar.albums.is_empty());
    let lent = reads.lent_to("popularity/release-group");
    assert_eq!(lent, [None, None], "one count read each, with no token");

    rig.config
        .save_blocking(ListenBrainzSettings {
            reads_enabled: false,
        })
        .expect("off");
    let before = reads.sent();
    let dated: Vec<String> = listening
        .artist_albums(USER, RADIOHEAD, 10, &Ask::person())
        .await
        .expect("the albums read")
        .into_iter()
        .map(|row| row.album.title)
        .collect();
    assert_eq!(
        dated,
        [
            "Kid A",
            "OK Computer",
            "Radiotick Tracks 2",
            "The Bends",
            "Pablo Honey"
        ]
    );
    assert_eq!(reads.sent(), before, "nothing reached ListenBrainz");
}

/// An album page built while a similar artist's discography is still
/// being read is shown without that artist's albums and is not kept: the
/// next visit has them.
#[tokio::test]
async fn an_album_page_built_before_a_discography_is_whole_is_not_kept() {
    let rig = AuthRig::new("listenbrainz-album-page-partial").await;
    rig.seed_user("ada", Role::User).await;
    // The recorded page as answered: 5 of 587 groups, so the rest is read
    // in the background.
    let reads = Reads::over(&rig, &[BROWSE.to_owned(), whole_discography()]);
    reads.labs(&like_radiohead());

    let first = reads
        .catalog
        .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(2), 4)
        .await
        .unwrap();
    assert!(first.albums.is_empty(), "{first:?}");
    let next = reads
        .catalog
        .similar_albums(&crate::common::whole_view(USER), ALBUM, &seed(2), 4)
        .await
        .unwrap();
    assert!(!next.albums.is_empty(), "the first answer was not kept");
}

/// Two genre plans for the same album ask ListenBrainz once.
#[tokio::test]
async fn genre_answers_are_kept() {
    let rig = AuthRig::new("listenbrainz-genres").await;
    let reads = Reads::new(&rig);
    let first = reads.genres.listenbrainz_genres(ALBUM, true).await;
    let second = reads.genres.listenbrainz_genres(ALBUM, true).await;
    assert!(matches!(&first, Ok(GenreAnswer::Genres(tags)) if !tags.is_empty()));
    assert_eq!(first, second);
    assert_eq!(reads.sent(), 1, "the second plan read the kept answer");
}

/// The album page reads each recording's counts once: editions and singles
/// sharing recordings reuse the kept rows, a recording ListenBrainz has no
/// count for is left out, and a long list goes out in recorded batch sizes.
#[tokio::test]
async fn album_popularity_keeps_counts_by_recording() {
    let rig = AuthRig::new("album-popularity").await;
    rig.seed_user("ada", Role::User).await;
    let token = "dn-album-popularity-test-token-00001";
    rig.sign_in(USER, token).await;
    let reads = Reads::new(&rig);
    let popularity = lb("popularity/recording");
    let answer = json!([
        { "recording_mbid": seed(1), "total_listen_count": 400, "total_user_count": 80 },
        { "recording_mbid": seed(2), "total_listen_count": 800, "total_user_count": 21 },
        { "recording_mbid": seed(3), "total_listen_count": null, "total_user_count": null },
        { "recording_mbid": seed(4), "total_listen_count": 900, "total_user_count": 1 },
        { "recording_mbid": seed(5), "total_listen_count": 200, "total_user_count": 14 },
        { "recording_mbid": seed(6), "total_listen_count": 1000, "total_user_count": 999 },
        { "recording_mbid": seed(7), "total_listen_count": 1200, "total_user_count": 1000 },
        { "recording_mbid": seed(8), "total_listen_count": 8400, "total_user_count": 2100 },
        { "recording_mbid": seed(9), "total_listen_count": 1500, "total_user_count": 1200 },
        { "recording_mbid": seed(10), "total_listen_count": 3300, "total_user_count": 1900 }
    ]);
    reads.wire.on(
        Method::Post,
        &popularity,
        Scripted::Answer {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&answer).unwrap(),
        },
    );
    let app = metadata::routes()
        .with_state(CatalogDeps {
            catalog: reads.catalog.clone(),
        })
        .into_router()
        .layer(middleware::from_fn_with_state(
            rig.session_gate(),
            require_session,
        ));

    let rank = async |ids: Vec<String>| {
        let reply = app
            .clone()
            .oneshot(
                Request::post("/api/v3/albums/track-popularity")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "recording_mbids": ids }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let body = to_bytes(reply.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()
    };

    let counts =
        |listens: u64, listeners: u64| json!({ "listens": listens, "listeners": listeners });
    let ranked = rank((1..=16).rev().map(seed).collect()).await;
    assert_eq!(
        ranked["recordings"],
        json!({ (seed(1)): counts(400, 80), (seed(2)): counts(800, 21),
                (seed(4)): counts(900, 1), (seed(5)): counts(200, 14),
                (seed(6)): counts(1000, 999), (seed(7)): counts(1200, 1000),
                (seed(8)): counts(8400, 2100), (seed(9)): counts(1500, 1200),
                (seed(10)): counts(3300, 1900) })
    );
    assert_eq!(
        rank(vec![seed(7)]).await,
        json!({ "recordings": { (seed(7)): counts(1200, 1000) } })
    );
    assert_eq!(
        reads.sent(),
        1,
        "editions and singles reuse cached recording counts"
    );

    let batch = u32::try_from(listenbrainz::RECORDING_POPULARITY_BATCH).unwrap();
    rank((100..101 + batch).map(seed).collect()).await;
    assert_eq!(
        reads.sent(),
        3,
        "one more than a batch goes out in two reads"
    );
}

/// Search and the album page keep one row per recording: counts search
/// filled are what the album page ranks by, with no second read.
#[tokio::test]
async fn search_and_album_pages_share_recording_counts() {
    let rig = AuthRig::new("album-popularity-shared").await;
    rig.seed_user("ada", Role::User).await;
    let token = "dn-album-popularity-test-token-00002";
    rig.sign_in(USER, token).await;
    let reads = Reads::new(&rig);
    let answer = json!([
        { "recording_mbid": seed(1), "total_listen_count": 400, "total_user_count": 80 },
        { "recording_mbid": seed(2), "total_listen_count": 800, "total_user_count": 21 },
        { "recording_mbid": seed(3), "total_listen_count": 300, "total_user_count": 30 }
    ]);
    reads.wire.on(
        Method::Post,
        &lb("popularity/recording"),
        Scripted::Answer {
            status: 200,
            headers: vec![],
            body: serde_json::to_vec(&answer).unwrap(),
        },
    );
    let ids: Vec<String> = (1..=3).map(seed).collect();
    reads.catalog.cached_listen_counts(&[], &ids, true).await;
    let kept = tokio::time::timeout(PATIENCE, async {
        loop {
            let (_, tracks) = reads.catalog.cached_listen_counts(&[], &ids, false).await;
            if tracks.len() == 3 {
                return tracks;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("search kept the counts");
    assert_eq!(kept.get(&seed(2)), Some(&800));
    assert_eq!(reads.sent(), 1);

    let app = metadata::routes()
        .with_state(CatalogDeps {
            catalog: reads.catalog.clone(),
        })
        .into_router()
        .layer(middleware::from_fn_with_state(
            rig.session_gate(),
            require_session,
        ));
    let reply = app
        .oneshot(
            Request::post("/api/v3/albums/track-popularity")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "recording_mbids": ids }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let body = to_bytes(reply.into_body(), 4096).await.unwrap();
    let ranked = serde_json::from_slice::<Value>(&body).unwrap();
    assert_eq!(
        ranked["recordings"][seed(2)],
        json!({ "listens": 800, "listeners": 21 })
    );
    assert_eq!(reads.sent(), 1, "the album page read what search kept");
}

/// While ListenBrainz reads are off a Discover build sends nothing to
/// ListenBrainz and a linked person is not asked to connect it; switched
/// back on, the page fills from it.
#[tokio::test]
async fn discover_reads_no_listenbrainz_while_it_is_off() {
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = asked.clone();
    let stub = Router::new().fallback(move |uri: Uri| {
        let seen = seen.clone();
        async move {
            let path = uri.path().to_owned();
            if !path.starts_with("/listenbrainz/") && !path.starts_with("/labs/") {
                return StatusCode::NOT_FOUND.into_response();
            }
            seen.lock().unwrap().push(path.clone());
            if path.ends_with("/1/stats/sitewide/artists") {
                ([("content-type", "application/json")], SITEWIDE).into_response()
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    let http = HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            listenbrainz: format!("{origin}/listenbrainz"),
            listenbrainz_labs: format!("{origin}/labs"),
            musicbrainz: format!("{origin}/musicbrainz"),
            lastfm: format!("{origin}/lastfm/"),
            ..ProviderEndpoints::closed()
        },
    );
    let rig = AuthRig::new("discover-listenbrainz-off").await;
    let user = rig.seed_user("1", Role::User).await;
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(&user.id, "listener", "token")
        .await
        .expect("link");
    rig.config
        .save_blocking(ListenBrainzSettings {
            reads_enabled: false,
        })
        .expect("off");
    let dir = ScratchDir::new("discover-listenbrainz-off");
    let content = discover_deps(&rig, &dir, providers, |_| {}).content;
    // A build ends with no commit after its in-flight mark clears, so this
    // asks until the page says it has settled.
    let settled = || async {
        tokio::time::timeout(PATIENCE, async {
            loop {
                let page = content
                    .discover(&crate::common::whole_view(&user.id))
                    .await
                    .expect("page");
                if !page.refreshing {
                    return page;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the build finished")
    };

    content
        .discover(&crate::common::whole_view(&user.id))
        .await
        .expect("page");
    let off = settled().await;
    assert!(
        asked.lock().unwrap().is_empty(),
        "{:?}",
        asked.lock().unwrap()
    );
    assert!(
        !off.service_prompts
            .iter()
            .any(|prompt| prompt.service == PromptService::Listenbrainz),
        "a linked person is not asked to connect ListenBrainz"
    );

    rig.config
        .save_blocking(ListenBrainzSettings {
            reads_enabled: true,
        })
        .expect("on");
    content.trigger_refresh(&user.id).await.expect("refresh");
    let on = settled().await;
    assert!(
        !asked.lock().unwrap().is_empty(),
        "the build read ListenBrainz again"
    );
    assert!(!on.sections.is_empty(), "the shelves fill");
}
