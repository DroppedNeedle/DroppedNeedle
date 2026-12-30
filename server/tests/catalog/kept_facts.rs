//! Kept facts: the similar-artist lists, listener counts and album lists
//! Discover keeps in the database, the job that reads them in the
//! background, and the daily ceiling on those reads, band links included.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use droppedneedle_catalog::discover::due::Due;
use droppedneedle_catalog::discover::facts::job::FactJobs;
use droppedneedle_catalog::discover::facts::{KeptFacts, plan};
use droppedneedle_catalog::discover::listening::{
    AlbumRow, ArtistRow, Ask, ListeningData, ListeningNetwork, RankedAlbum, ScoredArtist,
    SourceContext,
};
use droppedneedle_catalog::discover::wiring::live_network;
use droppedneedle_kernel::clock::Clock as _;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_kernel::runtime_config::sections::ListenBrainzSettings;
use droppedneedle_providers::executor::Method;
use droppedneedle_providers::listenbrainz::{self, ArtistPopularity};
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};

use crate::common::Probe;
use crate::common::auth::AuthRig;
use crate::discover_common::{
    DAY as DAY_MS, Script, USER, discover_inputs, fresh_feed, mbid as mbid_u32, seen_at as seen,
};

fn mbid(prefix: char, n: u8) -> String {
    mbid_u32(prefix, u32::from(n))
}

fn neighbour(n: u8, score: f64) -> ScoredArtist {
    ScoredArtist {
        artist: ArtistRow {
            name: format!("Neighbour {n}"),
            mbid: Some(mbid('b', n)),
            listen_count: None,
        },
        score,
    }
}

fn album(n: u8, artist: &str) -> RankedAlbum {
    RankedAlbum {
        album: AlbumRow {
            release_group_mbid: mbid('c', n),
            title: format!("Album {n}"),
            artist_name: "Someone".to_owned(),
            artist_mbid: Some(artist.to_owned()),
            facts: Default::default(),
        },
        listen_count: i64::from(n) * 10,
    }
}

/// Two seeds with two neighbours each, every neighbour counted, and two
/// albums for the first neighbour.
fn script() -> Arc<Script> {
    let (first, second) = (mbid('a', 1), mbid('a', 2));
    let counts = |listeners: i64| ArtistPopularity {
        listen_count: Some(listeners * 10),
        listeners: Some(listeners),
    };
    Arc::new(Script {
        similar: HashMap::from([
            (first, vec![neighbour(1, 100.0), neighbour(2, 90.0)]),
            (second, vec![neighbour(3, 80.0), neighbour(4, 70.0)]),
        ]),
        listeners: HashMap::from([
            (mbid('b', 1), counts(10_000)),
            (mbid('b', 2), counts(100)),
            (mbid('b', 3), counts(50)),
            (mbid('b', 4), counts(50)),
        ]),
        artist_albums: HashMap::from([(
            mbid('b', 1),
            vec![album(1, &mbid('b', 1)), album(2, &mbid('b', 1))],
        )]),
        ..Script::default()
    })
}

struct Rig {
    rig: AuthRig,
    script: Arc<Script>,
    listening: ListeningData,
    jobs: FactJobs,
}

impl Rig {
    async fn new(tag: &str) -> Self {
        let rig = AuthRig::new(tag).await;
        let script = script();
        let network: Arc<dyn ListeningNetwork> = script.clone();
        let facts = KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone());
        let listening = ListeningData::new(
            Arc::clone(&network),
            Providers::closed().cache,
            facts.clone(),
        );
        let jobs = FactJobs::new(facts, network);
        Self {
            rig,
            script,
            listening,
            jobs,
        }
    }

    fn db(&self) -> &Db {
        &self.rig.platform.db
    }

    fn now(&self) -> i64 {
        self.rig.clock().now_ms()
    }

    /// The similar artists of `artists` as a build reads them, with
    /// whether the build met a failure.
    async fn build_similar(&self, artists: &[String]) -> (Vec<Result<Vec<String>, ()>>, bool) {
        let ask = Ask::build(RequestPriority::BackgroundSync);
        let found = self
            .listening
            .similar_artists_each(USER, artists, 10, &ask)
            .await
            .into_iter()
            .map(|rows| {
                rows.map(|rows| rows.into_iter().map(|row| row.artist.name).collect())
                    .map_err(|_| ())
            })
            .collect();
        (found, ask.met_failure())
    }

    async fn build_albums(&self, artist: &str) -> (Vec<String>, bool) {
        let ask = Ask::build(RequestPriority::BackgroundSync);
        let rows = self
            .listening
            .artist_albums(USER, artist, 10, &ask)
            .await
            .expect("an album read answers");
        let titles = rows.into_iter().map(|row| row.album.title).collect();
        (titles, ask.met_failure())
    }

    async fn refresh(&self) -> u64 {
        self.jobs.run_once(&|| false).await.expect("the job runs")
    }

    fn reads(&self) -> (usize, usize, usize, usize) {
        (
            self.script.similar_reads.load(Ordering::SeqCst),
            self.script.listener_reads.load(Ordering::SeqCst),
            self.script.discography_reads.lock().unwrap().len(),
            self.script.count_reads.lock().unwrap().len(),
        )
    }
}

/// A build reads kept rows only: a fact not kept answers "not yet", fails
/// the build's read so a shelf that had rows keeps them, and is wanted.
/// The job reads what was wanted (a list, then its neighbours' counts in
/// one read; an album list, then its counts) and the next build has it in
/// R8's order. With every provider read failing, a build still answers the
/// kept rows and "not yet" for the rest, and sends nothing.
#[tokio::test]
async fn a_build_reads_kept_rows_and_the_job_reads_what_it_wanted() {
    let rig = Rig::new("kept-facts-build").await;
    seen(rig.db(), USER, rig.now()).await;
    let (first, second) = (mbid('a', 1), mbid('a', 2));

    let (lists, failed) = rig.build_similar(std::slice::from_ref(&first)).await;
    assert_eq!(lists, [Err(())], "not yet");
    assert!(failed);
    let (albums, failed) = rig.build_albums(&mbid('b', 1)).await;
    assert!(albums.is_empty() && failed, "not yet");
    assert_eq!(rig.reads(), (0, 0, 0, 0), "a build sends nothing");

    assert_eq!(rig.refresh().await, 4);
    assert_eq!(rig.reads(), (1, 1, 1, 1), "one read of each kind");

    let (lists, failed) = rig.build_similar(std::slice::from_ref(&first)).await;
    assert_eq!(
        lists,
        [Ok(vec!["Neighbour 2".to_owned(), "Neighbour 1".to_owned()])],
        "fame divided out"
    );
    assert!(!failed);
    let (albums, failed) = rig.build_albums(&mbid('b', 1)).await;
    assert_eq!(albums, ["Album 2", "Album 1"], "most listeners first");
    assert!(!failed);

    rig.script.similar_down.store(true, Ordering::SeqCst);
    rig.script.albums_down.store(true, Ordering::SeqCst);
    let (lists, failed) = rig.build_similar(&[first, second]).await;
    assert_eq!(
        lists,
        [
            Ok(vec!["Neighbour 2".to_owned(), "Neighbour 1".to_owned()]),
            Err(())
        ]
    );
    assert!(failed);
    assert_eq!(rig.reads(), (1, 1, 1, 1), "still nothing sent");
}

/// A refresh that fails keeps the rows it had, records when the fact first
/// failed and keeps that time through the next failure; the rows still
/// answer.
#[tokio::test]
async fn a_failed_refresh_keeps_the_rows_and_says_since_when() {
    let rig = Rig::new("kept-facts-failed").await;
    let first = mbid('a', 1);
    seen(rig.db(), USER, rig.now()).await;
    rig.build_similar(std::slice::from_ref(&first)).await;
    rig.refresh().await;

    rig.rig.clock().advance(15 * DAY_MS);
    seen(rig.db(), USER, rig.now()).await;
    rig.build_similar(std::slice::from_ref(&first)).await;
    rig.script.similar_down.store(true, Ordering::SeqCst);
    let failed_at = rig.now();
    rig.refresh().await;
    let state = |db: &Db| -> (String, i64, i64) {
        let row = |column: &str| {
            format!(
                "SELECT {column} FROM catalog_fact_fetches \
                 WHERE kind = 'neighbours' AND artist_mbid = '{first}'"
            )
        };
        (
            db.one(&row("outcome"), []),
            db.one(&row("failing_since_at"), []),
            db.one(&row("failures"), []),
        )
    };
    assert_eq!(state(rig.db()), ("failed".to_owned(), failed_at, 1));

    rig.rig.clock().advance(3_600_000);
    rig.refresh().await;
    assert_eq!(
        state(rig.db()),
        ("failed".to_owned(), failed_at, 2),
        "the first failure's time stands"
    );
    let (lists, _) = rig.build_similar(std::slice::from_ref(&first)).await;
    assert_eq!(
        lists,
        [Ok(vec!["Neighbour 2".to_owned(), "Neighbour 1".to_owned()])],
        "the kept list answers"
    );
    assert_eq!(rig.reads().0, 3);
}

/// The day's background reads stop at the ceiling: 60 plus 30 for each
/// person seen in seven days, never over 300, none with nobody seen. The
/// count is in the database, so a restart does not reset it, and the next
/// day the job reads again.
#[tokio::test]
async fn the_job_stops_at_the_ceiling_and_its_count_survives_a_restart() {
    assert_eq!(plan::ceiling(0), 0);
    assert_eq!(plan::ceiling(1), 90);
    assert_eq!(plan::ceiling(4), 180);
    assert_eq!(plan::ceiling(8), 300);
    assert_eq!(plan::ceiling(500), 300);

    let rig = Rig::new("kept-facts-ceiling").await;
    seen(rig.db(), USER, rig.now()).await;
    let today = rig.now().div_euclid(DAY_MS);
    rig.db()
        .write(Lane::Foreground, "test.counted", move |tx| {
            tx.execute(
                "INSERT INTO catalog_background_read_days (day, source, reads) \
                 VALUES (?1, 'listenbrainz', 89)",
                [today],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("counted");
    rig.build_similar(&[mbid('a', 1), mbid('a', 2)]).await;

    assert_eq!(rig.refresh().await, 1, "one read left today");
    let counted = |db: &Db| -> i64 {
        db.one(
            "SELECT SUM(reads) FROM catalog_background_read_days WHERE day = ?1",
            [today],
        )
    };
    assert_eq!(counted(rig.db()), 90);

    let restarted = FactJobs::new(
        KeptFacts::new(rig.db().clone(), rig.rig.platform.clock.clone()),
        rig.script.clone(),
    );
    assert_eq!(restarted.run_once(&|| false).await.unwrap(), 0);
    assert_eq!(rig.reads().0, 1);

    rig.rig.clock().advance(DAY_MS);
    assert!(
        restarted.run_once(&|| false).await.unwrap() > 0,
        "a new day"
    );
}

/// No background read is made while nobody has been seen for seven days:
/// the tick queues no refresh and a run reads nothing. The person's next
/// request records them seen, and the next tick queues it.
#[tokio::test]
async fn nothing_runs_for_a_person_unseen_for_a_week_and_a_request_wakes_it() {
    let rig = Rig::new("kept-facts-quiet").await;
    seen(rig.db(), USER, rig.now() - 8 * DAY_MS).await;
    rig.build_similar(&[mbid('a', 1)]).await;
    let due = Due::new(
        rig.db().clone(),
        JobQueue::new(rig.db().clone(), rig.rig.platform.clock.clone()),
        rig.rig.platform.clock.clone(),
        true,
        (
            FactJobs::new(
                KeptFacts::new(rig.db().clone(), rig.rig.platform.clock.clone()),
                rig.script.clone(),
            )
            .due(),
            crate::common::history_store(&rig.rig.platform),
            fresh_feed(&rig.rig.platform),
        ),
    );
    let queued = |db: &Db| -> i64 {
        db.one(
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'discover.facts'",
            [],
        )
    };

    due.clock_pass().await;
    assert_eq!(queued(rig.db()), 0);
    assert_eq!(rig.refresh().await, 0);
    assert_eq!(rig.reads(), (0, 0, 0, 0));

    seen(rig.db(), USER, rig.now()).await;
    due.clock_pass().await;
    assert_eq!(queued(rig.db()), 1, "the next tick queues the refresh");
}

/// The refresh over the live clients sends no token: the facts are public.
/// With ListenBrainz reads switched off the job sends nothing, and a build
/// still reads the kept list.
#[tokio::test]
async fn no_token_goes_out_and_with_listenbrainz_off_nothing_does() {
    const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let dir = crate::common::ScratchDir::new("kept-facts-live");
    let rig = AuthRig::new("kept-facts-live").await;
    seen(&rig.platform.db, USER, rig.clock().now_ms()).await;
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(USER, "listener", "secret-token")
        .await
        .expect("a linked person");
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL),
        200,
        &[],
        include_str!("../fixtures/listenbrainz/labs_similar_artists_radiohead.json"),
    );
    wire.on(
        Method::Post,
        &format!("{}/1/popularity/artist", listenbrainz::DEFAULT_BASE_URL),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: include_bytes!("../fixtures/listenbrainz/popularity_artist_post.json").to_vec(),
        },
    );
    let inputs = discover_inputs(
        &rig,
        &dir,
        Providers::unpaced_on(
            wire.clone(),
            rig.platform.clock.clone(),
            ProviderEndpoints {
                listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
                ..ProviderEndpoints::closed()
            },
        ),
    );
    let network = live_network(&inputs, &rig.config);
    let facts = KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone());
    let listening = ListeningData::new(
        Arc::clone(&network),
        inputs.providers.cache.clone(),
        facts.clone(),
    );
    let jobs = FactJobs::new(facts, network);
    let build = |artist: &'static str| {
        let listening = listening.clone();
        async move {
            let ask = Ask::build(RequestPriority::BackgroundSync);
            listening
                .similar_artists("someone-else", artist, 100, &ask)
                .await
                .map(|rows| rows.len())
                .ok()
        }
    };

    assert_eq!(build(RADIOHEAD).await, None, "not yet");
    jobs.run_once(&|| false).await.expect("the job runs");
    let sent = wire.sent();
    assert_eq!(sent.len(), 2, "the list, then its neighbours' counts");
    for request in &sent {
        assert!(
            request
                .headers
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("authorization")),
            "{} carried a token",
            request.url
        );
    }
    assert_eq!(build(RADIOHEAD).await, Some(100));

    rig.config
        .save_blocking(ListenBrainzSettings {
            reads_enabled: false,
        })
        .expect("off");
    assert_eq!(
        build("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").await,
        Some(0),
        "nothing to wait for"
    );
    rig.clock().advance(15 * DAY_MS);
    seen(&rig.platform.db, USER, rig.clock().now_ms()).await;
    jobs.run_once(&|| false).await.expect("the job runs");
    assert_eq!(wire.sent().len(), 2, "nothing is sent while off");
    assert_eq!(build(RADIOHEAD).await, Some(100), "the kept list answers");
}

/// A labs outage is a read that went out: a 503 with a Retry-After is
/// counted and marks its list failed, with the time it first failed. The
/// rest it starts sends nothing more and counts nothing more.
#[tokio::test]
async fn a_labs_outage_is_counted_and_marked_failed() {
    let dir = crate::common::ScratchDir::new("kept-facts-outage");
    let rig = AuthRig::new("kept-facts-outage").await;
    seen(&rig.platform.db, USER, rig.clock().now_ms()).await;
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL),
        503,
        &[("retry-after", "60")],
        "",
    );
    let inputs = discover_inputs(
        &rig,
        &dir,
        Providers::unpaced_on(
            wire.clone(),
            rig.platform.clock.clone(),
            ProviderEndpoints {
                listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
                ..ProviderEndpoints::closed()
            },
        ),
    );
    let network = live_network(&inputs, &rig.config);
    let facts = KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone());
    let listening = ListeningData::new(
        Arc::clone(&network),
        inputs.providers.cache.clone(),
        facts.clone(),
    );
    let jobs = FactJobs::new(facts, network);
    let artist = mbid('a', 1);
    let ask = Ask::build(RequestPriority::BackgroundSync);
    listening
        .similar_artists_each(USER, std::slice::from_ref(&artist), 10, &ask)
        .await;
    let failed_at = rig.clock().now_ms();

    for _ in 0..3 {
        jobs.run_once(&|| false).await.expect("the job runs");
        rig.clock().advance(90_000);
    }
    assert_eq!(wire.sent().len(), 1, "one labs read went out");
    let today = failed_at.div_euclid(DAY_MS);
    let counted: i64 = rig.platform.db.one(
        "SELECT COALESCE(SUM(reads), 0) FROM catalog_background_read_days WHERE day = ?1",
        [today],
    );
    assert_eq!(counted, 1, "the read that went out is counted");
    let state = |column: &str| -> i64 {
        rig.platform.db.one(
            &format!(
                "SELECT {column} FROM catalog_fact_fetches \
                 WHERE kind = 'neighbours' AND artist_mbid = '{artist}' AND outcome = 'failed'"
            ),
            [],
        )
    };
    assert_eq!(state("failing_since_at"), failed_at);
    assert_eq!(state("failures"), 1);
}

/// Only reads that go out are counted. A labs read that fails rests labs;
/// while it rests the client sends nothing, so the runs after it count
/// nothing, mark no other list failed and plan no list.
#[tokio::test]
async fn reads_turned_down_while_labs_rests_are_not_counted() {
    let dir = crate::common::ScratchDir::new("kept-facts-rest");
    let rig = AuthRig::new("kept-facts-rest").await;
    seen(&rig.platform.db, USER, rig.clock().now_ms()).await;
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL),
        400,
        &[("content-type", "text/html")],
        include_str!("../fixtures/listenbrainz/labs_unknown_algorithm.html"),
    );
    let inputs = discover_inputs(
        &rig,
        &dir,
        Providers::unpaced_on(
            wire.clone(),
            rig.platform.clock.clone(),
            ProviderEndpoints {
                listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
                ..ProviderEndpoints::closed()
            },
        ),
    );
    let network = live_network(&inputs, &rig.config);
    let facts = KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone());
    let listening = ListeningData::new(
        Arc::clone(&network),
        inputs.providers.cache.clone(),
        facts.clone(),
    );
    let jobs = FactJobs::new(facts, network);
    let artists: Vec<String> = (1..=3).map(|n| mbid('a', n)).collect();
    let ask = Ask::build(RequestPriority::BackgroundSync);
    listening
        .similar_artists_each(USER, &artists, 10, &ask)
        .await;

    for _ in 0..6 {
        jobs.run_once(&|| false).await.expect("the job runs");
        rig.clock().advance(90_000);
    }
    assert_eq!(wire.sent().len(), 1, "one labs read went out");
    let today = rig.clock().now_ms().div_euclid(DAY_MS);
    let counted: i64 = rig.platform.db.one(
        "SELECT COALESCE(SUM(reads), 0) FROM catalog_background_read_days WHERE day = ?1",
        [today],
    );
    assert_eq!(counted, 1, "the day counts what was sent");
    let failed: i64 = rig.platform.db.one(
        "SELECT COUNT(*) FROM catalog_fact_fetches WHERE outcome = 'failed'",
        [],
    );
    assert_eq!(failed, 1, "only the list that was asked for failed");
}

/// Band links are one MusicBrainz lookup an artist. Off the official
/// service they are not counted; on it each is, and they stop at the day's
/// ceiling with every other read. While the MusicBrainz settings do not
/// read none is made, and the next day the official service reads the one
/// left.
#[tokio::test]
async fn band_links_are_counted_on_official_only_and_stop_at_the_ceiling() {
    let rig = AuthRig::new("kept-facts-band-links").await;
    let db = &rig.platform.db;
    let clock = rig.platform.clock.clone();
    seen(db, USER, rig.clock().now_ms()).await;
    let want = |artists: &[String]| {
        let now = rig.clock().now_ms();
        for artist in artists {
            db.exec(
                "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, \
                 wanted_at, want_order, read_at) VALUES (?1, 'band_links', 'musicbrainz', ?2, \
                 ?2, 1, ?2)",
                rusqlite::params![artist, now],
            );
        }
    };
    let reading = |mode: Option<SourceContext>| {
        let script = Arc::new(Script {
            source: mode,
            ..Script::default()
        });
        let jobs = FactJobs::new(KeptFacts::new(db.clone(), clock.clone()), script.clone());
        (jobs, script)
    };
    let reads = |script: &Script| script.band_link_reads.lock().unwrap().len();
    let counted = |db: &Db| -> i64 {
        db.one(
            "SELECT COALESCE(SUM(reads), 0) FROM catalog_background_read_days \
             WHERE source = 'musicbrainz'",
            [],
        )
    };

    want(&[mbid('a', 1), mbid('a', 2)]);
    let (mirror, script) = reading(Some(SourceContext {
        mode: "community".to_owned(),
        id: "mirror".to_owned(),
        generation: 0,
    }));
    assert_eq!(mirror.run_once(&|| false).await.unwrap(), 2);
    assert_eq!(reads(&script), 2);
    assert_eq!(counted(db), 0, "not counted off the official service");

    let today = rig.clock().now_ms().div_euclid(DAY_MS);
    db.exec(
        "INSERT INTO catalog_background_read_days (day, source, reads) \
         VALUES (?1, 'listenbrainz', 89)",
        [today],
    );
    want(&[mbid('a', 3), mbid('a', 4)]);
    let (official, script) = reading(None);
    assert_eq!(
        official.run_once(&|| false).await.unwrap(),
        1,
        "one read left"
    );
    assert_eq!(reads(&script), 1);
    assert_eq!(counted(db), 1, "counted on the official service");

    rig.clock().advance(DAY_MS);
    seen(db, USER, rig.clock().now_ms()).await;
    let (unreadable, script) = reading(Some(SourceContext::unreadable()));
    assert_eq!(unreadable.run_once(&|| false).await.unwrap(), 0);
    assert_eq!(reads(&script), 0, "none while the settings do not read");
    let (official, script) = reading(None);
    assert_eq!(official.run_once(&|| false).await.unwrap(), 1);
    assert_eq!(reads(&script), 1, "the one left, the next day");
}

#[tokio::test]
async fn shared_kept_facts_coalesces_concurrent_fetches() {
    use droppedneedle_catalog::discover::listening::shared;
    use droppedneedle_providers::executor::{Prepared, Wire, WireAnswer, WireError};
    use futures_util::future::BoxFuture;
    use std::sync::atomic::AtomicUsize;

    struct GatingWire {
        labs_calls: AtomicUsize,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        labs_body: Vec<u8>,
        pop_body: Vec<u8>,
    }

    impl Wire for GatingWire {
        fn send<'a>(
            &'a self,
            prepared: Prepared<'a>,
        ) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
            Box::pin(async move {
                let is_labs = prepared.url.path().contains("similar-artists");
                if is_labs && self.labs_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                let body = if is_labs {
                    self.labs_body.clone()
                } else {
                    self.pop_body.clone()
                };
                Ok(WireAnswer {
                    status: 200,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                    peer_public: Some(true),
                })
            })
        }
    }

    let rig = AuthRig::new("kept-facts-shared-singleflight").await;
    let artist = mbid('a', 7);
    let peer = mbid('b', 9);
    let wire = Arc::new(GatingWire {
        labs_calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        labs_body: serde_json::json!([{
            "artist_mbid": peer,
            "name": "Peer Band",
            "score": 900,
            "reference_mbid": artist,
        }])
        .to_string()
        .into_bytes(),
        pop_body: serde_json::json!([{
            "artist_mbid": peer,
            "total_listen_count": 5_000,
            "total_user_count": 200,
        }])
        .to_string()
        .into_bytes(),
    });
    let providers = Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let shared_facts = Arc::new(KeptFacts::new(
        rig.platform.db.clone(),
        rig.platform.clock.clone(),
    ));
    let facts_a = (*shared_facts).clone();
    let facts_b = (*shared_facts).clone();
    let lb_a = providers.listenbrainz.clone();
    let lb_b = providers.listenbrainz.clone();
    let artist_a = artist.clone();
    let artist_b = artist.clone();

    let first = tokio::spawn(async move {
        shared::similar_artists_each(
            &facts_a,
            &lb_a,
            &[artist_a],
            5,
            RequestPriority::UserInitiated,
        )
        .await
    });
    wire.entered.notified().await;

    let second = tokio::spawn(async move {
        shared::similar_artists_each(
            &facts_b,
            &lb_b,
            &[artist_b],
            5,
            RequestPriority::UserInitiated,
        )
        .await
    });
    // Wait deterministically until `second` finishes its initial SQLite read
    // (`facts.neighbours`) and parks on the shared `KeptFacts` singleflight lock.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while shared_facts.flight_waiters("similar_list", &artist) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second caller joins the shared KeptFacts singleflight lock");
    wire.release.notify_one();

    let r1 = first.await.unwrap();
    let r2 = second.await.unwrap();
    assert_eq!(r1[0].as_ref().unwrap().len(), 1);
    assert_eq!(r2[0].as_ref().unwrap().len(), 1);
    assert_eq!(
        wire.labs_calls.load(Ordering::SeqCst),
        1,
        "clones of one Arc<KeptFacts> must coalesce concurrent fetches to 1 upstream call"
    );
}
