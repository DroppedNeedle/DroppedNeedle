//! The AcoustID, Last.fm and ListenBrainz clients against the scripted
//! provider wire: what goes out on the wire, what the answers that feed
//! identification mean, and credential handling. What each status and error
//! code becomes is pinned in `providers_core`; the decode of each recorded
//! answer in `providers_models`.

use droppedneedle_providers::executor::{Body, Method};
use droppedneedle_providers::test_support::{Scripted, ScriptedWire, Sent};
use droppedneedle_providers::{ProviderEndpoints, ProviderError, Providers, RequestPriority};
use droppedneedle_providers::{acoustid, audiodb, lastfm, listenbrainz};

use std::sync::Arc;

const PRIORITY: RequestPriority = RequestPriority::UserInitiated;

/// The providers over `wire`, unpaced, with AudioDB, AcoustID and Last.fm
/// at their real addresses.
fn audio_providers(wire: &Arc<ScriptedWire>) -> Providers {
    Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            lastfm: lastfm::DEFAULT_BASE_URL.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            acoustid: acoustid::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

fn json_answer(status: u16, body: &serde_json::Value) -> Scripted {
    bytes_answer(status, body.to_string().into_bytes())
}

fn bytes_answer(status: u16, body: Vec<u8>) -> Scripted {
    Scripted::Answer {
        status,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body,
    }
}

/// One form field of a sent request.
fn form_value(sent: &Sent, name: &str) -> Option<String> {
    let Body::Form(form) = &sent.body else {
        return None;
    };
    form.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

// ---------------------------------------------------------------------------
// AcoustID
// ---------------------------------------------------------------------------

fn acoustid_url() -> String {
    format!("{}/v2/lookup", acoustid::DEFAULT_BASE_URL)
}

fn acoustid_providers(
    answers: impl IntoIterator<Item = Scripted>,
) -> (Arc<ScriptedWire>, Providers) {
    let wire = Arc::new(ScriptedWire::new());
    for answer in answers {
        wire.on(Method::Post, &acoustid_url(), answer);
    }
    let providers = audio_providers(&wire);
    (wire, providers)
}

/// The batch answer for `count` prints: two strong recordings and one weak
/// one per print.
fn batch_payload(count: usize) -> serde_json::Value {
    let fingerprints: Vec<serde_json::Value> = (0..count)
        .map(|index| {
            serde_json::json!({
                "index": index,
                "results": [
                    {"score": 0.9, "id": "a", "recordings": [
                        {"id": format!("REC-{index}"), "releases": [{"id": "REL-1"}]},
                        {"id": format!("rec-{index}-single")}
                    ]},
                    {"score": 0.4, "id": "b", "recordings": [{"id": "rec-weak"}]}
                ]
            })
        })
        .collect();
    serde_json::json!({"status": "ok", "fingerprints": fingerprints})
}

fn acoustid_fixture(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acoustid")
        .join(name);
    std::fs::read(path).expect("fixture reads")
}

fn one_query(print: &str) -> [acoustid::BatchQuery<'_>; 1] {
    [acoustid::BatchQuery {
        fingerprint: print,
        duration_secs: 218,
    }]
}

/// What goes out to AcoustID (the form fields, twenty prints per batch, no
/// call without a key) and the recording and release ids read back from the
/// recorded answers. These ids feed identification.
#[tokio::test]
async fn acoustid_requests_and_recorded_answers_map_to_recordings() {
    // Twenty-five prints go out as two batch requests (20 + 5); answers map
    // back by index, and every recording above 0.5 is kept.
    let (wire, providers) = acoustid_providers([
        json_answer(200, &batch_payload(20)),
        json_answer(200, &batch_payload(5)),
    ]);
    let prints: Vec<String> = (0..25).map(|index| format!("print-{index}")).collect();
    let queries: Vec<acoustid::BatchQuery<'_>> = prints
        .iter()
        .map(|print| acoustid::BatchQuery {
            fingerprint: print,
            duration_secs: 200,
        })
        .collect();
    let found = providers
        .acoustid
        .lookup_batch("api-key", "user-key", &queries, PRIORITY)
        .await
        .expect("batch: answered")
        .into_matches();
    let sent = wire.sent();
    assert_eq!(sent.len(), 2, "batch");
    assert_eq!(form_value(&sent[0], "batch").as_deref(), Some("1"), "batch");
    // The application key goes as `client`, the person's own as `user`,
    // on every request: AcoustID needs both from 2027-01-01.
    for request in &sent {
        assert_eq!(form_value(request, "client").as_deref(), Some("api-key"));
        assert_eq!(form_value(request, "user").as_deref(), Some("user-key"));
    }
    assert_eq!(
        form_value(&sent[0], "fingerprint.19").as_deref(),
        Some("print-19"),
        "batch"
    );
    assert_eq!(form_value(&sent[0], "fingerprint.20"), None, "batch");
    assert_eq!(
        form_value(&sent[1], "fingerprint.4").as_deref(),
        Some("print-24"),
        "batch"
    );
    assert_eq!(
        form_value(&sent[1], "duration.4").as_deref(),
        Some("200"),
        "batch"
    );
    assert_eq!(found.len(), 25, "batch");
    let last = &found[&24];
    assert_eq!(last.recording_ids, vec!["rec-4", "rec-4-single"], "batch");
    assert_eq!(last.release_ids, vec!["rel-1"], "batch");
    // An empty key never dials out.
    assert_eq!(
        providers
            .acoustid
            .lookup_batch("", "", &queries, PRIORITY)
            .await
            .expect("no key hears nothing"),
        acoustid::BatchLookupOutcome::NoKey,
        "batch without a key"
    );
    assert_eq!(wire.sent().len(), 2, "batch without a key sends nothing");

    // The recorded batch answer decodes with AcoustID's own track id and
    // score, and identification reads the same recording and releases.
    let (_, providers) =
        acoustid_providers([bytes_answer(200, acoustid_fixture("batch_lookup.json"))]);
    let outcome = providers
        .acoustid
        .lookup_batch_request("key", "", &one_query("print"), PRIORITY)
        .await;
    let acoustid::BatchOutcome::Answered(entries) = outcome else {
        panic!("recorded batch: expected an answer, got {outcome:?}");
    };
    assert_eq!(entries.len(), 1, "recorded batch");
    let (index, results) = &entries[0];
    assert_eq!(*index, 0, "recorded batch");
    assert_eq!(results.len(), 1, "recorded batch");
    assert_eq!(
        results[0].id, "a2558b28-8f9d-44ca-b97b-f800ff935a1b",
        "recorded batch"
    );
    assert_eq!(results[0].score(), 0.8158072, "recorded batch");
    let recordings = results[0].recordings();
    assert_eq!(recordings.len(), 1, "recorded batch");
    assert_eq!(
        recordings[0].id, "fe000616-c72c-43d4-8cba-a4083e99636b",
        "recorded batch"
    );
    assert_eq!(
        recordings[0].releases.as_deref().map(<[_]>::len),
        Some(43),
        "recorded batch"
    );
    let found = providers
        .acoustid
        .lookup_batch("key", "", &one_query("print"), PRIORITY)
        .await
        .expect("recorded batch: answered")
        .into_matches();
    assert_eq!(
        found[&0].recording_ids,
        vec!["fe000616-c72c-43d4-8cba-a4083e99636b"],
        "recorded batch"
    );
    assert_eq!(found[&0].release_ids.len(), 43, "recorded batch");
    assert_eq!(
        found[&0].top_evidence.as_ref().map(|e| (
            e.recording_id.as_str(),
            e.title.as_deref(),
            e.artist.as_deref()
        )),
        Some(("fe000616-c72c-43d4-8cba-a4083e99636b", None, None)),
        "recorded batch without titles still carries recording_id and score"
    );

    // Rich recordings metadata (title + artists + duration + score) populates
    // both `top_evidence` and score-sorted, deduplicated `recordings` in one
    // batch lookup call.
    let rich_body = serde_json::json!({
        "status": "ok",
        "fingerprints": [{
            "index": 0,
            "results": [
                {
                    "id": "low-result",
                    "score": 0.62,
                    "recordings": [
                        {
                            "id": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
                            "title": "Wrong Lower Match",
                            "duration": 180.0,
                            "artists": [{ "name": "Other Artist" }],
                            "releases": [{ "id": "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee" }]
                        },
                        {
                            "id": "cccccccc-cccc-cccc-cccc-cccccccccccc",
                            "title": "Lower Score Duplicate",
                            "duration": 312.5,
                            "artists": [{ "name": "Jimi Hendrix" }],
                            "releases": [{ "id": "ffffffff-ffff-ffff-ffff-ffffffffffff" }]
                        }
                    ]
                },
                {
                    "id": "top-result",
                    "score": 0.94,
                    "recordings": [
                        { "id": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb" },
                        {
                            "id": "cccccccc-cccc-cccc-cccc-cccccccccccc",
                            "title": "Voodoo Child (Slight Return)",
                            "duration": 312.5,
                            "artists": [
                                { "name": "Jimi Hendrix" },
                                { "name": "The Jimi Hendrix Experience" }
                            ],
                            "releases": [{ "id": "dddddddd-dddd-dddd-dddd-dddddddddddd" }]
                        }
                    ]
                }
            ]
        }]
    })
    .to_string()
    .into_bytes();
    let (rich_wire, rich_providers) = acoustid_providers([bytes_answer(200, rich_body)]);
    let rich = rich_providers
        .acoustid
        .lookup_batch("key", "", &one_query("print"), PRIORITY)
        .await
        .expect("rich batch: answered")
        .into_matches();
    assert_eq!(
        form_value(&rich_wire.sent()[0], "meta").as_deref(),
        Some("recordings releaseids"),
        "batch request must ask for recordings releaseids"
    );
    let top = rich[&0]
        .top_evidence
        .as_ref()
        .expect("rich batch carries top_evidence");
    assert_eq!(top.recording_id, "cccccccc-cccc-cccc-cccc-cccccccccccc");
    assert_eq!(top.title.as_deref(), Some("Voodoo Child (Slight Return)"));
    assert_eq!(
        top.artist.as_deref(),
        Some("Jimi Hendrix, The Jimi Hendrix Experience")
    );
    assert!((top.score - 0.94).abs() < 1e-6);

    // Assert full `BatchMatch.recordings` metadata mapping, descending score
    // ordering, and deduplication across results.
    let recs = &rich[&0].recordings;
    assert_eq!(
        recs.len(),
        3,
        "duplicate recording across results must be deduplicated"
    );
    assert_eq!(recs[0].id, "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb");
    assert!((recs[0].score - 0.94).abs() < 1e-6);
    assert_eq!(recs[0].title, None);
    assert!(recs[0].artists.is_empty());
    assert_eq!(recs[0].duration, None);
    assert!(recs[0].release_ids.is_empty());

    assert_eq!(recs[1].id, "cccccccc-cccc-cccc-cccc-cccccccccccc");
    assert!((recs[1].score - 0.94).abs() < 1e-6);
    assert_eq!(
        recs[1].title.as_deref(),
        Some("Voodoo Child (Slight Return)")
    );
    assert_eq!(
        recs[1].artists,
        vec![
            "Jimi Hendrix".to_owned(),
            "The Jimi Hendrix Experience".to_owned(),
        ]
    );
    assert_eq!(recs[1].duration, Some(312.5));
    assert_eq!(
        recs[1].release_ids,
        vec![
            "dddddddd-dddd-dddd-dddd-dddddddddddd".to_owned(),
            "ffffffff-ffff-ffff-ffff-ffffffffffff".to_owned(),
        ]
    );

    assert_eq!(recs[2].id, "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa");
    assert!((recs[2].score - 0.62).abs() < 1e-6);
    assert_eq!(recs[2].title.as_deref(), Some("Wrong Lower Match"));
    assert_eq!(recs[2].artists, vec!["Other Artist".to_owned()]);
    assert_eq!(recs[2].duration, Some(180.0));
    assert_eq!(
        recs[2].release_ids,
        vec!["eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee".to_owned()]
    );
}

/// An AcoustID answer that could not be had is never "heard nothing". One
/// request AcoustID does not serve fails the whole lookup; a print it cannot
/// read is steady, not an outage: left out of an answer or refused with its
/// code, it is absent and the other files still answer. Only error code 4, a
/// refused application key, 6, a refused user key, and 21, a missing user key,
/// read as no key; an outage, a redirect, a bare 401, a 400 naming another
/// code, a 429 or a result without its id is unavailable, so the work waits.
#[tokio::test(start_paused = true)]
async fn acoustid_never_reads_an_unanswered_print_as_heard_nothing() {
    use acoustid::{BatchOutcome, Unanswered};

    let prints: Vec<String> = (0..25).map(|index| format!("print-{index}")).collect();
    let queries: Vec<acoustid::BatchQuery<'_>> = prints
        .iter()
        .map(|print| acoustid::BatchQuery {
            fingerprint: print,
            duration_secs: 200,
        })
        .collect();
    let error = |code: i64| {
        json_answer(
            400,
            &serde_json::json!({"status": "error", "error": {"code": code, "message": "x"}}),
        )
    };
    let mut outcomes = Vec::new();
    for second in [
        error(2),
        error(3),
        json_answer(200, &batch_payload(4)),
        error(4),
        error(6),
        error(21),
    ] {
        let (_, providers) = acoustid_providers([json_answer(200, &batch_payload(20)), second]);
        let found = providers
            .acoustid
            .lookup_batch("key", "", &queries, PRIORITY)
            .await;
        outcomes.push(found.map(|outcome| match outcome {
            acoustid::BatchLookupOutcome::Answered(found) => found.len(),
            acoustid::BatchLookupOutcome::NoKey | acoustid::BatchLookupOutcome::KeyRefused => 0,
        }));
    }
    assert_eq!(
        outcomes,
        [
            Err(Unanswered::Code(2)),
            Ok(20),
            Ok(24),
            Ok(0),
            Ok(0),
            Ok(0)
        ],
        "second batch answered with code 2, code 3, a short answer, code 4, code 6, code 21"
    );

    let lookup = |answer: Scripted| async move {
        let (_, providers) = acoustid_providers([answer]);
        providers
            .acoustid
            .lookup_batch_request("key", "", &one_query("print"), PRIORITY)
            .await
    };
    let unavailable = BatchOutcome::Unavailable(Unanswered::Failed);
    assert_eq!(
        lookup(bytes_answer(400, acoustid_fixture("invalid_key.json"))).await,
        BatchOutcome::KeyRefused,
        "recorded invalid key"
    );
    assert_eq!(
        lookup(error(6)).await,
        BatchOutcome::KeyRefused,
        "code 6 invalid user key"
    );
    assert_eq!(
        lookup(error(21)).await,
        BatchOutcome::KeyRefused,
        "code 21 user key required"
    );
    assert_eq!(
        lookup(bytes_answer(503, Vec::new())).await,
        unavailable,
        "503"
    );
    let moved = Scripted::Answer {
        status: 302,
        headers: vec![(
            "location".to_owned(),
            "https://api.acoustid.org/elsewhere".to_owned(),
        )],
        body: Vec::new(),
    };
    assert_eq!(lookup(moved).await, unavailable, "redirect");
    assert_eq!(
        lookup(bytes_answer(401, Vec::new())).await,
        unavailable,
        "bare 401"
    );
    let other_code = serde_json::json!({
        "status": "error",
        "error": {"code": 3, "message": "invalid fingerprint"}
    });
    assert_eq!(
        lookup(json_answer(400, &other_code)).await,
        BatchOutcome::Unavailable(Unanswered::Code(3)),
        "400 naming code 3"
    );
    let limited = Scripted::Answer {
        status: 429,
        headers: vec![("retry-after".to_owned(), "30".to_owned())],
        body: Vec::new(),
    };
    assert_eq!(
        lookup(limited).await,
        BatchOutcome::Unavailable(Unanswered::Paused),
        "429"
    );
    let no_id = serde_json::json!({
        "status": "ok",
        "fingerprints": [{"index": 0, "results": [
            {"score": 0.9, "recordings": [{"id": "fe000616-c72c-43d4-8cba-a4083e99636b"}]}
        ]}]
    });
    assert_eq!(
        lookup(json_answer(200, &no_id)).await,
        unavailable,
        "result without its id"
    );
    let (wire, providers) = acoustid_providers([]);
    assert_eq!(
        providers
            .acoustid
            .lookup_batch_request("", "", &one_query("print"), PRIORITY)
            .await,
        BatchOutcome::NoKey,
        "no key"
    );
    assert!(wire.sent().is_empty(), "no key sends nothing");
}

#[test]
fn acoustid_fpcalc_tolerates_short_track_exit() {
    // fpcalc exits non-zero past EOF on sub-120s tracks yet still emits a
    // valid fingerprint; the fingerprint is used and flagged partial.
    let stdout = "DURATION=95\nFINGERPRINT=AQAAAAE\n";
    let parsed =
        acoustid::parse_fpcalc_output(stdout, false, "Error decoding audio frame (End of file)")
            .expect("tolerated exit parses");

    assert_eq!(parsed.fingerprint, "AQAAAAE");
    assert_eq!(parsed.duration_secs, 95);
    assert!(parsed.partial_decode);
    assert!(parsed.stderr.contains("End of file"), "stderr preserved");

    let clean = acoustid::parse_fpcalc_output(stdout, true, "").expect("clean exit parses");
    assert!(!clean.partial_decode);
}

/// `AcoustIdFingerprints` caches answers and genuine misses under
/// `Source::AcoustId`, never poisons the cache on `NoKey` / `KeyRefused` /
/// transport errors, and reports `AcoustIdKeyState::Wait` (never `NoKey`)
/// while AcoustID is resting after rate-limiting.
#[tokio::test(start_paused = true)]
async fn acoustid_cache_hits_misses_never_poisons_on_key_refused_and_reports_resting_wait() {
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::db::cache::CacheDb;
    use droppedneedle_kernel::runtime_config::secret::Secret;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::identify::sources::{
        AcoustIdFingerprints, AcoustIdKeyState, FingerprintSource as _, StopCheck,
    };
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;
    use droppedneedle_library::scan::coordinator::SharedResolver;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::RootRegistry;
    use droppedneedle_library::tags::Fingerprint;
    use droppedneedle_providers::ProviderCacheStore;
    use droppedneedle_providers::executor::{Prepared, Wire, WireAnswer, WireError};
    use futures_util::future::BoxFuture;
    use tokio::sync::Notify;

    struct GatedWire {
        inner: Arc<ScriptedWire>,
        hold_next: AtomicBool,
        force_503: AtomicBool,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl Wire for GatedWire {
        fn send<'a>(
            &'a self,
            prepared: Prepared<'a>,
        ) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
            Box::pin(async move {
                if self.force_503.load(Ordering::SeqCst) {
                    return Ok(WireAnswer {
                        status: 503,
                        headers: Vec::new(),
                        body: Vec::new(),
                        peer_public: Some(true),
                    });
                }
                if self.hold_next.swap(false, Ordering::SeqCst) {
                    self.entered.notify_waiters();
                    self.release.notified().await;
                }
                self.inner.send(prepared).await
            })
        }
    }

    let (db_path, dir) = crate::common::migrated_file("acoustid-cache");
    let db = Db::open_for_tests(&db_path).expect("test db opens");
    let config = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("key"))
            .expect("config"),
    );
    let clock = Arc::new(SystemClock);
    let wire = Arc::new(ScriptedWire::new());
    let gated = Arc::new(GatedWire {
        inner: Arc::clone(&wire),
        hold_next: AtomicBool::new(false),
        force_503: AtomicBool::new(false),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    });
    let providers = Providers::unpaced_at(
        gated.clone(),
        ProviderEndpoints {
            lastfm: lastfm::DEFAULT_BASE_URL.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            acoustid: acoustid::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let cache = ProviderCacheStore::new(CacheDb::scratch(), clock.clone());
    let fp = Arc::new(AcoustIdFingerprints::new(
        providers.acoustid.clone(),
        cache.clone(),
        config.live::<TypedLibrary>(),
        SharedResolver::new(RootRegistry::new(Vec::new(), true, "test")),
        BlockingPool::new(1),
        Arc::new(SqliteIdentifyStore::new(db, clock)),
    ));

    let sample_fp = |tag: &str| Fingerprint {
        fingerprint: format!("AQAD-test-fp-{tag}"),
        duration_seconds: 215,
        raw_items: 42,
        partial_decode: false,
    };

    // 1. NoKey: reports NoKey, makes 0 wire calls, poisons nothing.
    assert_eq!(fp.key_state(), AcoustIdKeyState::NoKey);
    let empty = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("hit"))], PRIORITY)
        .await
        .expect("no key returns empty");
    assert!(empty.is_empty());
    assert_eq!(wire.sent().len(), 0);

    let rich_file_answer = serde_json::json!({
        "status": "ok",
        "fingerprints": [{
            "index": 0,
            "results": [{
                "id": "res-rich",
                "score": 0.93,
                "recordings": [{
                    "id": "rec-rich-1",
                    "title": "Teardrop",
                    "duration": 330.25,
                    "artists": [{ "name": "Massive Attack" }],
                    "releases": [
                        { "id": "rel-rich-a" },
                        { "id": "rel-rich-b" }
                    ]
                }]
            }]
        }]
    });

    // Pre-queue wire responses in exact sequence (ScriptedWire repeats when
    // only one response remains, so the trailing 503 repeats for the 5-failure
    // resting threshold check).
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(
            400,
            &serde_json::json!({"status": "error", "error": {"code": 4, "message": "invalid API key"}}),
        ),
    );
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(200, &batch_payload(1)),
    );
    // Mixed-batch KeyRefused (cached + uncached -> cached hit preserved)
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(
            400,
            &serde_json::json!({"status": "error", "error": {"code": 4, "message": "invalid API key"}}),
        ),
    );
    // Full metadata round-trip via identify_files_full (live + cache hit)
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(200, &rich_file_answer),
    );
    // Genuine empty match (negative cached for 24h)
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(
            200,
            &serde_json::json!({"status": "ok", "fingerprints": [{"index": 0, "results": []}]}),
        ),
    );
    // Singleflight coalesced concurrent lookup (1 wire call for 2 concurrent callers)
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(200, &batch_payload(1)),
    );
    // Recovery 200 for the exact same print after a forced transient 503
    wire.on(
        Method::Post,
        &acoustid_url(),
        json_answer(200, &batch_payload(1)),
    );

    // 2. Configure key and simulate KeyRefused (code 4): must NOT cache-poison.
    config
        .save_secret_blocking(TypedLibrary {
            acoustid_api_key: Secret::from("bad-key"),
            ..TypedLibrary::default()
        })
        .expect("save key");
    assert_eq!(fp.key_state(), AcoustIdKeyState::Ready);

    let refused = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("hit"))], PRIORITY)
        .await
        .expect("key refused returns empty");
    assert!(refused.is_empty());
    assert_eq!(wire.sent().len(), 1);

    // 3. Same fingerprint succeeds once key works -> proves KeyRefused did not cache a miss.
    let matched = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("hit"))], PRIORITY)
        .await
        .expect("answered");
    assert_eq!(matched["0"].recording_ids, vec!["rec-0", "rec-0-single"]);
    assert_eq!(wire.sent().len(), 2);

    // 4. Repeat lookup hits Source::AcoustId cache -> 0 new wire calls.
    let cached = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("hit"))], PRIORITY)
        .await
        .expect("cached hit");
    assert_eq!(cached["0"].recording_ids, vec!["rec-0", "rec-0-single"]);
    assert_eq!(
        wire.sent().len(),
        2,
        "second lookup must hit Source::AcoustId cache"
    );

    // 5. Mixed batch (cached + uncached) where outbound call returns KeyRefused:
    //    already-cached hit must be preserved instead of discarded.
    let mixed = fp
        .lookup_fingerprints_detailed(
            &[
                ("cached".to_owned(), sample_fp("hit")),
                ("uncached".to_owned(), sample_fp("refused-mix")),
            ],
            PRIORITY,
        )
        .await
        .expect("mixed key refused preserves cached entries");
    assert_eq!(
        mixed.get("cached").map(|h| h.recording_ids.as_slice()),
        Some(["rec-0".to_owned(), "rec-0-single".to_owned()].as_slice()),
        "cached hit must survive KeyRefused on sibling uncached print"
    );
    assert!(!mixed.contains_key("uncached"));
    assert_eq!(wire.sent().len(), 3);

    // 6. Full `BatchMatch.recordings` metadata mapping AND cache round-trip via
    //    `identify_files_full`, plus mid-fingerprinting `stop` yield check.
    //    Build a 4-second 11025 Hz mono PCM WAV so Chromaprint emits raw_items > 0
    //    and duration_seconds == 4 cleanly.
    let make_wav = |freq_hz: f64| -> Vec<u8> {
        let rate: u32 = 11_025;
        let samples = (rate * 4) as usize;
        let data_bytes = (samples * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..samples {
            let t = i as f64 / f64::from(rate);
            let sample = ((t * freq_hz * std::f64::consts::TAU).sin() * 20_000.0) as i16;
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    };
    let audio_a = dir.join("song_a.wav");
    let audio_b = dir.join("song_b.wav");
    std::fs::write(&audio_a, make_wav(440.0)).expect("write audio a");
    std::fs::write(&audio_b, make_wav(554.37)).expect("write audio b");
    let cancel = CancellationToken::new();

    let never = StopCheck::never();
    let live_full = fp
        .identify_files_full(
            &[("0".to_owned(), audio_a.clone())],
            PRIORITY,
            &cancel,
            &never,
        )
        .await
        .expect("live identify_files_full");
    assert_eq!(wire.sent().len(), 4);
    let cached_full = fp
        .identify_files_full(
            &[("0".to_owned(), audio_a.clone())],
            PRIORITY,
            &cancel,
            &never,
        )
        .await
        .expect("cached identify_files_full");
    assert_eq!(
        wire.sent().len(),
        4,
        "repeat identify_files_full must hit Source::AcoustId cache"
    );
    for (label, found) in [("live", &live_full), ("cached", &cached_full)] {
        let m = &found["0"];
        assert_eq!(m.recordings.len(), 1, "{label}: recordings count");
        let rec = &m.recordings[0];
        assert_eq!(rec.id, "rec-rich-1", "{label}: id");
        assert!((rec.score - 0.93).abs() < 1e-6, "{label}: score");
        assert_eq!(rec.title.as_deref(), Some("Teardrop"), "{label}: title");
        assert_eq!(
            rec.artists,
            vec!["Massive Attack".to_owned()],
            "{label}: artists"
        );
        assert_eq!(rec.duration, Some(330.25), "{label}: duration");
        assert_eq!(
            rec.release_ids,
            vec!["rel-rich-a".to_owned(), "rel-rich-b".to_owned()],
            "{label}: release_ids"
        );
    }

    // Mid-fingerprinting `stop` callback flipping true after file 1 stops
    // before file 2 and sends 0 wire calls.
    let stop_checks = Arc::new(AtomicUsize::new(0));
    let stop_checks_cb = Arc::clone(&stop_checks);
    let mid_stop = StopCheck::new(move || stop_checks_cb.fetch_add(1, Ordering::SeqCst) >= 1);
    let stopped = fp
        .identify_files_full(
            &[
                ("0".to_owned(), audio_a.clone()),
                ("1".to_owned(), audio_b.clone()),
            ],
            PRIORITY,
            &cancel,
            &mid_stop,
        )
        .await
        .expect("mid-fingerprinting stop returns cleanly");
    assert!(stopped.is_empty(), "stopped batch returns empty");
    assert_eq!(
        stop_checks.load(Ordering::SeqCst),
        3,
        "checked before file 1 (false), before file 2 (true -> break), and before lookup (true -> return)"
    );
    assert_eq!(
        wire.sent().len(),
        4,
        "stopped batch must not send any AcoustID wire request"
    );

    // 7. Genuine empty match caches a miss (24h TTL) -> repeat makes 0 new wire calls.
    let miss1 = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("miss"))], PRIORITY)
        .await
        .expect("genuine miss");
    assert!(miss1.is_empty());
    assert_eq!(wire.sent().len(), 5);
    let miss2 = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("miss"))], PRIORITY)
        .await
        .expect("cached miss");
    assert!(miss2.is_empty());
    assert_eq!(wire.sent().len(), 5, "genuine miss must be negative-cached");

    // 8. Concurrent identical uncached lookups coalesce onto 1 wire POST.
    gated.hold_next.store(true, Ordering::SeqCst);
    let fp1 = Arc::clone(&fp);
    let fp2 = Arc::clone(&fp);
    let entered = Arc::clone(&gated.entered);
    let release = Arc::clone(&gated.release);
    let t1 = tokio::spawn(async move {
        fp1.lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("coalesce"))], PRIORITY)
            .await
    });
    entered.notified().await;
    let t2 = tokio::spawn(async move {
        fp2.lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("coalesce"))], PRIORITY)
            .await
    });
    fp.wait_for_in_flight_follower().await;
    release.notify_waiters();
    let r1 = t1.await.expect("join t1").expect("t1 answered");
    let r2 = t2.await.expect("join t2").expect("t2 answered");
    assert_eq!(r1["0"].recording_ids, vec!["rec-0", "rec-0-single"]);
    assert_eq!(r2["0"].recording_ids, vec!["rec-0", "rec-0-single"]);
    assert_eq!(
        wire.sent().len(),
        6,
        "two concurrent identical uncached lookups must coalesce into 1 wire POST"
    );

    // 9. Transient 503 never writes a CacheKind::Missing poison row: re-reading
    //    the exact same fingerprint after 503 succeeds via the wire.
    gated.force_503.store(true, Ordering::SeqCst);
    let transient = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("transient-503"))], PRIORITY)
        .await
        .expect_err("503 returns unavailable");
    assert_eq!(
        transient,
        droppedneedle_library::identify::sources::AcoustIdUnavailable::Unreachable
    );
    gated.force_503.store(false, Ordering::SeqCst);
    let recovered = fp
        .lookup_fingerprints_detailed(&[("0".to_owned(), sample_fp("transient-503"))], PRIORITY)
        .await
        .expect("exact same fingerprint recovers cleanly after 503");
    assert_eq!(recovered["0"].recording_ids, vec!["rec-0", "rec-0-single"]);
    assert_eq!(
        wire.sent().len(),
        7,
        "503 must never cache a negative row for the failed fingerprint"
    );

    // 10. Five consecutive 503 failures trip AcoustID's resting state -> Wait (never NoKey).
    gated.force_503.store(true, Ordering::SeqCst);
    for attempt in 0..5 {
        let err = fp
            .lookup_fingerprints_detailed(
                &[("0".to_owned(), sample_fp(&format!("rest-{attempt}")))],
                PRIORITY,
            )
            .await
            .expect_err("503 must return unavailable");
        assert_eq!(
            err,
            droppedneedle_library::identify::sources::AcoustIdUnavailable::Unreachable
        );
    }
    assert_eq!(
        fp.key_state(),
        AcoustIdKeyState::Wait,
        "resting AcoustID must report Wait, never NoKey"
    );
}

// ---------------------------------------------------------------------------
// Last.fm
// ---------------------------------------------------------------------------

fn lastfm_providers(answer: &serde_json::Value) -> (Arc<ScriptedWire>, Providers) {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        lastfm::DEFAULT_BASE_URL,
        json_answer(200, answer),
    );
    let providers = audio_providers(&wire);
    (wire, providers)
}

fn lastfm_creds() -> lastfm::LastFmCredentials {
    lastfm::LastFmCredentials {
        api_key: "user-key".to_owned(),
        shared_secret: "user-secret".to_owned(),
        username: None,
        session_key: None,
    }
}

/// Each user's key and signature go out on their own call: a token request
/// is signed with the caller's secret and carries no session, and one client
/// serving two users sends each call with its own key and stores neither.
#[tokio::test]
async fn lastfm_calls_carry_the_callers_own_credentials() {
    let (wire, providers) = lastfm_providers(&serde_json::json!({"token": "approve-me"}));
    let token = providers
        .lastfm
        .request_token(&lastfm_creds(), PRIORITY)
        .await
        .expect("token found");
    assert_eq!(token.token, "approve-me", "token request");
    let sent = wire.sent();
    assert_eq!(sent.len(), 1, "token request");
    assert_eq!(
        sent[0].query("method").as_deref(),
        Some("auth.getToken"),
        "token request"
    );
    assert_eq!(
        sent[0].query("api_key").as_deref(),
        Some("user-key"),
        "token request"
    );
    assert_eq!(
        sent[0].query("format").as_deref(),
        Some("json"),
        "token request"
    );
    assert_eq!(
        sent[0].query("sk"),
        None,
        "token request: no session rides yet"
    );
    // The signature recomputes from the sent parameters.
    let captured_sig = sent[0].query("api_sig").expect("call is signed");
    let unsigned: Vec<(String, String)> = sent[0]
        .url
        .query_pairs()
        .filter(|(key, _)| key != "api_sig")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(
        lastfm::api_sig(&unsigned, "user-secret"),
        captured_sig,
        "token request: wire signature matches the documented scheme"
    );

    let (wire, providers) = lastfm_providers(&serde_json::json!({"token": "tok"}));
    let mut other = lastfm_creds();
    other.api_key = "other-key".to_owned();
    let _ = providers
        .lastfm
        .check_api_key(&lastfm_creds(), PRIORITY)
        .await;
    let _ = providers.lastfm.check_api_key(&other, PRIORITY).await;
    let sent = wire.sent();
    assert_eq!(sent.len(), 2, "two users");
    assert_eq!(
        sent[0].query("api_key").as_deref(),
        Some("user-key"),
        "two users: the first"
    );
    assert_eq!(
        sent[1].query("api_key").as_deref(),
        Some("other-key"),
        "two users: the second"
    );
}

// ---------------------------------------------------------------------------
// ListenBrainz
// ---------------------------------------------------------------------------

/// The providers over `wire`, with ListenBrainz at its real address.
fn listenbrainz_providers(
    wire: &Arc<droppedneedle_providers::test_support::ScriptedWire>,
) -> droppedneedle_providers::Providers {
    droppedneedle_providers::Providers::unpaced_at(
        wire.clone(),
        droppedneedle_providers::ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..droppedneedle_providers::ProviderEndpoints::closed()
        },
    )
}

fn lb_url(path: &str) -> String {
    format!("{}{path}", listenbrainz::DEFAULT_BASE_URL)
}

fn lb_anonymous() -> listenbrainz::ListenBrainzCredentials {
    listenbrainz::ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: None,
    }
}

fn lb_authed() -> listenbrainz::ListenBrainzCredentials {
    listenbrainz::ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: Some("lb-token".to_owned()),
    }
}

const LB_PRIORITY: droppedneedle_providers::RequestPriority =
    droppedneedle_providers::RequestPriority::UserInitiated;

/// A ListenBrainz token goes out only in the `Authorization: Token` header,
/// beside the JSON headers, and a token that could break out of that header
/// (a newline, a space, or past the length cap) is refused before the wire.
#[tokio::test]
async fn listenbrainz_tokens_go_out_only_in_a_safe_header() {
    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    wire.answer(
        &lb_url("/1/user/listener/listens"),
        200,
        &[],
        r#"{"payload": {"listens": []}}"#,
    );
    let providers = listenbrainz_providers(&wire);
    providers
        .listenbrainz
        .listens_after("listener", 1_700_000_000, 25, &lb_authed(), LB_PRIORITY)
        .await
        .expect("listens answered");
    let sent = wire.sent();
    assert_eq!(sent.len(), 1, "safe token");
    let header = |name: &str| {
        sent[0]
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(header("accept"), Some("application/json"), "safe token");
    assert_eq!(
        header("content-type"),
        Some("application/json"),
        "safe token"
    );
    assert_eq!(
        header("authorization"),
        Some("Token lb-token"),
        "safe token: Token scheme, exactly like v2"
    );

    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    wire.answer(
        &lb_url("/1/user/listener/listens"),
        200,
        &[],
        r#"{"payload": {"listens": []}}"#,
    );
    let providers = listenbrainz_providers(&wire);
    for token in [
        "has\nnewline".to_owned(),
        "has space".to_owned(),
        "x".repeat(1025),
    ] {
        let creds = listenbrainz::ListenBrainzCredentials {
            username: Some("listener".to_owned()),
            user_token: Some(token.clone()),
        };
        let error = providers
            .listenbrainz
            .listens_after("listener", 1_700_000_000, 25, &creds, LB_PRIORITY)
            .await
            .expect_err("an unsafe token is refused");
        assert!(
            matches!(
                error,
                droppedneedle_providers::ProviderError::Invalid { .. }
            ),
            "unsafe token {token:?} on a read: {error:?}"
        );
        let refused = providers
            .listenbrainz
            .submit_listens(&token, b"{}".to_vec(), LB_PRIORITY)
            .await
            .expect_err("an unsafe token is refused");
        assert!(
            matches!(
                refused,
                droppedneedle_providers::ProviderError::Invalid { .. }
            ),
            "unsafe token {token:?} on a submit: {refused:?}"
        );
    }
    assert!(
        wire.sent().is_empty(),
        "rejected tokens never reach the wire"
    );
}

/// An answer missing its field is never zero counts or a verdict: a
/// malformed popularity answer is a payload error, never an empty map a
/// caller could store as "no listens", and a credential check whose answer
/// lacks its verdict field is never "User found with 0 listens" or "Token
/// invalid".
#[tokio::test]
async fn listenbrainz_answers_missing_their_field_give_no_verdict() {
    let popularity = lb_url("/1/popularity/release-group");
    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &popularity,
        droppedneedle_providers::test_support::Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: br#"{"oops": true}"#.to_vec(),
        },
    );
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &popularity,
        droppedneedle_providers::test_support::Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: b"[]".to_vec(),
        },
    );
    let providers = listenbrainz_providers(&wire);
    let (ids, creds) = (["a".to_owned()], lb_anonymous());
    let ask = || {
        providers
            .listenbrainz
            .release_group_popularity(&ids, &creds, LB_PRIORITY)
    };
    let malformed = ask().await.expect_err("a malformed answer is no counts");
    assert!(
        matches!(malformed, ProviderError::Payload { .. }),
        "malformed popularity: {malformed:?}"
    );
    let counts = ask().await.expect("an empty list is legitimate");
    assert!(counts.is_empty(), "empty popularity list");

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &lb_url("/1/user/listener/listen-count"),
        200,
        &[],
        r#"{"payload": {}}"#,
    );
    wire.answer(&lb_url("/1/validate-token"), 200, &[], r#"{"code": 200}"#);
    let providers = listenbrainz_providers(&wire);
    let user = providers
        .listenbrainz
        .verify("listener", "", LB_PRIORITY)
        .await;
    let token = providers
        .listenbrainz
        .verify("listener", "made-up-token", LB_PRIORITY)
        .await;
    for (case, outcome) in [("user check", user), ("token check", token)] {
        assert!(!outcome.valid, "{case}: {outcome:?}");
        assert_eq!(
            outcome.message, "ListenBrainz is temporarily unavailable. Try again shortly.",
            "{case}: {outcome:?}"
        );
    }
}
