//! Concerts end to end: a sweep against scripted Ticketmaster and Skiddle
//! fakes fills the feed, the routes narrow it to the user's city and fold a
//! gig both sources list into the MBID-grade row, the seen marker clears
//! the badge, a second sweep keeps first-seen times and deletes what
//! vanished upstream, a sweep while Ticketmaster's daily allowance is spent
//! fails the artist without touching its listings, and switching a source
//! off hides its gigs immediately while keeping its stored rows so
//! re-enabling restores them without refetching. JamBase spends only its
//! day's share of the monthly quota, its MBID-grade row wins over Skiddle's
//! copy of a gig, and an unreadable quota sits JamBase alone out.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension as _;

use axum::Router;
use axum::body::Body;
use axum::extract::Path as AxumPath;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse as _;
use axum::routing::get;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_catalog::concerts::{ConcertsEvents, ConcertsNew, ConcertsSetup};
use droppedneedle_kernel::clock::Clock as _;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::secret_sections::{EventsSettings, EventsSweepScope};
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, Secret};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_providers::{ProviderEndpoints, Providers, ReqwestWire};

use crate::common::ScratchDir;
use crate::common::auth::{test_principal, with_test_principal};

const MBID: &str = "AAAAAAAA-1111-2222-3333-444444444444";

fn day(offset: i64) -> String {
    (time::OffsetDateTime::now_utc().date() + time::Duration::days(offset)).to_string()
}

fn tm_event(id: &str, date: &str, venue: &str, city: &str, lat: &str, lon: &str) -> Value {
    json!({
        "id": id,
        "name": format!("The Band at {venue}"),
        "url": format!("https://tm.example/{id}"),
        "dates": {"start": {"localDate": date, "dateTime": format!("{date}T19:30:00Z")},
                  "status": {"code": "onsale"}},
        "_embedded": {"venues": [{
            "name": venue, "city": {"name": city}, "country": {"countryCode": "GB"},
            "location": {"latitude": lat, "longitude": lon}
        }]}
    })
}

/// Ticketmaster under `/tm`, Skiddle under `/sk`. `drop_o2` removes the
/// Liverpool gig from Ticketmaster for the second sweep; `spent` makes
/// Ticketmaster answer that the day's allowance is used up, resetting in
/// two minutes. `event_calls` counts what reached the events route.
fn fakes(
    attraction_calls: Arc<AtomicUsize>,
    drop_o2: Arc<AtomicBool>,
    spent: Arc<AtomicBool>,
    event_calls: Arc<AtomicUsize>,
) -> Router {
    Router::new()
        .route(
            "/tm/attractions.json",
            get(move || {
                attraction_calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    axum::Json(json!({"_embedded": {"attractions": [
                        {"id": "K-dj", "name": "The Band DJ Set"},
                        {"id": "K-real", "name": "The Band",
                         "externalLinks": {"musicbrainz": [{"id": MBID.to_lowercase()}]}}
                    ]}}))
                }
            }),
        )
        .route(
            "/tm/events.json",
            get(move || {
                event_calls.fetch_add(1, Ordering::SeqCst);
                if spent.load(Ordering::SeqCst) {
                    let reset_ms = (time::OffsetDateTime::now_utc().unix_timestamp() + 120) * 1000;
                    let answer = (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("rate-limit-reset", reset_ms.to_string())],
                        r#"{"fault": {"faultstring": "Rate limit quota violation. Quota limit exceeded. Identifier : tm-key", "detail": {"errorcode": "policies.ratelimit.QuotaViolation"}}}"#,
                    )
                        .into_response();
                    return std::future::ready(answer);
                }
                let mut events = vec![tm_event(
                    "tm-tokyo",
                    &day(20),
                    "Budokan",
                    "Tokyo",
                    "35.69",
                    "139.75",
                )];
                if !drop_o2.load(Ordering::SeqCst) {
                    events.push(tm_event(
                        "tm-o2",
                        &day(10),
                        "O2 Academy Liverpool",
                        "Liverpool",
                        "53.4001",
                        "-2.9801",
                    ));
                }
                // Past the one-year horizon: never stored.
                events.push(tm_event(
                    "tm-far",
                    &day(400),
                    "Olympia",
                    "Liverpool",
                    "53.40",
                    "-2.98",
                ));
                std::future::ready(
                    axum::Json(json!({"_embedded": {"events": events}, "page": {"totalPages": 1}}))
                        .into_response(),
                )
            }),
        )
        .route(
            "/sk/artists/",
            get(|| async {
                axum::Json(json!({"error": 0, "totalcount": 2, "results": [
                    {"id": "55", "name": "The Band"},
                    {"id": "56", "name": "The Bland"}
                ]}))
            }),
        )
        .route(
            "/sk/events/search/",
            get(|| async {
                axum::Json(json!({"error": 0, "totalcount": "2", "results": [
                    // Same gig as Ticketmaster's: stored, folded into
                    // Ticketmaster's MBID-grade row when listed.
                    {"id": "sk-o2", "eventname": "The Band", "date": day(10),
                     "cancelled": "0", "rescheduledDate": "", "ticketUrl": "",
                     "link": "https://sk.example/o2",
                     "venue": {"name": "O2 Academy Liverpool", "town": "Liverpool",
                               "country": "GB", "latitude": 53.4, "longitude": -2.98}},
                    // No coordinates: matches the city by name.
                    {"id": "sk-cavern", "eventname": "The Band (acoustic)", "date": day(5),
                     "cancelled": "1", "rescheduledDate": "", "ticketUrl": " ",
                     "link": "https://sk.example/cavern",
                     "venue": {"name": "The Cavern", "town": "liverpool", "country": "GB"}}
                ]}))
            }),
        )
}

/// JamBase under `/jb`: `remaining` is the quota's calls left, and below
/// zero the key is refused. `lookups` counts artist lookups.
fn jambase_fake(remaining: Arc<AtomicI64>, lookups: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route(
            "/jb/quota",
            get(move || {
                let left = remaining.load(Ordering::SeqCst);
                let period_end = time::OffsetDateTime::now_utc() + time::Duration::hours(12);
                let period_end = period_end
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                std::future::ready(if left < 0 {
                    StatusCode::UNAUTHORIZED.into_response()
                } else {
                    axum::Json(json!({"success": true, "remainingCalls": left,
                                      "periodEnd": period_end}))
                    .into_response()
                })
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move || {
                lookups.fetch_add(1, Ordering::SeqCst);
                async move {
                    axum::Json(json!({"success": true, "artist": {
                        "identifier": "jambase:1", "name": "The Band",
                        "events": [{
                            // Skiddle's Liverpool gig, matched by MBID here.
                            "@type": "Concert", "identifier": "jambase:o2",
                            "name": "The Band at O2 Academy Liverpool",
                            "startDate": format!("{}T19:30:00", day(10)),
                            "eventStatus": "scheduled",
                            "location": {"name": "O2 Academy Liverpool",
                                "address": {"addressLocality": "Liverpool",
                                            "addressCountry": {"identifier": "GB"}},
                                "geo": {"latitude": 53.4001, "longitude": -2.9801}},
                            "offers": [{"category": "ticketingLinkPrimary",
                                        "url": "https://tix.example/o2?aff=dn"}]
                        }]
                    }}))
                }
            }),
        )
}

#[derive(Default)]
struct Recorder(Mutex<Vec<(String, ConcertsNew)>>);

impl ConcertsEvents for Recorder {
    fn concerts_new(&self, user_id: &str, event: &ConcertsNew) {
        self.0
            .lock()
            .unwrap()
            .push((user_id.to_owned(), event.clone()));
    }
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn sweep_fills_feed_and_routes_narrow_it_to_saved_cities() {
    let scratch = ScratchDir::new("concerts");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = Arc::new(
        ConfigStore::scratch(&scratch, Crypto::from_key_bytes(&[7u8; 32]).unwrap()).unwrap(),
    );
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            ticketmaster_enabled: true,
            ticketmaster_api_key: Secret::new("tm-key"),
            skiddle_enabled: true,
            skiddle_api_key: Secret::new("sk-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    runtime
        .db()
        .write(Lane::Foreground, "seed follows", |tx| {
            for user in ["u1", "u2"] {
                tx.execute(
                    "INSERT INTO auth_users (id, display_name, created_at) VALUES (?1, ?1, 0)",
                    [user],
                )?;
                tx.execute(
                    "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
                     artist_name, followed_at, updated_at) VALUES (?1, ?2, ?3, 'The Band', 1, 1)",
                    [user, MBID, &MBID.to_lowercase()],
                )?;
            }
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();

    let attraction_calls = Arc::new(AtomicUsize::new(0));
    let drop_o2 = Arc::new(AtomicBool::new(false));
    let spent = Arc::new(AtomicBool::new(false));
    let event_calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake = fakes(
        Arc::clone(&attraction_calls),
        Arc::clone(&drop_o2),
        Arc::clone(&spent),
        Arc::clone(&event_calls),
    );
    let remaining = Arc::new(AtomicI64::new(20));
    let lookups = Arc::new(AtomicUsize::new(0));
    let fake = fake.merge(jambase_fake(Arc::clone(&remaining), Arc::clone(&lookups)));
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let recorder = Arc::new(Recorder::default());
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            ticketmaster: format!("{base}/tm"),
            skiddle: format!("{base}/sk"),
            jambase: format!("{base}/jb"),
            ..ProviderEndpoints::closed()
        },
    );
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        recorder.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let app = with_test_principal(
        droppedneedle_catalog::concerts::handlers::routes()
            .with_state(setup.service())
            .into_router(),
        test_principal("u1", Role::User, "s1", SessionKind::Standard),
    );
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();
    let sweep = setup.sweep().without_delay();

    // One check per source. Skiddle's copy of the Liverpool gig is not new:
    // Ticketmaster, swept first, already holds it.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (2, 3, 0)
    );
    let notified: Vec<(String, usize)> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(user, event)| (user.clone(), event.new_events))
        .collect();
    assert_eq!(
        notified,
        [
            ("u1".to_owned(), 2),
            ("u2".to_owned(), 2),
            ("u1".to_owned(), 1),
            ("u2".to_owned(), 1)
        ]
    );

    // No cities yet: nothing to show, nothing unseen.
    let (status, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["configured"], true);
    assert_eq!(body["total"], 0);

    let (status, body) = call(
        &app,
        "PUT",
        "/api/v3/following/concerts/cities",
        Some(json!({"items": [
            {"city_name": " Liverpool ", "latitude": 53.41, "longitude": -2.98, "country_code": "GB"},
            {"city_name": "", "latitude": 1.0, "longitude": 1.0}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"],
        json!([{"city_name": "Liverpool", "latitude": 53.41, "longitude": -2.98,
                "radius_km": 30.0, "country_code": "GB"}])
    );

    let (status, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(items[0]["source_event_id"], "sk-cavern");
    assert_eq!(items[0]["status"], "cancelled");
    assert_eq!(items[0]["distance_km"], Value::Null);
    assert_eq!(items[0]["ticket_url"], "https://sk.example/cavern");
    assert_eq!(items[0]["matched_city"], "Liverpool");
    assert_eq!(items[1]["source_event_id"], "tm-o2");
    assert_eq!(items[1]["source"], "ticketmaster");
    assert_eq!(items[1]["artist_mbid"], MBID);
    assert_eq!(items[1]["distance_km"], 1.1);

    let (_, body) = call(&app, "GET", "/api/v3/following/concerts/unseen-count", None).await;
    assert_eq!(body, json!({"count": 2}));
    let (_, body) = call(&app, "POST", "/api/v3/following/concerts/seen", None).await;
    assert_eq!(body, json!({"count": 0}));
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts/unseen-count", None).await;
    assert_eq!(body, json!({"count": 0}));

    // Second sweep: resolutions come from the cache and the vanished
    // Ticketmaster gig goes. Skiddle's copy of it now shows, but it was
    // stored, and seen, with the first sweep, so nothing is new.
    drop_o2.store(true, Ordering::SeqCst);
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((second.events_new, second.errors), (0, 0));
    assert_eq!(attraction_calls.load(Ordering::SeqCst), 1);
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    let ids: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["source_event_id"].as_str())
        .collect();
    assert_eq!(ids, ["sk-cavern", "sk-o2"]);
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts/unseen-count", None).await;
    assert_eq!(body, json!({"count": 0}));

    // Ticketmaster's daily allowance runs out, resetting in two minutes.
    // The sweep counts the artist as failed and keeps every listing it had;
    // the next sweep sends nothing while Ticketmaster rests.
    spent.store(true, Ordering::SeqCst);
    let asked = event_calls.load(Ordering::SeqCst);
    let (_, third) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((third.events_new, third.errors), (0, 1));
    assert_eq!(event_calls.load(Ordering::SeqCst), asked + 1);
    let (_, fourth) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(fourth.errors, 1);
    assert_eq!(event_calls.load(Ordering::SeqCst), asked + 1);
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    let kept: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["source_event_id"].as_str())
        .collect();
    assert_eq!(kept, ["sk-cavern", "sk-o2"]);

    // Skiddle switched off: its rows stay in SQLite, but list() and
    // unseen_count() hide them immediately while only active sources show.
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            ticketmaster_enabled: true,
            ticketmaster_api_key: Secret::new("tm-key"),
            skiddle_enabled: false,
            skiddle_api_key: Secret::new("sk-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    assert_eq!(
        body["total"], 0,
        "disabled Skiddle gigs must be hidden immediately: {body}"
    );
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts/unseen-count", None).await;
    assert_eq!(body, json!({"count": 0}));

    // Re-enabling Skiddle brings its kept rows back without another sweep.
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            ticketmaster_enabled: true,
            ticketmaster_api_key: Secret::new("tm-key"),
            skiddle_enabled: true,
            skiddle_api_key: Secret::new("sk-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    assert_eq!(
        body["total"], 2,
        "re-enabling Skiddle must restore its kept rows: {body}"
    );

    // JamBase alone (Skiddle off). A quota down to the reserve leaves no
    // budget, so nothing is looked up.
    let jambase_only = EventsSettings {
        enabled: true,
        jambase_enabled: true,
        jambase_api_key: Secret::new("jb-key"),
        ..EventsSettings::default()
    };
    config.save_secret_blocking(jambase_only.clone()).unwrap();
    let (_, sixth) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((sixth.artists_swept, sixth.errors), (0, 0));
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // One call past the reserve: one artist. Because Skiddle is off, its
    // hidden row does not suppress JamBase's new-gig count.
    remaining.store(21, Ordering::SeqCst);
    let (_, seventh) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (seventh.artists_swept, seventh.events_new, seventh.errors),
        (1, 1, 0)
    );
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    let items = body["items"].as_array().unwrap();
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(items[0]["source_event_id"], "jambase:o2");
    assert_eq!(items[0]["source"], "jambase");
    assert_eq!(items[0]["ticket_url"], "https://tix.example/o2?aff=dn");

    // The day's budget is spent: a sweep kicked again sends nothing.
    let (_, eighth) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(eighth.artists_swept, 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 1);

    // An unreadable quota sits JamBase out; Skiddle still sweeps and both
    // active sources show (JamBase's MBID-grade row winning over Skiddle's).
    remaining.store(-1, Ordering::SeqCst);
    config
        .save_secret_blocking(EventsSettings {
            skiddle_enabled: true,
            skiddle_api_key: Secret::new("sk-key"),
            ..jambase_only
        })
        .unwrap();
    let (_, ninth) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((ninth.artists_swept, ninth.errors), (1, 1));
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    let (_, body) = call(&app, "GET", "/api/v3/following/concerts", None).await;
    let items = body["items"].as_array().unwrap();
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(items[0]["source_event_id"], "sk-cavern");
    assert_eq!(items[1]["source_event_id"], "jambase:o2");

    // Bad input stays a 400 in the shared envelope.
    let (status, body) = call(
        &app,
        "GET",
        "/api/v3/following/concerts/city-search?q=x",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT");
}

#[tokio::test]
async fn city_search_caches_repeat_queries() {
    let scratch = ScratchDir::new("concerts-city-cache");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = Arc::new(
        ConfigStore::scratch(&scratch, Crypto::from_key_bytes(&[9u8; 32]).unwrap()).unwrap(),
    );
    let geo_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&geo_calls);
    let fake = Router::new().route(
        "/geo",
        get(move || {
            let calls_ref = Arc::clone(&calls_ref);
            async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({
                    "results": [{
                        "name": "London",
                        "latitude": 51.5072,
                        "longitude": -0.1276,
                        "country_code": "GB",
                        "country": "United Kingdom",
                        "admin1": "England"
                    }]
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            geocoding: format!("{base}/geo"),
            ..ProviderEndpoints::closed()
        },
    );
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let app = with_test_principal(
        droppedneedle_catalog::concerts::handlers::routes()
            .with_state(setup.service())
            .into_router(),
        test_principal("u1", Role::User, "s1", SessionKind::Standard),
    );

    let (status, first) = call(
        &app,
        "GET",
        "/api/v3/following/concerts/city-search?q=London",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, second) = call(
        &app,
        "GET",
        "/api/v3/following/concerts/city-search?q=london",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(first, second);
    assert_eq!(
        geo_calls.load(Ordering::SeqCst),
        1,
        "case-insensitive repeat city search must hit cache"
    );
}

/// Consecutive daily sweeps 24 hours apart must not black out Day 2 when
/// Day 1 stamped artists a couple of minutes after the daily poll slot.
#[tokio::test]
async fn daily_sweeps_24h_apart_do_not_black_out_next_day() {
    let scratch = ScratchDir::new("concerts-daily-window");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = Arc::new(
        ConfigStore::scratch(&scratch, Crypto::from_key_bytes(&[11u8; 32]).unwrap()).unwrap(),
    );
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            jambase_enabled: true,
            jambase_api_key: Secret::new("jb-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    runtime
        .db()
        .write(Lane::Foreground, "seed follow", |tx| {
            tx.execute(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'u1', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
                 artist_name, followed_at, updated_at) VALUES ('u1', ?1, ?2, 'The Band', 1, 1)",
                [MBID, &MBID.to_lowercase()],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();

    // Fixed UTC clock: Day 1 starts at 06:00, finishes stamping at 06:02.
    let day1_start = time::OffsetDateTime::parse(
        "2026-12-10T06:00:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let day1_start_ms = i64::try_from(day1_start.unix_timestamp_nanos() / 1_000_000).unwrap();
    let clock = Arc::new(ManualClock::at(day1_start_ms));
    let clock_for_fake = Arc::clone(&clock);
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookups_for_fake = Arc::clone(&lookups);
    let fake = Router::new()
        .route(
            "/jb/quota",
            get(move || {
                let now =
                    time::OffsetDateTime::from_unix_timestamp(clock_for_fake.now_unix()).unwrap();
                let period_end = (now + time::Duration::hours(12))
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                std::future::ready(axum::Json(json!({
                    "success": true,
                    "remainingCalls": 21,
                    "periodEnd": period_end
                })))
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move || {
                lookups_for_fake.fetch_add(1, Ordering::SeqCst);
                async {
                    axum::Json(json!({"success": true, "artist": {
                        "identifier": "jambase:1", "name": "The Band", "events": []
                    }}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            jambase: format!("{base}/jb"),
            ..ProviderEndpoints::closed()
        },
    );
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // Day 1: artist stamped at 06:02.
    clock.advance(120_000);
    let (_, day1) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(day1.artists_swept, 1);

    // Day 2: daily poll fires at 06:00 (23h 58m after Day 1's stamp).
    clock.set(day1_start_ms + 86_400_000);
    let (_, day2) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        day2.artists_swept, 1,
        "Day 2 daily sweep must not be blacked out by Day 1 finishing 2m after poll_time"
    );
    assert_eq!(lookups.load(Ordering::SeqCst), 2);
}

/// Overlapping sweep triggers (e.g. events-watcher + events-kick) must not
/// run concurrently and double-spend JamBase's soft-limit quota.
#[tokio::test]
async fn overlapping_sweeps_do_not_double_spend_quota() {
    let scratch = ScratchDir::new("concerts-overlap-lock");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = Arc::new(
        ConfigStore::scratch(&scratch, Crypto::from_key_bytes(&[12u8; 32]).unwrap()).unwrap(),
    );
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            jambase_enabled: true,
            jambase_api_key: Secret::new("jb-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    runtime
        .db()
        .write(Lane::Foreground, "seed follow", |tx| {
            tx.execute(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'u1', 0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
                 artist_name, followed_at, updated_at) VALUES ('u1', ?1, ?2, 'The Band', 1, 1)",
                [MBID, &MBID.to_lowercase()],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();

    let lookups = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let lookups_fake = Arc::clone(&lookups);
    let entered_fake = Arc::clone(&entered);
    let release_fake = Arc::clone(&release);
    let fake = Router::new()
        .route(
            "/jb/quota",
            get(|| async {
                let period_end = (time::OffsetDateTime::now_utc() + time::Duration::hours(12))
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                axum::Json(json!({
                    "success": true,
                    "remainingCalls": 21,
                    "periodEnd": period_end
                }))
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move || {
                let lookups = Arc::clone(&lookups_fake);
                let entered = Arc::clone(&entered_fake);
                let release = Arc::clone(&release_fake);
                async move {
                    if lookups.fetch_add(1, Ordering::SeqCst) == 0 {
                        entered.notify_one();
                        release.notified().await;
                    }
                    axum::Json(json!({"success": true, "artist": {
                        "identifier": "jambase:1", "name": "The Band", "events": []
                    }}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            jambase: format!("{base}/jb"),
            ..ProviderEndpoints::closed()
        },
    );
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let sweep1 = setup.sweep().without_delay();
    let sweep2 = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let stop1 = stop.clone();
    let first_task = tokio::spawn(async move { sweep1.run(None, &stop1).await.unwrap() });
    // Wait until the first sweep is in-flight inside JamBase lookup.
    entered.notified().await;

    // Trigger a second overlapping sweep while the first is still running.
    let (_, second) = sweep2.run(None, &stop).await.unwrap();
    release.notify_waiters();
    let (_, first) = first_task.await.unwrap();

    assert_eq!(first.artists_swept, 1);
    assert_eq!(
        second.artists_swept, 0,
        "overlapping sweep must skip instead of double-spending"
    );
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        1,
        "JamBase must only be called once across overlapping sweeps"
    );
}

/// In Library scope under a tight JamBase budget, followed artists are swept
/// ahead of never-checked unfollowed library artists; once followed artists
/// are fresh (< 7 days), remaining budget advances into unfollowed library
/// artists.
#[tokio::test]
async fn library_scope_prioritizes_followed_artists_over_unfollowed() {
    let scratch = ScratchDir::new("concerts-followed-first");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = Arc::new(
        ConfigStore::scratch(&scratch, Crypto::from_key_bytes(&[13u8; 32]).unwrap()).unwrap(),
    );
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            jambase_enabled: true,
            jambase_api_key: Secret::new("jb-key"),
            sweep_scope: EventsSweepScope::Library,
            ..EventsSettings::default()
        })
        .unwrap();

    // Unfollowed library artist sorts alphabetically BEFORE followed artist.
    let unfollowed_mbid = "00000000-0000-4000-8000-000000000001";
    let followed_mbid = "ffffffff-0000-4000-8000-000000000002";
    runtime
        .db()
        .write(Lane::Foreground, "seed library and follow", move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'u1', 0);
                 INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower,
                     artist_name, followed_at, updated_at)
                     VALUES ('u1', '{followed_mbid}', '{followed_mbid}', 'Followed Act', 1, 1);
                 INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                     VALUES ('la1', 'Unfollowed Act', 'unfollowed act', 'group', 1, 1);
                 INSERT INTO local_artist_external_identities (local_artist_id, provider,
                     provider_artist_id, decision_source, selected_at)
                     VALUES ('la1', 'musicbrainz', '{unfollowed_mbid}', 'manual', 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                     album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                     created_at, updated_at)
                     VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'Unfollowed Act', 'unfollowed act',
                     'la1', 'automatic', 1, 1);
                 INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role)
                     VALUES ('al1', 0, 'la1', 'main');
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                     path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                     album_title, album_title_folded, file_format, availability, ingest_source,
                     imported_at, membership_source)
                     VALUES ('t1', 'al1', 'r1', '/music/t1.flac', 't1.flac', 'h1', 1, 1, 's1',
                     'Track', 'track', 'Album', 'album', 'flac', 'indexed', 'scan', 1, 'automatic');"
            ))?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();

    let day1 = time::OffsetDateTime::parse(
        "2026-12-10T06:00:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let day1_ms = i64::try_from(day1.unix_timestamp_nanos() / 1_000_000).unwrap();
    let clock = Arc::new(ManualClock::at(day1_ms));
    let clock_fake = Arc::clone(&clock);
    let called: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let called_fake = Arc::clone(&called);
    let fake = Router::new()
        .route(
            "/jb/quota",
            get(move || {
                let now = time::OffsetDateTime::from_unix_timestamp(clock_fake.now_unix()).unwrap();
                let period_end = (now + time::Duration::hours(12))
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                // Budget = 1 artist per day (21 - 20 = 1).
                std::future::ready(axum::Json(json!({
                    "success": true,
                    "remainingCalls": 21,
                    "periodEnd": period_end
                })))
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let called = Arc::clone(&called_fake);
                async move {
                    called.lock().unwrap().push(id);
                    axum::Json(json!({"success": true, "artist": {
                        "identifier": "jambase:1", "name": "Act", "events": []
                    }}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            jambase: format!("{base}/jb"),
            ..ProviderEndpoints::closed()
        },
    );
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // Day 1 (budget 1): followed artist must go before unfollowed library artist.
    let (_, run1) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(run1.artists_swept, 1);
    assert_eq!(
        called.lock().unwrap().as_slice(),
        &[format!("musicbrainz:{followed_mbid}")],
        "followed artist must be swept before unfollowed library artist"
    );

    // Day 2 (budget 1, followed artist is fresh < 7d): advances into unfollowed library artist.
    clock.set(day1_ms + 86_400_000);
    let (_, run2) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(run2.artists_swept, 1);
    assert_eq!(
        called.lock().unwrap().as_slice(),
        &[
            format!("musicbrainz:{followed_mbid}"),
            format!("musicbrainz:{unfollowed_mbid}")
        ],
        "once followed artist is fresh, remaining budget must advance into unfollowed library artists"
    );
}

// ---------------------------------------------------------------------------
// JamBase fallback, billed-call budgeting and tombstones
// ---------------------------------------------------------------------------

const NOT_MBID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const QUIET_MBID: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const MERGED_MBID: &str = "cccccccc-0000-4000-8000-000000000003";
const DELETED_MBID: &str = "dddddddd-0000-4000-8000-000000000004";
const VETO_MBID: &str = "eeeeeeee-0000-4000-8000-000000000005";
const UPGRADE_MBID: &str = "ffffffff-0000-4000-8000-000000000006";
const STORED_MBID: &str = "12121212-0000-4000-8000-000000000007";
const OTHER_MBID: &str = "99999999-0000-4000-8000-000000000009";
const MERGED_ABSENT_MBID: &str = "34343434-0000-4000-8000-000000000008";
const MBID_PICK_MBID: &str = "56565656-0000-4000-8000-000000000010";
const DEAD_ID_MBID: &str = "78787878-0000-4000-8000-000000000011";

fn fixed_jambase_clock() -> (Arc<ManualClock>, i64) {
    let day = time::OffsetDateTime::parse(
        "2026-12-10T06:00:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let ms = i64::try_from(day.unix_timestamp_nanos() / 1_000_000).unwrap();
    (Arc::new(ManualClock::at(ms)), ms)
}

fn jambase_config(scratch: &ScratchDir, key_byte: u8) -> Arc<ConfigStore> {
    let config = Arc::new(
        ConfigStore::scratch(scratch, Crypto::from_key_bytes(&[key_byte; 32]).unwrap()).unwrap(),
    );
    config
        .save_secret_blocking(EventsSettings {
            enabled: true,
            jambase_enabled: true,
            jambase_api_key: Secret::new("jb-key"),
            ..EventsSettings::default()
        })
        .unwrap();
    config
}

async fn seed_jambase_follows(
    runtime: &droppedneedle_kernel::db::DbRuntime,
    artists: &[(&str, &str)],
) {
    let artists: Vec<(String, String)> = artists
        .iter()
        .map(|(mbid, name)| ((*mbid).to_owned(), (*name).to_owned()))
        .collect();
    runtime
        .db()
        .write(Lane::Foreground, "seed jambase follows", move |tx| {
            tx.execute(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'u1', 0)",
                [],
            )?;
            for (mbid, name) in &artists {
                tx.execute(
                    "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
                     artist_name, followed_at, updated_at) VALUES ('u1', ?1, ?2, ?3, 1, 1)",
                    [mbid.as_str(), mbid.as_str(), name.as_str()],
                )?;
            }
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();
}

fn jambase_quota_route(clock: Arc<ManualClock>, remaining: i64) -> Router {
    Router::new().route(
        "/jb/quota",
        get(move || {
            let clock = Arc::clone(&clock);
            async move {
                let now = time::OffsetDateTime::from_unix_timestamp(clock.now_unix()).unwrap();
                let period_end = (now + time::Duration::hours(12))
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap();
                axum::Json(json!({
                    "success": true,
                    "remainingCalls": remaining,
                    "periodEnd": period_end
                }))
            }
        }),
    )
}

async fn serve_fake(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

fn jambase_providers(base: &str) -> Providers {
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&http)),
        ProviderEndpoints {
            jambase: format!("{base}/jb"),
            ..ProviderEndpoints::closed()
        },
    )
}

async fn jambase_resolution(
    runtime: &droppedneedle_kernel::db::DbRuntime,
    artist_mbid_lower: &str,
) -> Option<(String, Vec<String>)> {
    let artist = artist_mbid_lower.to_owned();
    runtime
        .db()
        .read("test jambase resolution", move |conn| {
            let basis: Option<String> = conn
                .query_row(
                    "SELECT match_basis FROM catalog_artist_event_resolutions \
                     WHERE source = 'jambase' AND artist_mbid_lower = ?1",
                    [&artist],
                    |row| row.get(0),
                )
                .optional()
                .map_err(DbError::from)?;
            let Some(basis) = basis else {
                return Ok::<_, DbError>(None);
            };
            let ids = conn
                .prepare(
                    "SELECT source_artist_id FROM catalog_artist_event_source_ids \
                     WHERE source = 'jambase' AND artist_mbid_lower = ?1 ORDER BY source_artist_id",
                )
                .map_err(DbError::from)?
                .query_map([&artist], |row| row.get::<_, String>(0))
                .map_err(DbError::from)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)?;
            Ok::<_, DbError>(Some((basis, ids)))
        })
        .await
        .unwrap()
}

async fn jambase_feed_rows(
    runtime: &droppedneedle_kernel::db::DbRuntime,
    artist_mbid_lower: &str,
) -> Vec<(String, String)> {
    let artist = artist_mbid_lower.to_owned();
    runtime
        .db()
        .read("test jambase feed rows", move |conn| {
            let rows = conn
                .prepare(
                    "SELECT source_event_id, match_confidence FROM catalog_live_event_feed \
                     WHERE source = 'jambase' AND artist_mbid_lower = ?1 \
                     ORDER BY source_event_id",
                )
                .map_err(DbError::from)?
                .query_map([&artist], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(DbError::from)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)?;
            Ok::<_, DbError>(rows)
        })
        .await
        .unwrap()
}

async fn jambase_check_row(
    runtime: &droppedneedle_kernel::db::DbRuntime,
    artist_mbid_lower: &str,
) -> Option<(i64, Option<String>)> {
    let artist = artist_mbid_lower.to_owned();
    runtime
        .db()
        .read("test jambase check row", move |conn| {
            conn.query_row(
                "SELECT last_checked_at, last_status FROM catalog_artist_event_checks \
                 WHERE source = 'jambase' AND artist_mbid_lower = ?1",
                [&artist],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
        .unwrap()
}

fn jambase_event(identifier: &str, name: &str) -> Value {
    json!({
        "@type": "Concert",
        "identifier": identifier,
        "name": name,
        "startDate": "2027-01-05T20:00:00",
        "eventStatus": "scheduled",
        "location": {
            "name": "The Venue",
            "address": {
                "addressLocality": "Denver",
                "addressCountry": {"identifier": "US"}
            }
        }
    })
}

#[tokio::test]
async fn jambase_missing_mbid_falls_back_to_cached_name_search() {
    let scratch = ScratchDir::new("concerts-jb-fallback");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 14);
    seed_jambase_follows(&runtime, &[(NOT_MBID, "$NOT"), (QUIET_MBID, "Quiet Act")]).await;
    let (clock, day1_ms) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        searches.lock().unwrap().push(name.clone());
                        let artists = if name.contains("$NOT") {
                            json!([
                                {"identifier": "jambase:999", "name": "Not", "x-numUpcomingEvents": 5},
                                {"identifier": "jambase:501", "name": "$NOT", "x-numUpcomingEvents": 1}
                            ])
                        } else if name == "Quiet Act" {
                            json!([
                                {"identifier": "jambase:502", "name": "Quiet Act",
                                 "x-numUpcomingEvents": 0}
                            ])
                        } else {
                            json!([])
                        };
                        axum::Json(json!({"success": true, "artists": artists}))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    let artist = match id.as_str() {
                        "jambase:501" => json!({
                            "identifier": "jambase:501",
                            "name": "$NOT",
                            "x-numUpcomingEvents": 1,
                            "events": [jambase_event("jambase:not-1", "$NOT Live")]
                        }),
                        "jambase:502" => json!({
                            "identifier": "jambase:502",
                            "name": "Quiet Act",
                            "x-numUpcomingEvents": 0,
                            "events": []
                        }),
                        _ => {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({
                                    "success": false,
                                    "errors": [{"code": "identifier_invalid"}]
                                })),
                            )
                                .into_response();
                        }
                    };
                    axum::Json(json!({"success": true, "artist": artist})).into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // Cold resolve: both MBID probes miss (free), name search resolves each,
    // and the upcoming-events-zero act skips the events call.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (2, 1, 0)
    );
    assert_eq!(searches.lock().unwrap().len(), 2);
    let mbid_not = format!("musicbrainz:{NOT_MBID}");
    let mbid_quiet = format!("musicbrainz:{QUIET_MBID}");
    {
        let looked = lookups.lock().unwrap();
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_not).count(),
            1
        );
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_quiet).count(),
            1
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:501")
                .count(),
            1
        );
        assert!(
            !looked.iter().any(|id| id == "jambase:502"),
            "x-numUpcomingEvents == 0 must skip the events call: {looked:?}"
        );
    }
    assert_eq!(
        jambase_resolution(&runtime, NOT_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:501".to_owned()]))
    );
    assert_eq!(
        jambase_resolution(&runtime, QUIET_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:502".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, NOT_MBID).await,
        vec![("jambase:not-1".to_owned(), "name".to_owned())]
    );

    // Steady state within the TTL: one cached-ID call per artist, no search.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (2, 0, 0)
    );
    assert_eq!(
        searches.lock().unwrap().len(),
        2,
        "steady state must not search again"
    );
    {
        let looked = lookups.lock().unwrap();
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_not).count(),
            1
        );
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_quiet).count(),
            1
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:501")
                .count(),
            2
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:502")
                .count(),
            1
        );
    }

    // After the 7-day TTL, renewal re-probes the MBID (free 400) and reuses
    // the cached JamBase id with no extra search call.
    clock.set(day1_ms + 8 * 86_400_000);
    let (_, renewed) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (renewed.artists_swept, renewed.events_new, renewed.errors),
        (2, 0, 0)
    );
    assert_eq!(
        searches.lock().unwrap().len(),
        2,
        "expired ExactName renewal must not search again"
    );
    {
        let looked = lookups.lock().unwrap();
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_not).count(),
            2
        );
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_quiet).count(),
            2
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:501")
                .count(),
            3
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:502")
                .count(),
            2
        );
    }

    // Follow-up sweep inside the renewed TTL: the cached ExactName id is
    // called directly with zero extra musicbrainz lookups.
    let (_, steady) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (steady.artists_swept, steady.events_new, steady.errors),
        (2, 0, 0)
    );
    assert_eq!(searches.lock().unwrap().len(), 2);
    {
        let looked = lookups.lock().unwrap();
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_not).count(),
            2,
            "renewed TTL must not re-probe the MBID"
        );
        assert_eq!(
            looked.iter().filter(|id| id.as_str() == mbid_quiet).count(),
            2
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:501")
                .count(),
            4
        );
        assert_eq!(
            looked
                .iter()
                .filter(|id| id.as_str() == "jambase:502")
                .count(),
            3
        );
    }
}

#[tokio::test]
async fn jambase_calls_left_one_caches_id_and_stops_before_events_call() {
    let scratch = ScratchDir::new("concerts-jb-budget-one");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 15);
    seed_jambase_follows(&runtime, &[(NOT_MBID, "$NOT")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let fake = jambase_quota_route(Arc::clone(&clock), 21)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        searches.lock().unwrap().push(name);
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:501",
                                "name": "$NOT",
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    axum::Json(json!({
                        "success": true,
                        "artist": {
                            "identifier": "jambase:501",
                            "name": "$NOT",
                            "x-numUpcomingEvents": 1,
                            "events": [jambase_event("jambase:not-1", "$NOT Live")]
                        }
                    }))
                    .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // One billed call left: the free MBID miss allows the search, which
    // caches the JamBase id; the events call is not made and no cursor or
    // feed row is stamped.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (0, 0, 0)
    );
    assert_eq!(searches.lock().unwrap().len(), 1);
    assert_eq!(
        lookups.lock().unwrap().as_slice(),
        &[format!("musicbrainz:{NOT_MBID}")]
    );
    assert_eq!(
        jambase_resolution(&runtime, NOT_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:501".to_owned()]))
    );
    assert_eq!(jambase_feed_rows(&runtime, NOT_MBID).await, Vec::new());
    assert_eq!(jambase_check_row(&runtime, NOT_MBID).await, None);

    // A fresh setup on the same DB seeds the one billed call from SQLite and
    // spends nothing more.
    let restarted = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let restarted_sweep = restarted.sweep().without_delay();
    let (_, second) = restarted_sweep.run(None, &stop).await.unwrap();
    assert_eq!(second.artists_swept, 0);
    assert_eq!(searches.lock().unwrap().len(), 1);
    assert_eq!(
        lookups.lock().unwrap().as_slice(),
        &[format!("musicbrainz:{NOT_MBID}")]
    );
}

#[tokio::test]
async fn jambase_restart_seeds_billed_calls_without_extra_spend() {
    let scratch = ScratchDir::new("concerts-jb-restart");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 16);
    seed_jambase_follows(&runtime, &[(NOT_MBID, "$NOT")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let fake = jambase_quota_route(Arc::clone(&clock), 22)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        searches.lock().unwrap().push(name);
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:501",
                                "name": "$NOT",
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    axum::Json(json!({
                        "success": true,
                        "artist": {
                            "identifier": "jambase:501",
                            "name": "$NOT",
                            "x-numUpcomingEvents": 1,
                            "events": [jambase_event("jambase:not-1", "$NOT Live")]
                        }
                    }))
                    .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // Two billed calls (search plus events) consume the two-call day.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(searches.lock().unwrap().len(), 1);
    assert_eq!(lookups.lock().unwrap().len(), 2);

    // A fresh setup seeds two billed calls from the ExactName resolution and
    // ok check both stamped in the window, so it spends nothing more.
    let restarted = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let restarted_sweep = restarted.sweep().without_delay();
    let (_, second) = restarted_sweep.run(None, &stop).await.unwrap();
    assert_eq!(second.artists_swept, 0);
    assert_eq!(searches.lock().unwrap().len(), 1);
    assert_eq!(lookups.lock().unwrap().len(), 2);
    assert_eq!(
        jambase_feed_rows(&runtime, NOT_MBID).await,
        vec![("jambase:not-1".to_owned(), "name".to_owned())]
    );
}

#[tokio::test]
async fn jambase_decode_error_still_charges_a_billed_call() {
    let scratch = ScratchDir::new("concerts-jb-decode-billed");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 17);
    let second_mbid = "bbbbbbbb-0000-4000-8000-000000000009";
    seed_jambase_follows(&runtime, &[(NOT_MBID, "$NOT"), (second_mbid, "Second Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let lookups_fake = Arc::clone(&lookups);
    let fake = jambase_quota_route(Arc::clone(&clock), 21).route(
        "/jb/artists/id/{id}",
        get(move |AxumPath(id): AxumPath<String>| {
            let lookups = Arc::clone(&lookups_fake);
            async move {
                lookups.lock().unwrap().push(id.clone());
                if id.starts_with("musicbrainz:") {
                    return axum::Json(json!({
                        "success": true,
                        "artist": {"name": "Missing Identity"}
                    }))
                    .into_response();
                }
                axum::Json(json!({
                    "success": true,
                    "artist": {"identifier": "jambase:501", "name": "Second Act", "events": []}
                }))
                .into_response()
            }
        }),
    );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // A 2xx answer that does not decode still charges the one-call day, so
    // the next artist is not called.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(first.errors, 1);
    assert_eq!(first.artists_swept, 1);
    assert_eq!(
        lookups.lock().unwrap().as_slice(),
        &[format!("musicbrainz:{NOT_MBID}")]
    );
    assert_eq!(
        jambase_check_row(&runtime, NOT_MBID).await.map(|row| row.1),
        Some(Some("error".to_owned()))
    );

    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(second.artists_swept, 0);
    assert_eq!(
        lookups.lock().unwrap().as_slice(),
        &[format!("musicbrainz:{NOT_MBID}")]
    );
}

#[tokio::test]
async fn jambase_merged_artist_follows_one_hop_and_rejects_a_chain() {
    let scratch = ScratchDir::new("concerts-jb-merged");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 18);
    seed_jambase_follows(&runtime, &[(MERGED_MBID, "Merged Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let mbid_calls = Arc::new(AtomicUsize::new(0));
    let merged_into_chain = Arc::new(AtomicBool::new(false));
    let target_calls = Arc::new(AtomicUsize::new(0));
    let chain_target_calls = Arc::new(AtomicUsize::new(0));
    let mbid_calls_fake = Arc::clone(&mbid_calls);
    let chain_fake = Arc::clone(&merged_into_chain);
    let target_calls_fake = Arc::clone(&target_calls);
    let chain_target_calls_fake = Arc::clone(&chain_target_calls);
    let fake = jambase_quota_route(Arc::clone(&clock), 25).route(
        "/jb/artists/id/{id}",
        get(move |AxumPath(id): AxumPath<String>| {
            let mbid_calls = Arc::clone(&mbid_calls_fake);
            let chain = Arc::clone(&chain_fake);
            let target_calls = Arc::clone(&target_calls_fake);
            let chain_target_calls = Arc::clone(&chain_target_calls_fake);
            async move {
                if id.starts_with("musicbrainz:") {
                    let call = mbid_calls.fetch_add(1, Ordering::SeqCst);
                    let artist = if call == 0 {
                        json!({
                            "identifier": "jambase:501",
                            "name": "Merged Act",
                            "x-numUpcomingEvents": 1,
                            "events": [jambase_event("jambase:merged-1", "Merged Act Live")]
                        })
                    } else {
                        json!({
                            "identifier": "jambase:501",
                            "name": "Merged Act",
                            "deletionStatus": "merged",
                            "mergedInto": "jambase:502",
                            "events": []
                        })
                    };
                    return axum::Json(json!({"success": true, "artist": artist})).into_response();
                }
                match id.as_str() {
                    "jambase:502" => {
                        target_calls.fetch_add(1, Ordering::SeqCst);
                        let artist = if chain.load(Ordering::SeqCst) {
                            json!({
                                "identifier": "jambase:502",
                                "name": "Merged Act",
                                "deletionStatus": "merged",
                                "mergedInto": "jambase:503",
                                "events": []
                            })
                        } else {
                            json!({
                                "identifier": "jambase:502",
                                "name": "Merged Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:merged-2", "Merged Act Live")]
                            })
                        };
                        axum::Json(json!({"success": true, "artist": artist})).into_response()
                    }
                    "jambase:503" => {
                        chain_target_calls.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "success": true,
                            "artist": {
                                "identifier": "jambase:503",
                                "name": "Merged Act",
                                "deletionStatus": "merged",
                                "mergedInto": "jambase:504",
                                "events": []
                            }
                        }))
                        .into_response()
                    }
                    _ => (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response(),
                }
            }
        }),
    );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_MBID).await,
        vec![("jambase:merged-1".to_owned(), "mbid".to_owned())]
    );

    // The MBID answer becomes a merged tombstone: persist the target id,
    // follow one hop, and map the target's events by name.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, MERGED_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:502".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_MBID).await,
        vec![("jambase:merged-2".to_owned(), "name".to_owned())]
    );
    assert_eq!(target_calls.load(Ordering::SeqCst), 1);

    // A second tombstone on the followed hop is an error that keeps the
    // stored rows intact.
    merged_into_chain.store(true, Ordering::SeqCst);
    let (_, third) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((third.events_new, third.errors), (0, 1));
    assert_eq!(target_calls.load(Ordering::SeqCst), 2);
    assert_eq!(chain_target_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_MBID).await,
        vec![("jambase:merged-2".to_owned(), "name".to_owned())]
    );
    assert_eq!(
        jambase_check_row(&runtime, MERGED_MBID)
            .await
            .map(|row| row.1),
        Some(Some("error".to_owned()))
    );
}

#[tokio::test]
async fn jambase_deleted_artist_invalidates_resolution_and_rows() {
    let scratch = ScratchDir::new("concerts-jb-deleted");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 19);
    seed_jambase_follows(&runtime, &[(DELETED_MBID, "Deleted Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches = Arc::new(AtomicUsize::new(0));
    let artist_calls = Arc::new(AtomicUsize::new(0));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let artist_calls_fake = Arc::clone(&artist_calls);
    let fake = jambase_quota_route(Arc::clone(&clock), 25)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        let call = searches.fetch_add(1, Ordering::SeqCst);
                        let artists = if call == 0 && name == "Deleted Act" {
                            json!([{
                                "identifier": "jambase:601",
                                "name": "Deleted Act",
                                "x-numUpcomingEvents": 1
                            }])
                        } else {
                            json!([])
                        };
                        axum::Json(json!({"success": true, "artists": artists}))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                let artist_calls = Arc::clone(&artist_calls_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:601" {
                        let call = artist_calls.fetch_add(1, Ordering::SeqCst);
                        let artist = if call == 0 {
                            json!({
                                "identifier": "jambase:601",
                                "name": "Deleted Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:deleted-1", "Deleted Act Live")]
                            })
                        } else {
                            json!({
                                "identifier": "jambase:601",
                                "name": "Deleted Act",
                                "deletionStatus": "deleted",
                                "events": []
                            })
                        };
                        return axum::Json(json!({"success": true, "artist": artist}))
                            .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, DELETED_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:601".to_owned()]))
    );

    // The cached id answers deleted: delete the resolution, re-probe once
    // (free MBID miss, then empty search -> None), and clear its rows.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 0, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, DELETED_MBID).await,
        Some(("none".to_owned(), Vec::new()))
    );
    assert_eq!(jambase_feed_rows(&runtime, DELETED_MBID).await, Vec::new());
    assert_eq!(searches.load(Ordering::SeqCst), 2);
    assert_eq!(artist_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        lookups
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.starts_with("musicbrainz:"))
            .count(),
        2
    );
}

#[tokio::test]
async fn jambase_exact_name_conflicting_mbid_vetoes_and_clears_rows() {
    let scratch = ScratchDir::new("concerts-jb-veto");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 20);
    seed_jambase_follows(&runtime, &[(VETO_MBID, "Veto Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches = Arc::new(AtomicUsize::new(0));
    let artist_calls = Arc::new(AtomicUsize::new(0));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let artist_calls_fake = Arc::clone(&artist_calls);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        assert_eq!(name, "Veto Act");
                        searches.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:701",
                                "name": "Veto Act",
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                let artist_calls = Arc::clone(&artist_calls_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:701" {
                        let call = artist_calls.fetch_add(1, Ordering::SeqCst);
                        let artist = if call == 0 {
                            json!({
                                "identifier": "jambase:701",
                                "name": "Veto Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:veto-1", "Veto Act Live")]
                            })
                        } else {
                            json!({
                                "identifier": "jambase:701",
                                "name": "Veto Act",
                                "sameAs": [{
                                    "identifier": "musicbrainz",
                                    "url": format!(
                                        "https://musicbrainz.org/artist/{OTHER_MBID}"
                                    )
                                }],
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:veto-1", "Veto Act Live")]
                            })
                        };
                        return axum::Json(json!({"success": true, "artist": artist}))
                            .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, VETO_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:701".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, VETO_MBID).await,
        vec![("jambase:veto-1".to_owned(), "name".to_owned())]
    );

    // The cached ExactName artist now carries a conflicting MBID: veto it,
    // cache None, and clear its stored JamBase rows.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 0, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, VETO_MBID).await,
        Some(("none".to_owned(), Vec::new()))
    );
    assert_eq!(jambase_feed_rows(&runtime, VETO_MBID).await, Vec::new());

    // The fresh None resolution costs zero HTTP calls on the next sweep.
    let lookups_before = lookups.lock().unwrap().len();
    let searches_before = searches.load(Ordering::SeqCst);
    let (_, third) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (third.artists_swept, third.events_new, third.errors),
        (1, 0, 0)
    );
    assert_eq!(lookups.lock().unwrap().len(), lookups_before);
    assert_eq!(searches.load(Ordering::SeqCst), searches_before);
}

#[tokio::test]
async fn jambase_exact_name_matching_mbid_upgrades_to_mbid() {
    let scratch = ScratchDir::new("concerts-jb-upgrade");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 21);
    seed_jambase_follows(&runtime, &[(UPGRADE_MBID, "Upgrade Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let artist_calls = Arc::new(AtomicUsize::new(0));
    let artist_calls_fake = Arc::clone(&artist_calls);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(|| async {
                axum::Json(json!({
                    "success": true,
                    "artists": [{
                        "identifier": "jambase:702",
                        "name": "Upgrade Act",
                        "x-numUpcomingEvents": 1
                    }]
                }))
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let artist_calls = Arc::clone(&artist_calls_fake);
                async move {
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:702" {
                        let call = artist_calls.fetch_add(1, Ordering::SeqCst);
                        let artist = if call == 0 {
                            json!({
                                "identifier": "jambase:702",
                                "name": "Upgrade Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:upgrade-1", "Upgrade Act Live")]
                            })
                        } else {
                            json!({
                                "identifier": "jambase:702",
                                "name": "Upgrade Act",
                                "sameAs": [{
                                    "identifier": "musicbrainz",
                                    "url": format!("https://musicbrainz.org/artist/{UPGRADE_MBID}")
                                }],
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:upgrade-1", "Upgrade Act Live")]
                            })
                        };
                        return axum::Json(json!({"success": true, "artist": artist}))
                            .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, UPGRADE_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:702".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, UPGRADE_MBID).await,
        vec![("jambase:upgrade-1".to_owned(), "name".to_owned())]
    );

    // The cached ExactName artist now carries our MBID: upgrade the
    // resolution and re-map its rows with MBID confidence.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 0, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, UPGRADE_MBID).await,
        Some(("mbid".to_owned(), vec![UPGRADE_MBID.to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, UPGRADE_MBID).await,
        vec![("jambase:upgrade-1".to_owned(), "mbid".to_owned())]
    );
}

#[tokio::test]
async fn jambase_upcoming_events_zero_with_stored_rows_confirms_with_events_call() {
    let scratch = ScratchDir::new("concerts-jb-zero-stored");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 22);
    seed_jambase_follows(&runtime, &[(STORED_MBID, "Stored Act")]).await;
    runtime
        .db()
        .write(Lane::Foreground, "seed stored jambase row", move |tx| {
            tx.execute(
                "INSERT INTO catalog_live_event_feed (source, source_event_id, artist_mbid_lower, \
                 artist_name, event_name, local_date, status, match_confidence, discovered_at, \
                 updated_at) VALUES ('jambase', 'jambase:old', ?1, 'Stored Act', 'Old Show', \
                 '2027-01-05', 'scheduled', 'name', 1, 1)",
                [STORED_MBID],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let lookups_fake = Arc::clone(&lookups);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(|| async {
                axum::Json(json!({
                    "success": true,
                    "artists": [{
                        "identifier": "jambase:703",
                        "name": "Stored Act",
                        "x-numUpcomingEvents": 0
                    }]
                }))
            }),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:703" {
                        return axum::Json(json!({
                            "success": true,
                            "artist": {
                                "identifier": "jambase:703",
                                "name": "Stored Act",
                                "x-numUpcomingEvents": 0,
                                "events": []
                            }
                        }))
                        .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 0, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, STORED_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:703".to_owned()]))
    );
    assert!(
        lookups.lock().unwrap().iter().any(|id| id == "jambase:703"),
        "existing JamBase rows must still confirm upcoming-events-zero with the artist call"
    );
    assert_eq!(jambase_feed_rows(&runtime, STORED_MBID).await, Vec::new());
}

#[tokio::test]
async fn jambase_merged_target_absent_leaves_resolution_retryable() {
    let scratch = ScratchDir::new("concerts-jb-merged-absent");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 23);
    seed_jambase_follows(&runtime, &[(MERGED_ABSENT_MBID, "Retry Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let mbid_calls = Arc::new(AtomicUsize::new(0));
    let search_calls = Arc::new(AtomicUsize::new(0));
    let mbid_calls_fake = Arc::clone(&mbid_calls);
    let search_calls_fake = Arc::clone(&search_calls);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let search_calls = Arc::clone(&search_calls_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        let call = search_calls.fetch_add(1, Ordering::SeqCst);
                        if call == 0 {
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                axum::Json(json!({"success": false})),
                            )
                                .into_response();
                        }
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:803",
                                "name": name,
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                        .into_response()
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let mbid_calls = Arc::clone(&mbid_calls_fake);
                async move {
                    if id.starts_with("musicbrainz:") {
                        let call = mbid_calls.fetch_add(1, Ordering::SeqCst);
                        if call == 0 {
                            return axum::Json(json!({
                                "success": true,
                                "artist": {
                                    "identifier": "jambase:801",
                                    "name": "Retry Act",
                                    "x-numUpcomingEvents": 1,
                                    "events": [jambase_event("jambase:retry-1", "Retry Act Live")]
                                }
                            }))
                            .into_response();
                        }
                        if call == 1 {
                            return axum::Json(json!({
                                "success": true,
                                "artist": {
                                    "identifier": "jambase:801",
                                    "name": "Retry Act",
                                    "deletionStatus": "merged",
                                    "mergedInto": "jambase:802",
                                    "events": []
                                }
                            }))
                            .into_response();
                        }
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:803" {
                        return axum::Json(json!({
                            "success": true,
                            "artist": {
                                "identifier": "jambase:803",
                                "name": "Retry Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:retry-2", "Retry Act Live")]
                            }
                        }))
                        .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_ABSENT_MBID).await,
        vec![("jambase:retry-1".to_owned(), "mbid".to_owned())]
    );

    // The merged target returns 400 and the fallback name search is
    // transiently unavailable: the resolution is deleted, not poisoned as
    // None, so the next sweep retries and succeeds.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!((second.events_new, second.errors), (0, 1));
    assert_eq!(jambase_resolution(&runtime, MERGED_ABSENT_MBID).await, None);
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_ABSENT_MBID).await,
        vec![("jambase:retry-1".to_owned(), "mbid".to_owned())]
    );

    let (_, third) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (third.artists_swept, third.events_new, third.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, MERGED_ABSENT_MBID).await,
        Some(("exact_name".to_owned(), vec!["jambase:803".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, MERGED_ABSENT_MBID).await,
        vec![("jambase:retry-2".to_owned(), "name".to_owned())]
    );
}

#[tokio::test]
async fn jambase_name_search_mbid_match_reuses_jambase_id() {
    let scratch = ScratchDir::new("concerts-jb-mbid-pick");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 24);
    seed_jambase_follows(&runtime, &[(MBID_PICK_MBID, "Mbid Pick Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches = Arc::new(AtomicUsize::new(0));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        searches.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:704",
                                "name": name,
                                "sameAs": [{
                                    "identifier": "musicbrainz",
                                    "url": format!(
                                        "https://musicbrainz.org/artist/{MBID_PICK_MBID}"
                                    )
                                }],
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    if id.starts_with("musicbrainz:") {
                        return (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({
                                "success": false,
                                "errors": [{"code": "identifier_invalid"}]
                            })),
                        )
                            .into_response();
                    }
                    if id == "jambase:704" {
                        return axum::Json(json!({
                            "success": true,
                            "artist": {
                                "identifier": "jambase:704",
                                "name": "Mbid Pick Act",
                                "x-numUpcomingEvents": 1,
                                "events": [jambase_event("jambase:pick-1", "Mbid Pick Act Live")]
                            }
                        }))
                        .into_response();
                    }
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 1, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, MBID_PICK_MBID).await,
        Some(("mbid".to_owned(), vec!["jambase:704".to_owned()]))
    );
    assert_eq!(
        jambase_feed_rows(&runtime, MBID_PICK_MBID).await,
        vec![("jambase:pick-1".to_owned(), "mbid".to_owned())]
    );
    let mbid_lookup = format!("musicbrainz:{MBID_PICK_MBID}");
    assert_eq!(
        lookups
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.as_str() == mbid_lookup)
            .count(),
        1
    );
    assert_eq!(
        lookups
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.as_str() == "jambase:704")
            .count(),
        1
    );

    // Fresh Mbid now calls the cached jambase id directly, never the
    // 400-ing musicbrainz endpoint or a new search.
    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 0, 0)
    );
    let looked = lookups.lock().unwrap();
    assert_eq!(
        looked
            .iter()
            .filter(|id| id.as_str() == mbid_lookup)
            .count(),
        1
    );
    assert_eq!(
        looked
            .iter()
            .filter(|id| id.as_str() == "jambase:704")
            .count(),
        2
    );
    assert_eq!(searches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn jambase_name_search_dead_id_caches_none() {
    let scratch = ScratchDir::new("concerts-jb-dead-id");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let config = jambase_config(&scratch, 25);
    seed_jambase_follows(&runtime, &[(DEAD_ID_MBID, "Dead Id Act")]).await;
    let (clock, _) = fixed_jambase_clock();
    let lookups: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let searches = Arc::new(AtomicUsize::new(0));
    let lookups_fake = Arc::clone(&lookups);
    let searches_fake = Arc::clone(&searches);
    let fake = jambase_quota_route(Arc::clone(&clock), 30)
        .route(
            "/jb/artists",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    HashMap<String, String>,
                >| {
                    let searches = Arc::clone(&searches_fake);
                    async move {
                        let name = params.get("artistName").cloned().unwrap_or_default();
                        searches.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "success": true,
                            "artists": [{
                                "identifier": "jambase:705",
                                "name": name,
                                "x-numUpcomingEvents": 1
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/jb/artists/id/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let lookups = Arc::clone(&lookups_fake);
                async move {
                    lookups.lock().unwrap().push(id.clone());
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "success": false,
                            "errors": [{"code": "identifier_invalid"}]
                        })),
                    )
                        .into_response()
                }
            }),
        );
    let base = serve_fake(fake).await;
    let providers = jambase_providers(&base);
    let setup = ConcertsSetup::new(
        runtime.db().clone(),
        config.live(),
        &providers,
        Arc::new(Recorder::default()),
        clock.clone(),
    );
    let sweep = setup.sweep().without_delay();
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    // Name search picks a JamBase id that immediately returns 400: cache
    // None so the next sweep does not search and bill again.
    let (_, first) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (first.artists_swept, first.events_new, first.errors),
        (1, 0, 0)
    );
    assert_eq!(
        jambase_resolution(&runtime, DEAD_ID_MBID).await,
        Some(("none".to_owned(), Vec::new()))
    );
    assert!(
        lookups.lock().unwrap().iter().any(|id| id == "jambase:705"),
        "name search must try the matched jambase id before caching None"
    );
    let lookups_before = lookups.lock().unwrap().len();

    let (_, second) = sweep.run(None, &stop).await.unwrap();
    assert_eq!(
        (second.artists_swept, second.events_new, second.errors),
        (1, 0, 0)
    );
    assert_eq!(lookups.lock().unwrap().len(), lookups_before);
    assert_eq!(searches.load(Ordering::SeqCst), 1);
}
