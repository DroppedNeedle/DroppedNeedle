//! The provider executor and the rate table: what each answer becomes,
//! when a call is tried again, how long the next call waits, and that a
//! key in a URL never reaches an error or a log line.

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::clock::SystemClock;
use droppedneedle_providers::coverart::{self, DownloadSize, EntityKind};
use droppedneedle_providers::executor::{
    Backoff, DownloadError, Executor, Method, RedirectRule, Redirects, Request, Spec, Url,
    standard_classify,
};
use droppedneedle_providers::health::ServiceHealth;
use droppedneedle_providers::musicbrainz::{self, Criticality, MbSource};
use droppedneedle_providers::rates::{RATES, Rate};
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::{
    LimiterSet, PayloadKind, ProviderEndpoints, ProviderError, Providers, RateLimiter, RatePolicy,
    RequestPriority, TransportKind,
};
use droppedneedle_providers::{acoustid, audiodb, lastfm, listenbrainz};
use tokio::time::Instant;

const BASE: &str = "https://provider.test/api";

static SPEC: Spec = Spec {
    source: "test",
    health_key: "test",
    timeout: Duration::from_secs(1),
    max_body: 64,
    retry_after_default: Backoff::Fixed(Duration::from_secs(1)),
    retry_after_cap: Duration::from_secs(60),
    classify: standard_classify,
};

static HOPS: RedirectRule = RedirectRule {
    max_hops: 2,
    next: |_, next| Some(next.clone()),
    foreign: droppedneedle_providers::executor::never_foreign,
};

fn url(path: &str) -> String {
    format!("{BASE}/{path}")
}

fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> Scripted {
    Scripted::Answer {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body: body.as_bytes().to_vec(),
    }
}

fn redirect(status: u16, to: &str) -> Scripted {
    answer(status, &[("location", &url(to))], "")
}

/// An executor over a scripted wire, on a bucket fast enough that only
/// cooldowns make anyone wait.
fn executor(wire: &Arc<ScriptedWire>) -> Executor {
    Executor::new(
        &SPEC,
        Arc::new(RateLimiter::new(RatePolicy::new(1000.0, 1000))),
        wire.clone(),
        Arc::new(ServiceHealth::new()),
        Arc::new(SystemClock),
    )
}

fn get(path: &str) -> Request {
    let base = Url::parse(BASE).unwrap();
    Request::get(&base, &[path], &[])
        .unwrap()
        .redirects(Redirects::Follow(&HOPS))
}

/// Every row of the table, its date and basis, and one limiter per row.
#[test]
fn the_rate_table_is_dated_and_builds_the_limiters() {
    for row in RATES {
        let date = row.verified_on.as_bytes();
        assert!(
            date.len() == 10
                && date[4] == b'-'
                && date[7] == b'-'
                && date
                    .iter()
                    .enumerate()
                    .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit()),
            "{} is dated YYYY-MM-DD",
            row.source
        );
        assert!(!row.basis.trim().is_empty(), "{} has a basis", row.source);
        if row.per_second != Rate::Setting && !row.basis.starts_with("No documented limit") {
            assert!(
                row.url.starts_with("https://"),
                "{} says where it was read",
                row.source
            );
        }
    }
    let set = LimiterSet::new();
    let sources: Vec<&str> = RATES.iter().map(|row| row.source).collect();
    assert_eq!(
        set.sources(),
        sources,
        "one limiter per row, in table order"
    );
    let mut unique = sources.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), sources.len(), "no row twice");
    // MusicBrainz's documented rule is hard: one a second, no burst.
    let musicbrainz = set.limiter("musicbrainz").unwrap();
    assert_eq!(musicbrainz.policy(), RatePolicy::new(1.0, 1));
}

/// Expected outcome of one row: the error (or success) and how many
/// requests went out.
enum Want {
    Ok,
    Err(fn(&ProviderError) -> bool),
}

/// One executor per row, driven through every status the classifier
/// knows. A call is tried again only for an answer that may change; 429
/// and 503 with a wait hold the next call that long.
#[tokio::test(start_paused = true)]
async fn the_executor_classifies_every_status_and_retries_only_what_may_change() {
    use ProviderError as E;
    let rows: Vec<(&str, Vec<Scripted>, Want, usize)> = vec![
        ("200", vec![answer(200, &[], "{}")], Want::Ok, 1),
        ("204", vec![answer(204, &[], "")], Want::Ok, 1),
        (
            "301 within the hop limit",
            vec![redirect(301, "next")],
            Want::Ok,
            2,
        ),
        (
            "302 within the hop limit",
            vec![redirect(302, "next")],
            Want::Ok,
            2,
        ),
        (
            "307 within the hop limit",
            vec![redirect(307, "next")],
            Want::Ok,
            2,
        ),
        (
            "307 past the hop limit",
            vec![redirect(307, "loop")],
            Want::Err(|e| {
                matches!(
                    e,
                    E::Payload {
                        kind: PayloadKind::Contract,
                        ..
                    }
                )
            }),
            3,
        ),
        (
            "400",
            vec![answer(400, &[], "")],
            Want::Err(|e| matches!(e, E::BadRequest { status: 400, .. })),
            1,
        ),
        (
            "401",
            vec![answer(401, &[], "")],
            Want::Err(|e| matches!(e, E::Unauthorized { .. })),
            1,
        ),
        (
            "403",
            vec![answer(403, &[], "")],
            Want::Err(|e| matches!(e, E::Forbidden { .. })),
            1,
        ),
        (
            "404",
            vec![answer(404, &[], "")],
            Want::Err(|e| matches!(e, E::NotFound { .. })),
            1,
        ),
        (
            "408",
            vec![answer(408, &[], "")],
            Want::Err(|e| matches!(e, E::BadRequest { status: 408, .. })),
            1,
        ),
        (
            "429 with Retry-After",
            vec![answer(429, &[("retry-after", "2")], "")],
            Want::Err(
                |e| matches!(e, E::RateLimited { retry_after: Some(wait), .. } if *wait == Duration::from_secs(2)),
            ),
            2,
        ),
        (
            "429 without Retry-After",
            vec![answer(429, &[], "")],
            Want::Err(|e| {
                matches!(
                    e,
                    E::RateLimited {
                        retry_after: None,
                        ..
                    }
                )
            }),
            2,
        ),
        (
            "500",
            vec![answer(500, &[], "")],
            Want::Err(|e| matches!(e, E::Server { status: 500, .. })),
            2,
        ),
        (
            "502",
            vec![answer(502, &[], "")],
            Want::Err(|e| matches!(e, E::Server { status: 502, .. })),
            2,
        ),
        (
            "503 with Retry-After",
            vec![answer(503, &[("retry-after", "2")], "")],
            Want::Err(
                |e| matches!(e, E::Unavailable { retry_after: Some(wait), .. } if *wait == Duration::from_secs(2)),
            ),
            2,
        ),
        (
            "503 without Retry-After",
            vec![answer(503, &[], "")],
            Want::Err(|e| {
                matches!(
                    e,
                    E::Unavailable {
                        retry_after: None,
                        ..
                    }
                )
            }),
            2,
        ),
        (
            "transport failure",
            vec![Scripted::Transport(TransportKind::Connect)],
            Want::Err(|e| {
                matches!(
                    e,
                    E::Transport {
                        kind: TransportKind::Connect,
                        ..
                    }
                )
            }),
            2,
        ),
        (
            "timeout",
            vec![Scripted::Hang],
            Want::Err(|e| {
                matches!(
                    e,
                    E::Transport {
                        kind: TransportKind::Timeout,
                        ..
                    }
                )
            }),
            2,
        ),
        (
            "over-cap body",
            vec![answer(200, &[], &"x".repeat(65))],
            Want::Err(|e| {
                matches!(
                    e,
                    E::Payload {
                        kind: PayloadKind::TooLarge,
                        ..
                    }
                )
            }),
            1,
        ),
    ];
    for (name, script, want, sends) in rows {
        let wire = Arc::new(ScriptedWire::new());
        for outcome in script {
            wire.on(Method::Get, &url("start"), outcome);
        }
        wire.on(Method::Get, &url("next"), answer(200, &[], "{}"));
        wire.on(Method::Get, &url("loop"), redirect(307, "loop"));
        let executor = executor(&wire);
        let result = executor
            .send(get("start"), RequestPriority::UserInitiated)
            .await;
        match (&want, &result) {
            (Want::Ok, Ok(_)) => {}
            (Want::Err(check), Err(error)) if check(error) => {}
            _ => panic!("{name}: got {result:?}"),
        }
        assert_eq!(wire.sent().len(), sends, "{name}: requests sent");
        if let Err(error) = &result
            && let Some(wait) = error.retry_after()
        {
            let started = Instant::now();
            executor
                .send(get("next"), RequestPriority::UserInitiated)
                .await
                .expect("the next call is answered");
            assert!(
                started.elapsed() >= wait,
                "{name}: the next call waits out {wait:?}, waited {:?}",
                started.elapsed()
            );
        }
    }
}

/// Five failed calls in a row rest the provider for 30 seconds: a page
/// is answered at once without a request, background work waits it out.
#[tokio::test(start_paused = true)]
async fn a_run_of_failures_rests_the_provider() {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &url("start"), answer(500, &[], ""));
    wire.on(Method::Get, &url("next"), answer(200, &[], "{}"));
    let executor = executor(&wire);
    for _ in 0..5 {
        executor
            .send(get("start"), RequestPriority::UserInitiated)
            .await
            .expect_err("500");
    }
    assert!(executor.resting_after_failures());
    let sent = wire.sent().len();
    let declined = executor
        .send(get("next"), RequestPriority::UserInitiated)
        .await
        .expect_err("a page does not wait for a resting provider");
    assert!(matches!(declined, ProviderError::RateLimited { .. }));
    assert_eq!(wire.sent().len(), sent, "nothing sent");
    let started = Instant::now();
    executor
        .send(get("next"), RequestPriority::BackgroundSync)
        .await
        .expect("background work is answered after the rest");
    assert!(started.elapsed() >= Duration::from_secs(29));
}

/// A page never waits past its budget for a request. On a slow row
/// whose bucket is spent, a person's call that would wait longer than
/// 2.5 s, counting the bucket and the people queued ahead of it, is
/// refused at once with the wait and sends nothing; one whose turn is
/// close waits for it. Background work queued on the same row still waits
/// and is sent, and so does an image fetch, whose caller bounds the wait.
#[tokio::test(start_paused = true)]
async fn a_page_never_waits_past_its_budget_for_a_request() {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &url("item"), answer(200, &[], "{}"));
    let row = |per_second| {
        Executor::new(
            &SPEC,
            Arc::new(RateLimiter::new(RatePolicy::new(per_second, 1))),
            wire.clone(),
            Arc::new(ServiceHealth::new()),
            Arc::new(SystemClock),
        )
    };
    let spawn = |executor: &Executor, priority| {
        let executor = executor.clone();
        tokio::spawn(async move { executor.send(get("item"), priority).await })
    };

    // One request every five seconds, the bucket spent, a sync queued.
    let slow = row(0.2);
    slow.send(get("item"), RequestPriority::BackgroundSync)
        .await
        .expect("the burst");
    let background = spawn(&slow, RequestPriority::BackgroundSync);
    tokio::task::yield_now().await;
    let started = Instant::now();
    let declined = slow
        .send(get("item"), RequestPriority::UserInitiated)
        .await
        .expect_err("a page does not wait five seconds");
    assert_eq!(started.elapsed(), Duration::ZERO, "refused at once");
    let ProviderError::RateLimited {
        retry_after: Some(wait),
        ..
    } = declined
    else {
        panic!("a rate-limit refusal with its wait: {declined:?}");
    };
    assert!(wait > Duration::from_secs(4) && wait <= Duration::from_secs(5));
    assert_eq!(wire.sent().len(), 1, "nothing sent for the page");
    background
        .await
        .unwrap()
        .expect("background work waits its turn");
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert_eq!(wire.sent().len(), 2);

    // An image fetch keeps fetching: its caller bounds the person's wait.
    let started = Instant::now();
    slow.send(get("item"), RequestPriority::ImageFetch)
        .await
        .expect("an image fetch waits its turn");
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert_eq!(wire.sent().len(), 3);

    // One a second: two people queued ahead put the third past the budget.
    let paced = row(1.0);
    paced
        .send(get("item"), RequestPriority::UserInitiated)
        .await
        .expect("the burst");
    let first = spawn(&paced, RequestPriority::UserInitiated);
    let second = spawn(&paced, RequestPriority::UserInitiated);
    tokio::task::yield_now().await;
    let third = paced
        .send(get("item"), RequestPriority::UserInitiated)
        .await
        .expect_err("third in line is three seconds away");
    assert!(matches!(third, ProviderError::RateLimited { .. }));
    first.await.unwrap().expect("one second away");
    second.await.unwrap().expect("two seconds away");
    assert_eq!(wire.sent().len(), 6);
}

fn providers_over(wire: &Arc<ScriptedWire>) -> Providers {
    Providers::over_wire(
        wire.clone(),
        Arc::new(SystemClock),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            brainzmash: musicbrainz::BRAINZMASH_API_BASE.to_owned(),
            coverart: coverart::COVER_ART_ARCHIVE_BASE.to_owned(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
            lastfm: lastfm::DEFAULT_BASE_URL.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            acoustid: acoustid::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

const RELEASE: &str = "aff0622e-7bd3-4fb6-9ca3-0fa19dd2340b";

fn brainzmash() -> MbSource {
    MbSource::BrainzMash {
        base_url: musicbrainz::BRAINZMASH_API_BASE.to_owned(),
        binding_valid: true,
    }
}

/// The MusicBrainz rules: the official 503 is its rate limit and a
/// headerless official 429 (the MetaBrainz gateway) rests a minute or more,
/// growing; a BrainzMash 429 that names no wait rests the mirror anyway,
/// and a page meeting a long rest is answered at once.
#[tokio::test(start_paused = true)]
async fn musicbrainz_hooks() {
    let wire = Arc::new(ScriptedWire::new());
    let official = format!("{}/release/{RELEASE}", musicbrainz::MB_API_BASE);
    wire.answer(&official, 503, &[], "");
    let providers = providers_over(&wire);
    let error = providers
        .musicbrainz
        .fixed(MbSource::official(), RequestPriority::UserInitiated)
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("503");
    assert!(
        matches!(
            error,
            ProviderError::RateLimited {
                retry_after: Some(wait),
                ..
            } if wait == Duration::from_secs(1)
        ),
        "official 503 is a rate limit of a second: {error:?}"
    );
    assert!(
        providers.limiter("musicbrainz").unwrap().cooling_for() > Duration::ZERO,
        "and rests the bucket"
    );

    // Three headerless 429s in a row: at least a minute, then two, then
    // four, each jittered upward by at most the same again.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &official,
        429,
        &[("content-type", "text/html")],
        "<html>429</html>",
    );
    let providers = providers_over(&wire);
    let reads = providers
        .musicbrainz
        .fixed(MbSource::official(), RequestPriority::BackgroundSync);
    let mut rests = Vec::new();
    for _ in 0..3 {
        reads
            .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
            .await
            .expect_err("429");
        rests.push(providers.limiter("musicbrainz").unwrap().cooling_for());
    }
    assert_eq!(wire.sent().len(), 3, "one request per rest");
    for (n, rest) in rests.iter().enumerate() {
        let full = Duration::from_secs(60 << n);
        assert!(
            (full..=full * 2).contains(rest),
            "headerless 429 number {}: rests {rest:?}, want {full:?} to twice that",
            n + 1
        );
    }

    let wire = Arc::new(ScriptedWire::new());
    let mirror = format!("{}/release/{RELEASE}", musicbrainz::BRAINZMASH_API_BASE);
    wire.answer(&mirror, 429, &[], "");
    let providers = providers_over(&wire);
    let reads = providers
        .musicbrainz
        .fixed(brainzmash(), RequestPriority::BackgroundSync);
    reads
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("429");
    // Three headerless 429s in a row: one second doubled twice, jittered
    // down by at most half.
    let rest = providers.limiter("brainzmash").unwrap().cooling_for();
    assert!(
        (Duration::from_secs(2)..=Duration::from_secs(4)).contains(&rest),
        "a headerless 429 rests the mirror, longer each time: {rest:?}"
    );

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&mirror, 429, &[("retry-after", "9999")], "");
    let providers = providers_over(&wire);
    let error = providers
        .musicbrainz
        .fixed(brainzmash(), RequestPriority::UserInitiated)
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("429");
    assert_eq!(
        error.retry_after(),
        Some(Duration::from_secs(60)),
        "the mirror's wait is capped at a minute"
    );

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&mirror, 200, &[], format!(r#"{{"id": "{RELEASE}"}}"#));
    let providers = providers_over(&wire);
    providers
        .limiter("brainzmash")
        .unwrap()
        .cool_down(Duration::from_secs(30));
    let error = providers
        .musicbrainz
        .fixed(brainzmash(), RequestPriority::UserInitiated)
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("a page does not wait 30 s");
    assert!(
        matches!(error, ProviderError::RateLimited { retry_after: Some(wait), .. } if wait > Duration::from_millis(2500)),
        "{error:?}"
    );
    assert!(wire.sent().is_empty(), "nothing sent");

    // Browser check / web-page answers: 2xx HTML rests the source's own row
    // for 30 s on official, BrainzMash, and a person's mirror; 4xx HTML
    // (excluding 404 and 429) counts as the page on the official service only,
    // while BrainzMash and mirrors keep their HTTP refusals.
    const PAGE: &[(&str, &str)] = &[("content-type", "text/html; charset=utf-8")];
    let custom_base = "https://mb.example/ws/2";
    let custom_release = format!("{custom_base}/release/{RELEASE}");
    let custom_mirror = MbSource::Mirror {
        base_url: custom_base.to_owned(),
        rate_per_sec: 0.0,
    };

    for (name, source, url, status, body, row, rest, expect_unavailable) in [
        (
            "official 200 page",
            MbSource::official(),
            official.as_str(),
            200,
            "<title>Verifying your browser</title>",
            "musicbrainz",
            Duration::from_secs(30),
            true,
        ),
        (
            "official 403 page",
            MbSource::official(),
            official.as_str(),
            403,
            "<title>Verifying your browser</title>",
            "musicbrainz",
            Duration::from_secs(30),
            true,
        ),
        (
            "official 404 HTML",
            MbSource::official(),
            official.as_str(),
            404,
            "<html>not found</html>",
            "musicbrainz",
            Duration::ZERO,
            false,
        ),
        (
            "BrainzMash 200 page",
            brainzmash(),
            mirror.as_str(),
            200,
            "<title>Verifying your browser</title>",
            "brainzmash",
            Duration::from_secs(30),
            true,
        ),
        (
            "BrainzMash 403 HTML",
            brainzmash(),
            mirror.as_str(),
            403,
            "<html>forbidden</html>",
            "brainzmash",
            Duration::ZERO,
            false,
        ),
        (
            "mirror 401 HTML",
            custom_mirror.clone(),
            custom_release.as_str(),
            401,
            "<html>login</html>",
            "musicbrainz-mirror",
            Duration::ZERO,
            false,
        ),
    ] {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer(url, status, PAGE, body);
        let providers = providers_over(&wire);
        let result = providers
            .musicbrainz
            .fixed(source, RequestPriority::UserInitiated)
            .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
            .await;
        if expect_unavailable {
            assert!(
                matches!(
                    result,
                    Err(ProviderError::Unavailable {
                        retry_after: Some(wait),
                        ..
                    }) if wait == Duration::from_secs(30)
                ),
                "{name}: got {result:?}"
            );
        } else if status == 404 {
            assert!(matches!(result, Ok(None)), "{name}: got {result:?}");
        } else if status == 403 {
            assert!(
                matches!(result, Err(ProviderError::Forbidden { .. })),
                "{name}: got {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(ProviderError::Unauthorized { .. })),
                "{name}: got {result:?}"
            );
        }
        assert_eq!(wire.sent().len(), 1, "{name}: one call");
        let cooling = providers.limiter(row).unwrap().cooling_for();
        assert!(
            cooling <= rest && cooling + Duration::from_millis(600) >= rest,
            "{name}: {row} rests {cooling:?}, want {rest:?}"
        );
        for other in [
            "musicbrainz",
            "brainzmash",
            "musicbrainz-mirror",
            "listenbrainz",
            "coverartarchive",
        ] {
            if other != row {
                assert!(
                    providers.limiter(other).unwrap().cooling_for().is_zero(),
                    "{name}: {other} must not rest"
                );
            }
        }
    }

    // Unpaced mirror answering 200 HTML rests its own row for 30 s, so a
    // second user call sends nothing.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&custom_release, 200, PAGE, "<html>login</html>");
    let providers = providers_over(&wire);
    let mirror_reads = providers
        .musicbrainz
        .fixed(custom_mirror, RequestPriority::UserInitiated);
    let first = mirror_reads
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("mirror 200 page");
    assert!(
        matches!(
            first,
            ProviderError::Unavailable {
                retry_after: Some(wait),
                ..
            } if wait == Duration::from_secs(30)
        ),
        "mirror 200 page: {first:?}"
    );
    let second = mirror_reads
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("second user call declined while resting");
    assert!(
        matches!(
            second,
            ProviderError::RateLimited {
                retry_after: Some(wait),
                ..
            } if wait > Duration::from_millis(2500)
        ),
        "mirror follow-up: {second:?}"
    );
    assert_eq!(wire.sent().len(), 1, "second user call sends nothing");
}

/// The Cover Art Archive rules: a redirect to the archive hosts is
/// followed without another token, one to any other host is refused, an
/// image past the cap is unusable but not an outage (a run of them never
/// rests the archive), and a 404 at the end of the redirects is "no
/// cover". The redirects lead to the Internet Archive's storage nodes, which
/// fail one at a time: five failures in a row there do not rest the archive,
/// five on a hop that stays on the archive's own host do, and a wait a
/// storage node names still cools the row.
#[tokio::test(start_paused = true)]
async fn cover_art_archive_hooks() {
    type Check = fn(&Result<Option<coverart::ArtworkBytes>, ProviderError>) -> bool;
    type Row<'a> = (&'a str, Vec<(&'a str, Scripted)>, Check, usize);
    let front = format!(
        "{}/release-group/{RELEASE}/front-500",
        coverart::COVER_ART_ARCHIVE_BASE
    );
    let cdn = "https://archive.org/download/mbid-x/front_500.png";
    let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0u8; 16]].concat();
    let to_cdn = answer(307, &[("location", cdn)], "");
    let rows: Vec<Row> = vec![
        (
            "307 to an archive host",
            vec![
                (front.as_str(), to_cdn.clone()),
                (
                    cdn,
                    Scripted::Answer {
                        status: 200,
                        headers: Vec::new(),
                        body: png.clone(),
                    },
                ),
            ],
            |result| matches!(result, Ok(Some(art)) if art.content_type == "image/png"),
            2,
        ),
        (
            "307 to another host",
            vec![(
                front.as_str(),
                answer(
                    307,
                    &[("location", "https://archive.org.evil.example/x.png")],
                    "",
                ),
            )],
            |result| matches!(result, Err(ProviderError::Redirect { status: 307, .. })),
            1,
        ),
        (
            "over-cap image",
            vec![
                (front.as_str(), to_cdn.clone()),
                (cdn, answer(200, &[], &"x".repeat(65))),
            ],
            |result| {
                matches!(
                    result,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::TooLarge,
                        ..
                    })
                )
            },
            2,
        ),
        (
            "404 at the end of the redirects",
            vec![
                (front.as_str(), to_cdn.clone()),
                (cdn, answer(404, &[], "")),
            ],
            |result| matches!(result, Ok(None)),
            2,
        ),
        (
            "404 HTML at the end of the redirects",
            vec![
                (front.as_str(), to_cdn.clone()),
                (
                    cdn,
                    answer(404, &[("content-type", "text/html")], "<html>404</html>"),
                ),
            ],
            |result| matches!(result, Ok(None)),
            2,
        ),
        (
            "403 HTML at the end of the redirects",
            vec![
                (front.as_str(), to_cdn.clone()),
                (
                    cdn,
                    answer(403, &[("content-type", "text/html")], "<html>dark</html>"),
                ),
            ],
            |result| matches!(result, Err(ProviderError::Forbidden { .. })),
            2,
        ),
    ];
    for (name, script, check, sends) in rows {
        let wire = Arc::new(ScriptedWire::new());
        for (url, outcome) in script {
            wire.on(Method::Get, url, outcome);
        }
        let providers = providers_over(&wire);
        for _ in 0..5 {
            let result = providers
                .coverart
                .fetch_front(
                    EntityKind::ReleaseGroup,
                    RELEASE,
                    DownloadSize::Size500,
                    64,
                    RequestPriority::ImageFetch,
                )
                .await;
            assert!(check(&result), "{name}: got {result:?}");
        }
        assert_eq!(wire.sent().len(), sends * 5, "{name}: requests sent");
        assert_eq!(
            providers.limiter("coverartarchive").unwrap().cooling_for(),
            Duration::ZERO,
            "{name}: the archive is not rested"
        );
    }

    // Storage-node failures, at full size and background priority.
    let node = "https://ia600508.us.archive.org/9/items/mbid-x/front_500.jpg";
    let same_host = format!(
        "{}/release/{RELEASE}/front-500",
        coverart::COVER_ART_ARCHIVE_BASE
    );
    let fetch = |providers: &Providers| {
        let client = providers.coverart.clone();
        async move {
            client
                .fetch_front(
                    EntityKind::ReleaseGroup,
                    RELEASE,
                    DownloadSize::Size500,
                    1 << 20,
                    RequestPriority::BackgroundSync,
                )
                .await
        }
    };

    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &front, answer(307, &[("location", node)], ""));
    wire.on(
        Method::Get,
        node,
        Scripted::Transport(TransportKind::Connect),
    );
    let providers = providers_over(&wire);
    for _ in 0..5 {
        fetch(&providers).await.expect_err("the node is down");
    }
    assert!(
        !providers.coverart.executor().resting_after_failures(),
        "storage node down: a failing storage node does not rest the archive"
    );

    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        &front,
        answer(307, &[("location", &same_host)], ""),
    );
    wire.on(Method::Get, &same_host, answer(500, &[], ""));
    let providers = providers_over(&wire);
    for _ in 0..5 {
        fetch(&providers).await.expect_err("the archive fails");
    }
    assert!(
        providers.coverart.executor().resting_after_failures(),
        "archive host failing: failures on the archive's own host rest it"
    );

    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &front, answer(307, &[("location", node)], ""));
    wire.on(Method::Get, node, answer(429, &[("retry-after", "20")], ""));
    let providers = providers_over(&wire);
    fetch(&providers).await.expect_err("the node is busy");
    assert!(
        providers.limiter("coverartarchive").unwrap().cooling_for() > Duration::from_secs(10),
        "storage node busy: the wait the node named cools the row"
    );

    // A 200 HTML page where an image belongs is an outage resting CAA alone
    // for 30 s.
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        &front,
        answer(
            200,
            &[("content-type", "text/html; charset=utf-8")],
            "<title>Verifying your browser</title>",
        ),
    );
    let providers = providers_over(&wire);
    let page = providers
        .coverart
        .fetch_front(
            EntityKind::ReleaseGroup,
            RELEASE,
            DownloadSize::Size500,
            64,
            RequestPriority::ImageFetch,
        )
        .await
        .expect_err("200 HTML page");
    assert!(
        matches!(
            page,
            ProviderError::Unavailable {
                retry_after: Some(wait),
                ..
            } if wait == Duration::from_secs(30)
        ),
        "CAA 200 page: {page:?}"
    );
    assert_eq!(wire.sent().len(), 1, "CAA 200 page: one call");
    let cooling = providers.limiter("coverartarchive").unwrap().cooling_for();
    assert!(
        cooling <= Duration::from_secs(30)
            && cooling + Duration::from_millis(600) >= Duration::from_secs(30),
        "CAA 200 page: rests {cooling:?}, want 30 s"
    );
    assert!(
        providers
            .limiter("musicbrainz")
            .unwrap()
            .cooling_for()
            .is_zero(),
        "CAA 200 page must not rest musicbrainz"
    );
}

/// The ListenBrainz rules: the popularity 500 "currently disabled" is a
/// deliberate switch-off and the anti-scraper 401 an account the read
/// needs, neither retried nor resting the bucket; a 429 rests it for
/// `X-RateLimit-Reset-In`, else `Retry-After`, else from a minute (jittered
/// down by at most half), without a second try; an answer that says the
/// window is spent rests it until the window resets; and a success or
/// a refusal that is a web page is an outage resting ListenBrainz alone for
/// a minute, for an export's file too, while a 204 and the ZIP itself pass.
#[tokio::test(start_paused = true)]
async fn listenbrainz_hooks() {
    const PAGE: &[(&str, &str)] = &[("content-type", "text/html; charset=utf-8")];
    type Check = fn(&Result<Vec<listenbrainz::stats::ArtistStat>, ProviderError>) -> bool;
    let artists = format!(
        "{}/1/stats/sitewide/artists",
        listenbrainz::DEFAULT_BASE_URL
    );
    let rows: Vec<(&str, Scripted, Check, usize, Duration)> = vec![
        (
            "popularity switched off",
            answer(
                500,
                &[],
                r#"{"code": 500, "error": "Popularity API currently disabled due to high load"}"#,
            ),
            |result| matches!(result, Err(ProviderError::Disabled { .. })),
            1,
            Duration::ZERO,
        ),
        (
            "anti-scraper 401",
            answer(
                401,
                &[],
                r#"{"code":401,"error":"Due to bad actors and AI scrapers causing undue traffic on our sites, you need to provide an Auth token for this endpoint. Sorry for this mess."}"#,
            ),
            |result| matches!(result, Err(ProviderError::NotConfigured { .. })),
            1,
            Duration::ZERO,
        ),
        (
            "plain 401",
            answer(401, &[], r#"{"error": "Invalid authorization token."}"#),
            |result| matches!(result, Err(ProviderError::Unauthorized { .. })),
            1,
            Duration::ZERO,
        ),
        (
            "429 with Retry-After",
            answer(429, &[("retry-after", "7")], ""),
            |result| matches!(result, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(7)),
            1,
            Duration::from_secs(7),
        ),
        (
            "429 with X-RateLimit-Reset-In",
            answer(
                429,
                &[("x-ratelimit-reset-in", "12"), ("retry-after", "5")],
                "",
            ),
            |result| matches!(result, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(12)),
            1,
            Duration::from_secs(12),
        ),
        (
            "429 naming no wait",
            answer(429, &[], ""),
            |result| {
                matches!(
                    result,
                    Err(ProviderError::RateLimited {
                        retry_after: None,
                        ..
                    })
                )
            },
            1,
            Duration::from_secs(60),
        ),
        (
            "window spent",
            answer(
                200,
                &[
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset-in", "9"),
                ],
                r#"{"payload": {"artists": []}}"#,
            ),
            |result| matches!(result, Ok(rows) if rows.is_empty()),
            1,
            Duration::from_secs(9),
        ),
        (
            "browser check page",
            answer(200, PAGE, "<title>Verifying your browser</title>"),
            |result| matches!(result, Err(ProviderError::Unavailable { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(60)),
            1,
            Duration::from_secs(60),
        ),
        (
            "browser check page as a 403",
            answer(403, PAGE, "<title>Verifying your browser</title>"),
            |result| matches!(result, Err(ProviderError::Unavailable { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(60)),
            1,
            Duration::from_secs(60),
        ),
        (
            "no content",
            answer(204, PAGE, ""),
            |result| matches!(result, Ok(rows) if rows.is_empty()),
            1,
            Duration::ZERO,
        ),
    ];
    for (name, scripted, check, sends, rest) in rows {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Get, &artists, scripted);
        let providers = providers_over(&wire);
        let result = providers
            .listenbrainz
            .sitewide_top_artists("this_week", 10, 0, RequestPriority::UserInitiated)
            .await;
        assert!(check(&result), "{name}: got {result:?}");
        assert_eq!(wire.sent().len(), sends, "{name}: requests sent");
        let cooling = providers.limiter("listenbrainz").unwrap().cooling_for();
        let jitter = if name == "429 naming no wait" {
            rest / 2
        } else {
            Duration::from_millis(600)
        };
        assert!(
            cooling <= rest && cooling + jitter >= rest,
            "{name}: rests {cooling:?}, expected {rest:?}"
        );
        if name.contains("page") {
            let shared = providers.limiter("musicbrainz").unwrap().cooling_for();
            assert!(shared.is_zero(), "{name}: nobody asked MusicBrainz to wait");
        }
    }

    let file = format!("{}/1/export/7/download", listenbrainz::DEFAULT_BASE_URL);
    let dir = crate::common::ScratchDir::new("listenbrainz-export-page");
    let wire = Arc::new(ScriptedWire::new());
    let zip = [("content-type", "application/zip")];
    wire.answer(&file, 200, &zip, "PK");
    wire.answer(&file, 200, PAGE, "<title>Verifying your browser</title>");
    let providers = providers_over(&wire);
    let creds = listenbrainz::ListenBrainzCredentials {
        username: None,
        user_token: Some("token".to_owned()),
    };
    let download = async || {
        providers
            .listenbrainz
            .download_export(
                7,
                &creds,
                RequestPriority::BackgroundSync,
                &dir.join("export.zip"),
                (1024, Duration::from_secs(60)),
            )
            .await
    };
    assert!(matches!(download().await, Ok(2)), "the ZIP passes");
    let page = download().await;
    assert!(
        matches!(
            page,
            Err(DownloadError::Provider(ProviderError::Unavailable {
                retry_after: Some(_),
                ..
            }))
        ),
        "got {page:?}"
    );
    assert!(providers.listenbrainz.resting());
}

/// An artist's top release groups and top recordings, which ListenBrainz
/// refuses without a token, are never sent without one: the read is
/// "not configured" with nothing on the wire. With a token each goes out.
#[tokio::test(start_paused = true)]
async fn listenbrainz_token_only_reads_send_nothing_without_a_token() {
    use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
    const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let base = listenbrainz::DEFAULT_BASE_URL;
    let wire = Arc::new(ScriptedWire::new());
    for path in ["top-release-groups-for-artist", "top-recordings-for-artist"] {
        wire.on(
            Method::Get,
            &format!("{base}/1/popularity/{path}/{ARTIST}"),
            answer(200, &[], "[]"),
        );
    }
    let client = &providers_over(&wire).listenbrainz;
    let priority = RequestPriority::UserInitiated;
    let linked = ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: Some("token".to_owned()),
    };
    let named_only = ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: Some(String::new()),
    };
    for creds in [ListenBrainzCredentials::default(), named_only] {
        let albums = client
            .artist_top_release_groups(ARTIST, 5, &creds, priority)
            .await;
        let songs = client
            .artist_top_recordings(ARTIST, 5, &creds, priority)
            .await;
        assert!(
            matches!(albums, Err(ProviderError::NotConfigured { .. }))
                && matches!(songs, Err(ProviderError::NotConfigured { .. })),
            "{albums:?} {songs:?}"
        );
    }
    assert_eq!(wire.sent().len(), 0, "nothing reached ListenBrainz");

    client
        .artist_top_release_groups(ARTIST, 5, &linked, priority)
        .await
        .expect("albums read with a token");
    client
        .artist_top_recordings(ARTIST, 5, &linked, priority)
        .await
        .expect("songs read with a token");
    assert_eq!(wire.sent().len(), 2, "each went out once");
}

/// The scored similar-artists list is read from the labs host, naming its
/// dataset and carrying no token; the artist counts POST sends each id
/// once, sorted, with the caller's token when one is given and none
/// otherwise. Both hosts draw from the one `listenbrainz` bucket, so a
/// labs call and a main-API call back to back are a second apart.
#[tokio::test(start_paused = true)]
async fn listenbrainz_labs_and_artist_counts_share_one_bucket() {
    use droppedneedle_providers::executor::Body;
    use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
    const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const QUEEN: &str = "0383dadf-2a4e-4d10-a46a-e9e041da8eb3";
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        &format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL),
        answer(200, &[], "[]"),
    );
    wire.on(
        Method::Post,
        &format!("{}/1/popularity/artist", listenbrainz::DEFAULT_BASE_URL),
        answer(200, &[], "[]"),
    );
    let client = &providers_over(&wire).listenbrainz;
    let priority = RequestPriority::BackgroundSync;
    let linked = ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: Some("token".to_owned()),
    };

    let started = Instant::now();
    client
        .scored_similar_artists(RADIOHEAD, priority)
        .await
        .expect("labs answers");
    client
        .artist_popularity(
            &[
                RADIOHEAD.to_owned(),
                QUEEN.to_owned(),
                format!(" {RADIOHEAD} "),
            ],
            &linked,
            priority,
        )
        .await
        .expect("the counts answer");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(990) && waited < Duration::from_secs(2),
        "the second call waits for the shared bucket: {waited:?}"
    );

    let sent = wire.sent();
    assert_eq!(sent.len(), 2);
    let labs = &sent[0];
    assert_eq!(labs.url.host_str(), Some("labs.api.listenbrainz.org"));
    assert_eq!(labs.url.path(), "/similar-artists/json");
    assert_eq!(labs.query("artist_mbids").as_deref(), Some(RADIOHEAD));
    assert_eq!(
        labs.query("algorithm").as_deref(),
        Some(listenbrainz::SIMILAR_ARTISTS_ALGORITHM)
    );
    assert!(
        !labs
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization")),
        "labs gets no token"
    );
    let Body::Json(body) = &sent[1].body else {
        panic!("the counts are asked with a JSON body");
    };
    let body: serde_json::Value = serde_json::from_slice(body).expect("the body is JSON");
    assert_eq!(
        body,
        serde_json::json!({"artist_mbids": [QUEEN, RADIOHEAD]}),
        "each id once, sorted"
    );
    let authorization = |sent: &droppedneedle_providers::test_support::Sent| {
        sent.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone())
    };
    assert_eq!(authorization(&sent[1]).as_deref(), Some("Token token"));

    client
        .artist_popularity(
            &[RADIOHEAD.to_owned()],
            &ListenBrainzCredentials::default(),
            priority,
        )
        .await
        .expect("the counts answer without a token");
    assert_eq!(authorization(&wire.sent()[2]), None, "no token, none sent");
}

/// A rate rest is shared: a 429 from labs rests the whole row, the main
/// API included.
#[tokio::test(start_paused = true)]
async fn a_labs_rate_limit_rests_the_main_api() {
    let labs = format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL);
    let radiohead = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &labs, answer(429, &[("retry-after", "7")], ""));
    let providers = providers_over(&wire);
    providers
        .listenbrainz
        .scored_similar_artists(radiohead, RequestPriority::UserInitiated)
        .await
        .expect_err("labs is rate limited");
    let cooling = providers.limiter("listenbrainz").unwrap().cooling_for();
    assert!(
        cooling > Duration::from_secs(6) && cooling <= Duration::from_secs(7),
        "a labs 429 rests the shared row: {cooling:?}"
    );
}

/// The MetaBrainz hosts share one rest: a wait the official MusicBrainz
/// host asks for rests the Cover Art Archive and ListenBrainz too, while a
/// wait an archive.org storage node names rests only the Cover Art Archive
/// row, since that answer is not the MetaBrainz gateway's.
#[tokio::test(start_paused = true)]
async fn a_metabrainz_wait_rests_every_metabrainz_host() {
    let wire = Arc::new(ScriptedWire::new());
    let official = format!("{}/release/{RELEASE}", musicbrainz::MB_API_BASE);
    wire.answer(&official, 429, &[("retry-after", "20")], "");
    let providers = providers_over(&wire);
    providers
        .musicbrainz
        .fixed(MbSource::official(), RequestPriority::UserInitiated)
        .lookup_release(RELEASE, &[], Criticality::IdentityCritical)
        .await
        .expect_err("the gateway says wait");
    for source in ["coverartarchive", "listenbrainz"] {
        let rest = providers.limiter(source).expect("row").cooling_for();
        assert!(
            rest > Duration::from_secs(10),
            "{source} waits out MusicBrainz's rest: {rest:?}"
        );
    }
    assert_eq!(
        providers.limiter("lastfm").expect("row").cooling_for(),
        Duration::ZERO,
        "Last.fm sits outside the MetaBrainz rest"
    );

    let front = format!(
        "{}/release-group/{RELEASE}/front-500",
        coverart::COVER_ART_ARCHIVE_BASE
    );
    let node = "https://ia600508.us.archive.org/9/items/mbid-x/front_500.jpg";
    let wire = Arc::new(ScriptedWire::new());
    wire.on(Method::Get, &front, answer(307, &[("location", node)], ""));
    wire.on(Method::Get, node, answer(429, &[("retry-after", "20")], ""));
    let providers = providers_over(&wire);
    providers
        .coverart
        .fetch_front(
            EntityKind::ReleaseGroup,
            RELEASE,
            DownloadSize::Size500,
            1 << 20,
            RequestPriority::BackgroundSync,
        )
        .await
        .expect_err("the storage node says wait");
    assert!(
        providers
            .limiter("coverartarchive")
            .expect("row")
            .cooling_for()
            > Duration::from_secs(10),
        "the archive row waits out the wait its storage node named"
    );
    for source in ["musicbrainz", "listenbrainz"] {
        assert_eq!(
            providers.limiter(source).expect("row").cooling_for(),
            Duration::ZERO,
            "a storage node's wait does not rest {source}"
        );
    }
}

/// The Last.fm rules: an error code inside an answer is read whatever the
/// status. Error 6 is "no such thing", 29 rests the bucket a second, 11
/// and 16 are a passing outage worth another try, 10 is a refused key,
/// and 33 is Pro Required.
#[tokio::test(start_paused = true)]
async fn lastfm_hooks() {
    type Check = fn(&Result<(), ProviderError>) -> bool;
    let envelope = |code: i64| format!(r#"{{"error": {code}, "message": "upstream says so"}}"#);
    let rows: Vec<(&str, Scripted, Check, usize, Duration)> = vec![
        (
            "error 6 in a 200",
            answer(200, &[], &envelope(6)),
            |result| matches!(result, Err(ProviderError::NotFound { .. })),
            1,
            Duration::ZERO,
        ),
        (
            "error 29 in a 200",
            answer(200, &[], &envelope(29)),
            |result| matches!(result, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(1)),
            2,
            Duration::from_secs(1),
        ),
        (
            "error 11 in a 200",
            answer(200, &[], &envelope(11)),
            |result| matches!(result, Err(ProviderError::Unavailable { .. })),
            2,
            Duration::ZERO,
        ),
        (
            "error 16 in a 200",
            answer(200, &[], &envelope(16)),
            |result| matches!(result, Err(ProviderError::Unavailable { .. })),
            2,
            Duration::ZERO,
        ),
        (
            "error 10 in a 403",
            answer(
                403,
                &[],
                include_str!("../fixtures/lastfm/invalid_key.json"),
            ),
            |result| matches!(result, Err(ProviderError::Rejected { code: 10, .. })),
            1,
            Duration::ZERO,
        ),
        (
            "error 33 in a 403",
            answer(
                403,
                &[],
                include_str!("../fixtures/lastfm/pro_required.json"),
            ),
            |result| {
                matches!(
                    result,
                    Err(error @ ProviderError::SubscriptionRequired { provider: "lastfm" })
                        if !error.is_retriable()
                            && !error.trips_breaker()
                            && error.is_deterministic()
                )
            },
            1,
            Duration::ZERO,
        ),
        (
            "an unlisted code in a 200",
            answer(200, &[], &envelope(8)),
            |result| matches!(result, Err(ProviderError::BadRequest { status: 200, .. })),
            1,
            Duration::ZERO,
        ),
    ];
    let creds = lastfm::LastFmCredentials {
        api_key: "key".to_owned(),
        ..lastfm::LastFmCredentials::default()
    };
    for (name, scripted, check, sends, rest) in rows {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Get, lastfm::DEFAULT_BASE_URL, scripted);
        let providers = providers_over(&wire);
        let result = providers
            .lastfm
            .check_api_key(&creds, RequestPriority::UserInitiated)
            .await;
        assert!(check(&result), "{name}: got {result:?}");
        assert_eq!(wire.sent().len(), sends, "{name}: requests sent");
        let cooling = providers.limiter("lastfm").unwrap().cooling_for();
        assert!(
            cooling <= rest && cooling + Duration::from_millis(600) >= rest,
            "{name}: rests {cooling:?}, expected {rest:?}"
        );
    }

    let pro_api =
        droppedneedle_kernel::error::ApiError::from(ProviderError::SubscriptionRequired {
            provider: "lastfm",
        });
    assert_eq!(pro_api.status().as_u16(), 409, "{pro_api:?}");
    assert_eq!(pro_api.code(), "PROVIDER_NOT_CONFIGURED");
}

/// Last.fm credential verification: `check_api_key` uses unsigned
/// `auth.getToken` without needing a secret; `verify_credentials` uses signed
/// `auth.getSession` with an unissued token and accepts ONLY Last.fm JSON
/// error 4 (rejecting a bare HTTP 401, HTTP 200, and errors 10, 13, 26).
#[tokio::test(start_paused = true)]
async fn lastfm_credential_verification_uses_free_auth_checks() {
    let key_only = lastfm::LastFmCredentials {
        api_key: "key".to_owned(),
        ..lastfm::LastFmCredentials::default()
    };
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        lastfm::DEFAULT_BASE_URL,
        answer(200, &[], r#"{"token":"abc123"}"#),
    );
    providers_over(&wire)
        .lastfm
        .check_api_key(&key_only, RequestPriority::UserInitiated)
        .await
        .expect("unsigned auth.getToken succeeds without a secret");
    let sent = wire.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].url.as_str().contains("method=auth.getToken"));
    assert!(!sent[0].url.as_str().contains("api_sig="));

    let pair = lastfm::LastFmCredentials {
        api_key: "key".to_owned(),
        shared_secret: "secret".to_owned(),
        ..lastfm::LastFmCredentials::default()
    };

    // JSON error 4 proves both key and secret passed Last.fm's checks.
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        lastfm::DEFAULT_BASE_URL,
        answer(
            403,
            &[],
            r#"{"error":4,"message":"Unauthorized Token - This token has not been issued"}"#,
        ),
    );
    providers_over(&wire)
        .lastfm
        .verify_credentials(&pair, RequestPriority::UserInitiated)
        .await
        .expect("JSON error 4 verifies key and secret");
    let sent = wire.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].url.as_str().contains("method=auth.getSession"));
    assert!(sent[0].url.as_str().contains("api_sig="));

    type Check = fn(&Result<(), ProviderError>) -> bool;
    let refusals: Vec<(&str, Scripted, Check)> = vec![
        (
            "bare HTTP 401 from proxy or WAF",
            answer(401, &[], "Unauthorized"),
            |r| matches!(r, Err(ProviderError::Unauthorized { provider: "lastfm" })),
        ),
        (
            "unexpected HTTP 200 for unissued token",
            answer(200, &[], r#"{"ok":true}"#),
            |r| matches!(r, Err(ProviderError::Payload { .. })),
        ),
        (
            "error 10 invalid key",
            answer(
                403,
                &[],
                include_str!("../fixtures/lastfm/invalid_key.json"),
            ),
            |r| matches!(r, Err(ProviderError::Rejected { code: 10, .. })),
        ),
        (
            "error 13 bad signature",
            answer(
                400,
                &[],
                r#"{"error":13,"message":"Invalid method signature supplied"}"#,
            ),
            |r| matches!(r, Err(ProviderError::Rejected { code: 13, .. })),
        ),
        (
            "error 26 suspended key",
            answer(403, &[], r#"{"error":26,"message":"Suspended API key"}"#),
            |r| matches!(r, Err(ProviderError::Rejected { code: 26, .. })),
        ),
    ];
    for (name, scripted, check) in refusals {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Get, lastfm::DEFAULT_BASE_URL, scripted);
        let result = providers_over(&wire)
            .lastfm
            .verify_credentials(&pair, RequestPriority::UserInitiated)
            .await;
        assert!(check(&result), "{name}: got {result:?}");
    }
}

/// TheAudioDB paces by the key saved: a shared free key, or none, at the
/// free row of 30 a minute; any other key at the premium row. A 429 that
/// names no wait rests the free row a minute.
#[tokio::test(start_paused = true)]
async fn audiodb_rows_follow_the_saved_key() {
    const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let url = |key: &str| format!("{}/{key}/artist-mb.php", audiodb::DEFAULT_BASE_URL);
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&url("123"), 200, &[], r#"{"artists": null}"#);
    wire.answer(&url("premium-key"), 200, &[], r#"{"artists": null}"#);
    let providers = providers_over(&wire);
    let free = providers.limiter("audiodb").unwrap();
    let premium = providers.limiter("audiodb-premium").unwrap();
    let user = RequestPriority::UserInitiated;

    let found = providers.audiodb.artist_by_mbid("", ARTIST, user).await;
    assert!(matches!(found, Ok(None)), "{found:?}");
    assert_eq!((free.remaining(), premium.remaining()), (0, 2));

    let found = providers
        .audiodb
        .artist_by_mbid("premium-key", ARTIST, user)
        .await;
    assert!(matches!(found, Ok(None)), "{found:?}");
    assert_eq!((free.remaining(), premium.remaining()), (0, 1));
    let paths: Vec<String> = wire
        .sent()
        .iter()
        .map(|sent| sent.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v1/json/123/artist-mb.php",
            "/api/v1/json/premium-key/artist-mb.php"
        ]
    );

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&url("2"), 200, &[], r#"{"artists": null}"#);
    let providers = providers_over(&wire);
    let found = providers.audiodb.artist_by_mbid(" 2 ", ARTIST, user).await;
    assert!(matches!(found, Ok(None)), "{found:?}");
    let (free, premium) = (
        providers.limiter("audiodb").unwrap(),
        providers.limiter("audiodb-premium").unwrap(),
    );
    assert_eq!(
        (free.remaining(), premium.remaining()),
        (0, 2),
        "the other shared key paces on the free row"
    );
    assert_eq!(wire.sent()[0].url.path(), "/api/v1/json/2/artist-mb.php");

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(&url("123"), 429, &[], "");
    let providers = providers_over(&wire);
    let found = providers
        .audiodb
        .artist_by_mbid("123", ARTIST, RequestPriority::BackgroundSync)
        .await;
    assert!(
        matches!(found, Err(ProviderError::RateLimited { .. })),
        "{found:?}"
    );
    let rest = providers.limiter("audiodb").unwrap().cooling_for();
    assert!(
        rest > Duration::from_secs(59) && rest <= Duration::from_secs(60),
        "rests a minute: {rest:?}"
    );
}

/// The AcoustID rules: a 4xx naming error code 4 (invalid app key), 6
/// (invalid user key) or 21 (missing user key) is a refused key, a 4xx
/// naming another code waits on that code, and a 200 whose status is not
/// "ok" an outage.
#[tokio::test(start_paused = true)]
async fn acoustid_hooks() {
    let lookup = format!("{}/v2/lookup", acoustid::DEFAULT_BASE_URL);
    type Check = fn(&acoustid::BatchOutcome) -> bool;
    let rows: Vec<(&str, Scripted, Check)> = vec![
        (
            "code 4 in a 400",
            answer(
                400,
                &[],
                r#"{"status": "error", "error": {"code": 4, "message": "invalid API key"}}"#,
            ),
            |outcome| *outcome == acoustid::BatchOutcome::KeyRefused,
        ),
        (
            "code 6 in a 400",
            answer(
                400,
                &[],
                r#"{"status": "error", "error": {"code": 6, "message": "invalid user API key"}}"#,
            ),
            |outcome| *outcome == acoustid::BatchOutcome::KeyRefused,
        ),
        (
            "code 21 in a 400",
            answer(
                400,
                &[],
                r#"{"status": "error", "error": {"code": 21, "message": "user API key required"}}"#,
            ),
            |outcome| *outcome == acoustid::BatchOutcome::KeyRefused,
        ),
        (
            "another 400",
            answer(
                400,
                &[],
                r#"{"status": "error", "error": {"code": 2, "message": "missing parameter"}}"#,
            ),
            |outcome| {
                *outcome == acoustid::BatchOutcome::Unavailable(acoustid::Unanswered::Code(2))
            },
        ),
        (
            "a 200 that did not succeed",
            answer(200, &[], r#"{"status": "error"}"#),
            |outcome| matches!(outcome, acoustid::BatchOutcome::Unavailable { .. }),
        ),
    ];
    for (name, scripted, check) in rows {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Post, &lookup, scripted);
        let providers = providers_over(&wire);
        let outcome = providers
            .acoustid
            .lookup_batch_request(
                "key",
                "",
                &[acoustid::BatchQuery {
                    fingerprint: "print",
                    duration_secs: 200,
                }],
                RequestPriority::UserInitiated,
            )
            .await;
        assert!(check(&outcome), "{name}: got {outcome:?}");
    }

    // AcoustID's "too many requests" code rests the client as a 429 does.
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Post,
        &lookup,
        answer(
            400,
            &[],
            r#"{"status": "error", "error": {"code": 14, "message": "too many requests"}}"#,
        ),
    );
    let providers = providers_over(&wire);
    let outcome = providers
        .acoustid
        .lookup_batch_request(
            "key",
            "",
            &[acoustid::BatchQuery {
                fingerprint: "print",
                duration_secs: 200,
            }],
            RequestPriority::UserInitiated,
        )
        .await;
    assert_eq!(
        outcome,
        acoustid::BatchOutcome::Unavailable(acoustid::Unanswered::Paused)
    );
    assert!(
        !providers
            .limiter("acoustid")
            .expect("the AcoustID limiter")
            .cooling_for()
            .is_zero(),
        "code 14 rests AcoustID"
    );
}

/// GitHub: a 403 that says the allowance is spent rests until
/// `x-ratelimit-reset`, one that names a wait rests that long, one with no
/// rate-limit header at all rests a minute, and one that reports allowance
/// left is a refusal.
#[tokio::test(start_paused = true)]
async fn github_hooks() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_providers::github;

    let reset = (SystemClock.now_unix() + 120).to_string();
    type Check = fn(&ProviderError) -> bool;
    let rows: Vec<(&str, Scripted, Check, Duration)> = vec![
        (
            "403 with the allowance spent",
            answer(
                403,
                &[
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", &reset),
                ],
                "{}",
            ),
            |error| matches!(error, ProviderError::RateLimited { .. }),
            Duration::from_secs(120),
        ),
        (
            "403 naming a wait",
            answer(403, &[("retry-after", "30")], "{}"),
            |error| matches!(error, ProviderError::RateLimited { retry_after: Some(wait), .. } if *wait == Duration::from_secs(30)),
            Duration::from_secs(30),
        ),
        (
            "403 with no rate-limit headers (a secondary limit)",
            answer(403, &[], "{}"),
            |error| {
                matches!(
                    error,
                    ProviderError::RateLimited {
                        retry_after: None,
                        ..
                    }
                )
            },
            Duration::from_secs(60),
        ),
        (
            "plain 403",
            answer(403, &[("x-ratelimit-remaining", "12")], "{}"),
            |error| matches!(error, ProviderError::Forbidden { .. }),
            Duration::ZERO,
        ),
    ];
    for (name, scripted, check, rest) in rows {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Get, &url("releases"), scripted);
        let limiter = Arc::new(RateLimiter::new(RatePolicy::new(1000.0, 1000)));
        let executor = Executor::new(
            &github::SPEC,
            limiter.clone(),
            wire.clone(),
            Arc::new(ServiceHealth::new()),
            Arc::new(SystemClock),
        );
        let error = executor
            .send(get("releases"), RequestPriority::UserInitiated)
            .await
            .expect_err(name);
        assert!(check(&error), "{name}: got {error:?}");
        assert_eq!(wire.sent().len(), 1, "{name}: requests sent");
        let cooling = limiter.cooling_for();
        assert!(
            cooling <= rest && cooling + Duration::from_secs(2) >= rest,
            "{name}: rests {cooling:?}, expected {rest:?}"
        );
    }
}

/// Ticketmaster: a 429 naming the spent daily allowance rests until
/// `Rate-Limit-Reset` (unix milliseconds), or an hour when it names none,
/// and the key its body echoes reaches no error, answer or log line.
#[test]
fn ticketmaster_quota_hook() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::error::ApiError;

    let quota = r#"{"fault": {"faultstring": "Rate limit quota violation. Quota limit exceeded. Identifier : TM-SECRET", "detail": {"errorcode": "policies.ratelimit.QuotaViolation"}}}"#;
    let reset_ms = ((SystemClock.now_unix() + 120) * 1000).to_string();
    let rows: Vec<(&str, Scripted, Duration)> = vec![
        (
            "allowance spent, with its reset",
            answer(429, &[("rate-limit-reset", &reset_ms)], quota),
            Duration::from_secs(120),
        ),
        (
            "allowance spent, no reset named",
            answer(429, &[], quota),
            Duration::from_secs(3600),
        ),
    ];
    for (name, scripted, rest) in rows {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(
            Method::Get,
            "http://127.0.0.1:9/ticketmaster/attractions.json",
            scripted,
        );
        let providers = providers_over(&wire);
        let (error, logs) = crate::common::logs::capture_logs(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(providers.ticketmaster.search_attractions(
                    "TM-SECRET",
                    "Radiohead",
                    RequestPriority::UserInitiated,
                ))
                .expect_err(name)
        });
        assert!(
            matches!(error, ProviderError::RateLimited { retry_after: Some(wait), .. } if wait <= rest && wait + Duration::from_secs(2) >= rest),
            "{name}: got {error:?}"
        );
        let answered = ApiError::from(error.clone());
        let seen = format!("{error} {error:?} {answered:?} {logs}");
        assert!(
            !seen.contains("TM-SECRET"),
            "{name}: the key leaked: {seen}"
        );
        assert_eq!(wire.sent().len(), 1, "{name}: requests sent");
        assert!(
            !providers.ticketmaster.resting_after_failures(),
            "{name}: a rest the provider asked for is not an outage"
        );
        let cooling = providers.ticketmaster.cooling_for();
        assert!(
            cooling <= rest && cooling + Duration::from_secs(2) >= rest,
            "{name}: rests {cooling:?}, expected {rest:?}"
        );
    }
}

/// A renamed repository's redirect is followed on the same host, so the
/// update check still finds its releases; a redirect to another host is
/// refused.
#[tokio::test]
async fn github_follows_a_renamed_repository() {
    let releases = "http://127.0.0.1:9/releases";
    let moved = "http://127.0.0.1:9/repositories/42/releases";
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        releases,
        answer(301, &[("location", moved)], ""),
    );
    wire.answer(
        moved,
        200,
        &[],
        r#"[{"tag_name": "v3.0.0", "draft": false, "prerelease": false}]"#,
    );
    let providers = Providers::unpaced(wire.clone());
    let found = providers
        .github
        .latest_release(RequestPriority::UserInitiated)
        .await
        .expect("the moved list reads")
        .map(|release| release.tag_name);
    assert_eq!(found.as_deref(), Some("v3.0.0"));

    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        releases,
        answer(301, &[("location", "https://example.com/releases")], ""),
    );
    let providers = Providers::unpaced(wire.clone());
    assert!(
        providers
            .github
            .fetch_releases(RequestPriority::UserInitiated)
            .await
            .is_empty()
    );
    assert_eq!(wire.sent().len(), 1, "the other host is never asked");
}

/// YouTube's refusals answer honestly. A key it does not accept (the
/// recorded 400) answers the refused-key 409 on search. A spent daily quota
/// is a 503 naming YouTube with the wait until the quota day turns at 08:00
/// UTC, and the rest of that day sends nothing.
#[tokio::test]
async fn youtube_refusals_answer_honestly() {
    use droppedneedle_kernel::error::ApiError;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_providers::youtube::{YouTubeClient, YouTubeSettings, YoutubeError};

    const SEARCH: &str = "http://127.0.0.1:9/youtube/youtube/v3/search";
    let invalid_key = include_str!("../fixtures/youtube/search_invalid_key.json");
    let quota_spent = r#"{"error": {"code": 403, "message": "quota", "errors": [{"reason": "quotaExceeded", "domain": "youtube.quota"}]}}"#;
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(SEARCH, 400, &[], invalid_key);
    wire.answer(SEARCH, 403, &[], quota_spent);
    let providers = Providers::unpaced(wire.clone());
    let scratch = crate::common::ScratchDir::new("youtube-refusals");
    // 18:00 UTC: the quota day turns at 08:00 UTC, in fourteen hours.
    let clock = Arc::new(ManualClock::at((1_777_939_200 + 18 * 3600) * 1000));
    let client = YouTubeClient::new(
        providers.youtube.clone(),
        scratch.join("youtube_quota.json"),
        YouTubeSettings {
            api_key: "not-a-key".to_owned(),
            enabled: true,
            api_enabled: true,
            daily_quota_limit: 80,
        },
        clock,
        providers.cache.clone(),
    )
    .unwrap();
    let refused = |result: Result<Option<String>, YoutubeError>| match result {
        Err(YoutubeError::Provider(error)) => ApiError::from(error),
        other => panic!("not a provider failure: {other:?}"),
    };

    let answered = refused(
        client
            .search_video("Portishead", "Dummy", RequestPriority::UserInitiated)
            .await,
    );
    assert_eq!(answered.status().as_u16(), 409, "{answered:?}");
    assert_eq!(answered.code(), "PROVIDER_NOT_CONFIGURED");

    let spent = client
        .search_video("Portishead", "Third", RequestPriority::UserInitiated)
        .await;
    assert!(
        matches!(
            &spent,
            Err(YoutubeError::Provider(ProviderError::Unavailable {
                provider: "youtube",
                retry_after: Some(wait),
            })) if *wait == Duration::from_secs(14 * 3600)
        ),
        "{spent:?}"
    );
    let answered = refused(spent);
    assert_eq!(answered.status().as_u16(), 503, "{answered:?}");
    assert_eq!(answered.code(), "PROVIDER_UNAVAILABLE");

    assert!(matches!(
        client
            .search_video("Portishead", "Roseland", RequestPriority::UserInitiated)
            .await,
        Err(YoutubeError::QuotaExhausted)
    ));
    assert_eq!(wire.sent().len(), 2, "nothing more is sent today");
}

/// A key in the query or in the path never shows in the error or in any
/// log line when the request fails in transport.
#[test]
fn a_key_in_the_url_never_reaches_an_error_or_a_log() {
    let ((query_error, path_error), logs) = crate::common::logs::capture_logs(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
                let executor = Executor::new(
                    &SPEC,
                    Arc::new(RateLimiter::new(RatePolicy::new(1000.0, 1000))),
                    Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
                    Arc::new(ServiceHealth::new()),
                    Arc::new(SystemClock),
                );
                // Nothing listens on the discard port.
                let base = Url::parse("http://127.0.0.1:9/api").unwrap();
                let query = executor
                    .send(
                        Request::get(&base, &["search"], &[("api_key", "SECRET")]).unwrap(),
                        RequestPriority::UserInitiated,
                    )
                    .await
                    .expect_err("nothing listens");
                let path = executor
                    .send(
                        Request::get(&base, &["SECRET", "search.php"], &[]).unwrap(),
                        RequestPriority::UserInitiated,
                    )
                    .await
                    .expect_err("nothing listens");
                (query, path)
            })
    });
    for error in [&query_error, &path_error] {
        assert!(
            matches!(error, ProviderError::Transport { .. }),
            "{error:?}"
        );
        let text = format!("{error} {error:?}");
        assert!(
            !text.contains("SECRET") && !text.contains("127.0.0.1"),
            "{text}"
        );
    }
    assert!(logs.contains("provider"), "the failure is logged: {logs}");
    assert!(!logs.contains("SECRET"), "{logs}");
    assert!(!logs.contains("/api/"), "{logs}");
}

/// A Newznab indexer holds to the daily caps its answers report. At its api
/// cap it is not called again until the cap frees up: a day after the oldest
/// call it counts. An NZB grab spends the grab cap and shows on the `newznab`
/// row, and is not sent once the cap is reached.
#[tokio::test]
async fn a_newznab_indexer_holds_to_its_daily_caps() {
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_providers::newznab::NewznabError;

    const NOW: i64 = 1_800_000_000;
    const NZB: &str = "https://cdn.indexer.test/getnzb/1.nzb";

    // The api cap. OLDEST is an hour before NOW.
    const OLDEST: &str = "Fri, 15 Jan 2027 07:00:00 GMT";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://indexer.test/api",
        200,
        &[],
        format!(
            r#"<rss xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>
<newznab:apilimits apiCurrent="100" apiMax="100" grabCurrent="3" grabMax="50" apiOldestTime="{OLDEST}"/>
</channel></rss>"#
        ),
    );
    let clock = Arc::new(ManualClock::at(NOW * 1000));
    let providers = Providers::over_wire(wire.clone(), clock.clone(), ProviderEndpoints::closed());
    let client = providers
        .newznab
        .client("idx", "Indexer", "https://indexer.test/api", "KEY");
    let search = || client.search("Radiohead", &[], 0, 100, RequestPriority::UserInitiated);

    let (releases, _) = search()
        .await
        .expect("api cap: the answer that reports the cap");
    assert!(releases.is_empty(), "api cap");
    assert_eq!(wire.sent().len(), 1, "api cap");

    let refusals = [
        search().await.map(|_| ()),
        client
            .caps(RequestPriority::BackgroundSync)
            .await
            .map(|_| ()),
    ];
    for refused in refusals {
        match refused {
            Err(NewznabError::Provider(ProviderError::RateLimited {
                retry_after: Some(wait),
                ..
            })) => assert_eq!(wait, Duration::from_secs(23 * 3600), "api cap"),
            other => panic!("api cap: not held to the cap: {other:?}"),
        }
    }
    assert_eq!(
        wire.sent().len(),
        1,
        "api cap: nothing sent while the cap holds"
    );

    clock.advance(23 * 3600 * 1000);
    search().await.expect("api cap: the cap freed up");
    assert_eq!(wire.sent().len(), 2, "api cap: freed up");

    // The grab cap.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://indexer.test/api",
        200,
        &[],
        r#"<rss xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>
<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="4" grabMax="5"/>
</channel></rss>"#,
    );
    wire.answer(NZB, 200, &[], "<nzb></nzb>");
    let providers = Providers::over_wire(
        wire.clone(),
        Arc::new(ManualClock::at(NOW * 1000)),
        ProviderEndpoints::closed(),
    );
    let client = providers
        .newznab
        .client("idx", "Indexer", "https://indexer.test/api", "KEY");
    let priority = RequestPriority::BackgroundSync;
    client
        .search("Radiohead", &[], 0, 100, priority)
        .await
        .expect("grab cap: the answer that reports the counts");

    let nzb = client
        .fetch_nzb(NZB, priority)
        .await
        .expect("grab cap: the grab");
    assert_eq!(nzb, b"<nzb></nzb>", "grab cap");
    let row = providers.limiter("newznab").expect("the newznab row");
    let sent: u64 = row.calls().iter().map(|count| count.calls).sum();
    assert_eq!(sent, 2, "grab cap: the search and the grab show on the row");

    assert!(
        matches!(
            client.fetch_nzb(NZB, priority).await,
            Err(ProviderError::RateLimited { .. })
        ),
        "grab cap: the second grab is refused"
    );
    assert_eq!(
        wire.sent().len(),
        2,
        "grab cap: nothing sent while the grab cap holds"
    );
}

/// A Newznab API redirect stays on the indexer's host and port and never
/// takes https down to http, so the key goes nowhere else; a path moved on
/// the same host and an http-to-https upgrade are followed.
#[tokio::test]
async fn a_newznab_api_redirect_stays_on_host_and_port_without_downgrade() {
    use droppedneedle_providers::newznab::{NewznabClient, NewznabError};

    fn client(wire: &Arc<ScriptedWire>, id: &str, base: &str) -> NewznabClient {
        Providers::unpaced(wire.clone())
            .newznab
            .client(id, "Indexer", base, "KEY")
    }

    async fn search(client: &NewznabClient) -> Result<(), NewznabError> {
        client
            .search("Radiohead", &[], 0, 100, RequestPriority::UserInitiated)
            .await
            .map(|_| ())
    }

    fn assert_redirect(result: Result<(), NewznabError>, status: u16) {
        match result {
            Err(NewznabError::Provider(ProviderError::Redirect { status: got, .. })) => {
                assert_eq!(got, status)
            }
            other => panic!("expected the hop refused: {other:?}"),
        }
    }

    const XML: &str = "<rss><channel></channel></rss>";
    let (base, location) = ("https://indexer.test/api", "http://indexer.test/api");
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", location)], "");
    assert_redirect(search(&client(&wire, "downgrade", base)).await, 302);
    assert_eq!(wire.sent().len(), 1, "nothing sent to http");

    let (base, location) = (
        "https://indexer.test:8443/api",
        "https://indexer.test:8444/api",
    );
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", location)], "");
    assert_redirect(search(&client(&wire, "port", base)).await, 302);
    assert_eq!(wire.sent().len(), 1, "nothing sent to another port");

    let (base, location) = ("http://indexer.test:8080/api", "https://indexer.test/api");
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", location)], "");
    assert_redirect(search(&client(&wire, "reporthttps", base)).await, 302);
    assert_eq!(wire.sent().len(), 1, "nothing sent to https's default port");

    let base = "http://indexer.test/api";
    let upgraded = "https://indexer.test/api";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", upgraded)], "");
    wire.answer(upgraded, 302, &[("location", base)], "");
    assert_redirect(search(&client(&wire, "multihop", base)).await, 302);
    assert_eq!(
        wire.sent().len(),
        2,
        "the upgrade was followed, the fall back not"
    );

    let base = "https://indexer.test/api";
    let moved = "https://indexer.test/api/v2";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", moved)], "");
    wire.answer(moved, 200, &[], XML);
    search(&client(&wire, "moved", base))
        .await
        .expect("a path moved on the same host is followed");
    assert_eq!(wire.sent().len(), 2);

    let base = "http://indexer.test/api";
    let upgraded = "https://indexer.test/other";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(base, 302, &[("location", upgraded)], "");
    wire.answer(upgraded, 200, &[], XML);
    search(&client(&wire, "upgrade", base))
        .await
        .expect("http may move to https");
    assert_eq!(wire.sent().len(), 2);
}

/// A Newznab grab refuses a first URL that is not a web address, never
/// downgrades from https to http, and once the indexer is public refuses a
/// hop or a first URL on a private address before connecting; a LAN
/// indexer still grabs from its own LAN address.
#[tokio::test]
async fn a_newznab_nzb_grab_enforces_first_url_no_downgrade_and_public_to_private() {
    use droppedneedle_providers::newznab::NewznabClient;

    const NZB: &str = "<nzb></nzb>";

    fn client(wire: &Arc<ScriptedWire>, id: &str, base: &str) -> NewznabClient {
        Providers::unpaced(wire.clone())
            .newznab
            .client(id, "Indexer", base, "KEY")
    }

    let priority = RequestPriority::BackgroundSync;
    const CAPS: &str = r#"<rss xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>
<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="4" grabMax="5"/>
</channel></rss>"#;

    // A first URL that is not a plain web address is refused before the
    // grab cap is spent or anything is sent. The cap is seeded at 4 of 5,
    // so a refused URL that spent a token would leave no room for the last
    // real grab.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer("https://indexer.test/api", 200, &[], CAPS);
    wire.answer("https://indexer.test/getnzb/1.nzb", 200, &[], NZB);
    let indexer = client(&wire, "first", "https://indexer.test/api");
    indexer
        .caps(priority)
        .await
        .expect("the caps that report the grab counts");
    for refused in [
        "ftp://indexer.test/x.nzb",
        "file:///etc/passwd",
        "https://user:secret@indexer.test/x.nzb",
        "http://169.254.169.254/latest/meta-data",
    ] {
        let error = indexer.fetch_nzb(refused, priority).await.unwrap_err();
        assert!(
            matches!(error, ProviderError::Invalid { .. }),
            "{refused}: {error:?}"
        );
    }
    assert_eq!(wire.sent().len(), 1, "nothing sent for a refused first URL");
    let bytes = indexer
        .fetch_nzb("https://indexer.test/getnzb/1.nzb", priority)
        .await
        .expect("the last grab is still there");
    assert_eq!(bytes, NZB.as_bytes());
    assert!(
        matches!(
            indexer
                .fetch_nzb("https://indexer.test/getnzb/1.nzb", priority)
                .await,
            Err(ProviderError::RateLimited { .. })
        ),
        "a refused first URL spent no grab"
    );

    // https never moves down to http.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://cdn.indexer.test/x.nzb",
        302,
        &[("location", "http://cdn.indexer.test/x.nzb")],
        "",
    );
    let error = client(&wire, "down", "https://indexer.test/api")
        .fetch_nzb("https://cdn.indexer.test/x.nzb", priority)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            ProviderError::Redirect { status: 302, .. } | ProviderError::Invalid { .. }
        ),
        "{error:?}"
    );
    assert_eq!(wire.sent().len(), 1, "nothing sent to http");

    // An answer from a public peer makes the next hop public-only: a
    // redirect to a loopback address is refused before it is sent.
    let wire = Arc::new(ScriptedWire::new());
    wire.mark_peer_public("https://cdn.indexer.test/x.nzb");
    wire.answer(
        "https://cdn.indexer.test/x.nzb",
        302,
        &[("location", "https://127.0.0.1:9/x.nzb")],
        "",
    );
    let error = client(&wire, "peer", "https://indexer.test/api")
        .fetch_nzb("https://cdn.indexer.test/x.nzb", priority)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            ProviderError::Redirect { status: 302, .. } | ProviderError::Invalid { .. }
        ),
        "{error:?}"
    );
    assert_eq!(wire.sent().len(), 1, "the private hop was never sent");

    // A public indexer literal makes the first URL public-only too: a
    // private enclosure is refused before the wire sees it.
    let wire = Arc::new(ScriptedWire::new());
    let indexer = client(&wire, "public", "https://8.8.8.8/api");
    let error = indexer
        .fetch_nzb("http://127.0.0.1:9/x.nzb", priority)
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Invalid { .. }), "{error:?}");
    assert!(wire.sent().is_empty(), "a private enclosure is never sent");

    // A hostname indexer learns it is public from an answer whose peer is
    // public: a private first URL is then refused before a grab is spent,
    // and the last grab is still there.
    let wire = Arc::new(ScriptedWire::new());
    wire.mark_peer_public("https://indexer.test/api");
    wire.answer("https://indexer.test/api", 200, &[], CAPS);
    wire.answer("https://cdn.indexer.test/x.nzb", 200, &[], NZB);
    let indexer = client(&wire, "learned", "https://indexer.test/api");
    indexer
        .caps(priority)
        .await
        .expect("the public answer that teaches the indexer");
    let error = indexer
        .fetch_nzb("http://127.0.0.1:9/x.nzb", priority)
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Invalid { .. }), "{error:?}");
    assert_eq!(wire.sent().len(), 1, "the private enclosure was never sent");
    let bytes = indexer
        .fetch_nzb("https://cdn.indexer.test/x.nzb", priority)
        .await
        .expect("the last grab is still there");
    assert_eq!(bytes, NZB.as_bytes());
    assert!(
        matches!(
            indexer
                .fetch_nzb("https://cdn.indexer.test/x.nzb", priority)
                .await,
            Err(ProviderError::RateLimited { .. })
        ),
        "the refused private enclosure spent no grab"
    );

    // A LAN indexer grabs from its own LAN address.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer("http://127.0.0.1:9/x.nzb", 200, &[], NZB);
    let bytes = client(&wire, "lan", "http://127.0.0.1:9/api")
        .fetch_nzb("http://127.0.0.1:9/x.nzb", priority)
        .await
        .expect("a LAN indexer's grab works");
    assert_eq!(bytes, NZB.as_bytes());
}

/// A foreign CDN's 500 neither rests the indexer nor marks it down: after
/// more failures than a failing provider would be rested for, its own next
/// call is answered at once and service health stays clear.
#[tokio::test(start_paused = true)]
async fn a_newznab_foreign_cdn_failure_does_not_rest_the_indexer() {
    use droppedneedle_providers::newznab::NewznabClient;

    const XML: &str = "<rss><channel></channel></rss>";
    const NZB: &str = "https://indexer.test/getnzb/1.nzb";
    const CDN: &str = "https://cdn.other.test/1.nzb";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(NZB, 302, &[("location", CDN)], "");
    wire.answer(CDN, 500, &[], "");
    wire.answer("https://indexer.test/api", 200, &[], XML);
    let providers = Providers::unpaced(wire.clone());
    let client: NewznabClient =
        providers
            .newznab
            .client("idx", "Indexer", "https://indexer.test/api", "KEY");

    // More than `FAILURE_RUN` consecutive failures: a provider that counted
    // them would rest the indexer and turn the next page call down.
    for round in 0..5 {
        let error = client
            .fetch_nzb(NZB, RequestPriority::BackgroundSync)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ProviderError::Server { status: 500, .. }),
            "round {round}: {error:?}"
        );
    }
    assert!(
        providers
            .health
            .current(std::time::Instant::now())
            .is_empty(),
        "a foreign target's failure is not the indexer's"
    );
    assert!(
        providers
            .limiter("newznab")
            .expect("the newznab row")
            .cooling_for()
            .is_zero(),
        "a foreign target's failure does not rest the row"
    );
    client
        .search("Radiohead", &[], 0, 100, RequestPriority::UserInitiated)
        .await
        .expect("the indexer answers at once, not rate limited");
    assert!(
        providers
            .health
            .current(std::time::Instant::now())
            .is_empty()
    );
}

/// Two workers racing for the last grab or API call spend it once: the
/// check and the spend happen under one lock.
#[tokio::test]
async fn a_newznab_grab_and_api_cap_spend_atomically_under_concurrency() {
    const NZB: &str = "https://indexer.test/getnzb/1.nzb";
    const EMPTY: &str = "<rss><channel></channel></rss>";
    let priority = RequestPriority::BackgroundSync;

    // The grab cap: 4 of 5, reported by caps; the racing searches report no
    // counts, so the spent grab stays counted.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://indexer.test/api",
        200,
        &[],
        r#"<rss xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>
<newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="4" grabMax="5"/>
</channel></rss>"#,
    );
    wire.answer("https://indexer.test/api", 200, &[], EMPTY);
    wire.answer(NZB, 200, &[], "<nzb></nzb>");
    let providers = Providers::unpaced(wire.clone());
    let client = providers
        .newznab
        .client("grab", "Indexer", "https://indexer.test/api", "KEY");
    client
        .caps(priority)
        .await
        .expect("the caps that report the grab counts");
    let (first, second) = tokio::join!(
        client.fetch_nzb(NZB, priority),
        client.fetch_nzb(NZB, priority)
    );
    let taken = [first.is_ok(), second.is_ok()]
        .iter()
        .filter(|ok| **ok)
        .count();
    assert_eq!(taken, 1, "only one worker takes the last grab");
    assert_eq!(wire.sent().len(), 2, "the caps and one grab were sent");

    // The API cap: 9 of 10.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://indexer.test/api",
        200,
        &[],
        r#"<rss xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>
<newznab:apilimits apiCurrent="9" apiMax="10" grabCurrent="1" grabMax="100"/>
</channel></rss>"#,
    );
    wire.answer("https://indexer.test/api", 200, &[], EMPTY);
    let providers = Providers::unpaced(wire.clone());
    let client = providers
        .newznab
        .client("api", "Indexer", "https://indexer.test/api", "KEY");
    client
        .caps(priority)
        .await
        .expect("the caps that report the api counts");
    let search = || client.search("Radiohead", &[], 0, 100, priority);
    let (first, second) = tokio::join!(search(), search());
    let taken = [first.is_ok(), second.is_ok()]
        .iter()
        .filter(|ok| **ok)
        .count();
    assert_eq!(taken, 1, "only one worker takes the last API call");
    assert_eq!(wire.sent().len(), 2, "the caps and one search were sent");
}

/// A saved Newznab indexer whose search fails shows on service health by
/// name, while another indexer's answer leaves it there, and its own next
/// answer clears it. A connection test of an unsaved indexer shows nothing.
#[tokio::test]
async fn a_failing_newznab_indexer_shows_on_service_health_until_it_answers() {
    const EMPTY: &str = "<rss><channel></channel></rss>";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer("https://down.test/api", 401, &[], "");
    wire.answer("https://down.test/api", 200, &[], EMPTY);
    wire.answer("https://up.test/api", 200, &[], EMPTY);
    wire.answer("https://unsaved.test/api", 401, &[], "");
    let providers = Providers::over_wire(
        wire.clone(),
        Arc::new(SystemClock),
        ProviderEndpoints::closed(),
    );
    let down = providers
        .newznab
        .client("down", "Down Indexer", "https://down.test/api", "KEY");
    let up = providers
        .newznab
        .client("up", "Up Indexer", "https://up.test/api", "KEY");
    let unsaved = providers
        .newznab
        .client("", "", "https://unsaved.test/api", "KEY");
    let priority = RequestPriority::BackgroundSync;
    let shown = || -> Vec<String> {
        providers
            .health
            .current(std::time::Instant::now())
            .into_iter()
            .map(|entry| format!("{} {}", entry.service, entry.message))
            .collect()
    };

    assert!(unsaved.caps(priority).await.is_err());
    assert!(shown().is_empty(), "an unsaved indexer: {:?}", shown());

    assert!(
        down.search("Radiohead", &[], 0, 100, priority)
            .await
            .is_err()
    );
    up.search("Radiohead", &[], 0, 100, priority)
        .await
        .expect("the other indexer answers");
    assert_eq!(
        shown(),
        ["newznab The Usenet indexer Down Indexer is failing - \
          Usenet searches may find less for now."]
    );

    down.search("Radiohead", &[], 0, 100, priority)
        .await
        .expect("the indexer answers again");
    assert!(shown().is_empty(), "healed: {:?}", shown());
}

/// A 204 (ListenBrainz still computing) and an answer of the wrong shape
/// store nothing through the cache, so the next read asks again; a good
/// answer is kept.
#[tokio::test]
async fn a_204_or_a_wrong_shape_stores_nothing() {
    use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
    use droppedneedle_providers::{CacheKey, Fetched, Policy, Source};

    const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let counts = format!("{}/1/popularity/artist", listenbrainz::DEFAULT_BASE_URL);
    for (name, scripted, kept) in [
        ("204", answer(204, &[], ""), false),
        ("wrong shape", answer(200, &[], r#"{"payload": 7}"#), false),
        (
            "recorded answer",
            answer(
                200,
                &[],
                include_str!("../fixtures/listenbrainz/popularity_artist_post.json"),
            ),
            true,
        ),
    ] {
        let wire = Arc::new(ScriptedWire::new());
        wire.on(Method::Post, &counts, scripted);
        let providers = providers_over(&wire);
        let key = CacheKey::new(Source::ListenBrainz, &["artist_counts", name]);
        let client = providers.listenbrainz.clone();
        let _ = providers
            .cache
            .get_or_fetch(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                RequestPriority::BackgroundSync,
                move |priority| async move {
                    let counts = client
                        .artist_popularity(
                            &[ARTIST.to_owned()],
                            &ListenBrainzCredentials::default(),
                            priority,
                        )
                        .await?;
                    let listeners: Vec<i64> = counts
                        .values()
                        .filter_map(|count| count.listeners)
                        .collect();
                    Ok::<_, ProviderError>(if listeners.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(listeners)
                    })
                },
            )
            .await;
        providers.cache.forget(&[]).await;
        let held = providers.cache.peek::<Vec<i64>>(&key).await;
        assert_eq!(held.is_some(), kept, "{name}: {held:?}");
    }
}

/// A Discogs read for a page on show is sent once, so a failing Discogs
/// never holds the page for a retry; a person's own read is tried again.
#[tokio::test(start_paused = true)]
async fn a_discogs_display_read_is_sent_once() {
    for (priority, sends) in [
        (RequestPriority::PrefetchVisible, 1),
        (RequestPriority::UserInitiated, 2),
    ] {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer("http://fake/discogs/releases/1", 500, &[], "{}");
        let providers = Providers::unpaced_at(
            wire.clone(),
            ProviderEndpoints {
                discogs: "http://fake/discogs".to_owned(),
                ..ProviderEndpoints::closed()
            },
        );
        let read = providers.discogs.get_release("1", 0.0, priority).await;
        assert!(
            matches!(read, Err(ProviderError::Server { status: 500, .. })),
            "{priority:?}: {read:?}"
        );
        assert_eq!(wire.sent().len(), sends, "{priority:?}");
    }
}

/// iTunes and Wikimedia refuse us, not one request, with a 403, so the
/// page's answer shows that source failing.
#[tokio::test]
async fn an_itunes_or_wikimedia_refusal_marks_the_page() {
    use droppedneedle_providers::{IntegrationStatus, scoped};

    let wire = Arc::new(ScriptedWire::new());
    wire.answer("http://fake/itunes/search", 403, &[], "{}");
    wire.answer("http://fake/en.wiki/w/api.php", 403, &[], "{}");
    let providers = Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            itunes: "http://fake/itunes/search".to_owned(),
            wikipedia: "http://fake/{lang}.wiki".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let priority = RequestPriority::UserInitiated;
    let (itunes, page) = scoped(providers.itunes.find_album("A", "B", "US", priority)).await;
    assert!(
        matches!(itunes, Err(ProviderError::Forbidden { .. })),
        "{itunes:?}"
    );
    assert_eq!(
        page.summary().get("itunes"),
        Some(&IntegrationStatus::Error)
    );
    let (wikipedia, page) = scoped(providers.wikidata.wikipedia_extract("X", "en", priority)).await;
    assert!(
        matches!(wikipedia, Err(ProviderError::Forbidden { .. })),
        "{wikipedia:?}"
    );
    assert_eq!(
        page.summary().get("wikidata"),
        Some(&IntegrationStatus::Error)
    );
}

/// `OidcClient` routes `https://` through `PeerPolicy::SafeLan` and plain
/// `http://` through `PeerPolicy::LanOnly`, refuses IMDS and plain-HTTP public
/// IP literals pre-connect, reaches local loopback cleanly, and refuses 302s.
#[tokio::test]
async fn oidc_client_enforces_peer_policies_and_refuses_redirects_and_imds() {
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_providers::{PeerPolicy, ReqwestWire};
    use serde_json::Value;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let wire = Arc::new(ScriptedWire::new());
    wire.answer("https://idp.test/discovery", 200, &[], r#"{"ok":true}"#);
    wire.answer(
        "http://127.0.0.1:9000/discovery",
        200,
        &[],
        r#"{"ok":true}"#,
    );
    wire.on(
        Method::Post,
        "https://idp.test/token",
        answer(200, &[], r#"{"ok":true}"#),
    );
    wire.on(
        Method::Post,
        "http://127.0.0.1:9000/token",
        answer(200, &[], r#"{"ok":true}"#),
    );
    let providers = Providers::unpaced(wire.clone());

    let _: Value = providers
        .oidc
        .get_json(
            "https://idp.test/discovery",
            None,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("https discovery");
    let _: Value = providers
        .oidc
        .get_json(
            "http://127.0.0.1:9000/discovery",
            None,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("http local discovery");
    let _: Value = providers
        .oidc
        .exchange(
            "https://idp.test/token",
            vec![("code".to_owned(), "1".to_owned())],
            RequestPriority::UserInitiated,
        )
        .await
        .expect("https token");
    let _: Value = providers
        .oidc
        .exchange(
            "http://127.0.0.1:9000/token",
            vec![("code".to_owned(), "1".to_owned())],
            RequestPriority::UserInitiated,
        )
        .await
        .expect("http local token");

    let sent = wire.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].peer_policy, PeerPolicy::SafeLan);
    assert_eq!(sent[1].peer_policy, PeerPolicy::LanOnly);
    assert_eq!(sent[2].peer_policy, PeerPolicy::SafeLan);
    assert_eq!(sent[3].peer_policy, PeerPolicy::LanOnly);

    // Real ReqwestWire: credentials, IMDS, and plain-http public literals refuse
    // fast pre-connect; loopback 200 succeeds; loopback 302 is refused on both
    // get_json and exchange without following.
    let http = HttpClientFactory::new().unwrap();
    let real = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints::closed(),
    );
    for refused in [
        "https://user:pass@idp.test/token",
        "http://169.254.169.254/latest/meta-data",
        "https://169.254.169.254/latest/meta-data",
        "http://100.100.100.200/latest",
        "https://[fd00:ec2::254]/latest",
        "http://[fe80::1]/oidc",
        "http://8.8.8.8/token",
        "http://198.51.100.1:1/.well-known/openid-configuration",
    ] {
        let outcome = tokio::time::timeout(
            Duration::from_millis(150),
            real.oidc
                .get_json::<Value>(refused, None, RequestPriority::UserInitiated),
        )
        .await
        .unwrap_or_else(|_| panic!("{refused}: must fail fast before opening a socket"));
        let err = outcome.expect_err("refused before connect");
        assert!(
            matches!(err, ProviderError::Invalid { .. }),
            "{refused}: {err:?}"
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        for reply in [
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}",
            "HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/latest\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            "HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/latest\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        ] {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(reply.as_bytes()).await;
        }
    });
    let ok: Value = real
        .oidc
        .get_json(
            &format!("http://{addr}/ok"),
            None,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("loopback ok");
    assert_eq!(ok["ok"], true);
    let get_redir = real
        .oidc
        .get_json::<Value>(
            &format!("http://{addr}/redir-get"),
            None,
            RequestPriority::UserInitiated,
        )
        .await
        .expect_err("get_json 302 refused");
    assert!(
        matches!(get_redir, ProviderError::Redirect { status: 302, .. }),
        "{get_redir:?}"
    );
    let post_redir = real
        .oidc
        .exchange::<Value>(
            &format!("http://{addr}/redir-post"),
            vec![("code".to_owned(), "1".to_owned())],
            RequestPriority::UserInitiated,
        )
        .await
        .expect_err("exchange 302 refused");
    assert!(
        matches!(post_redir, ProviderError::Redirect { status: 302, .. }),
        "{post_redir:?}"
    );
    srv.await.unwrap();
}
