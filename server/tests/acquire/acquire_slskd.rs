//! slskd/Soulseek per-client contract tests.
//!
//! Coverage of the slskd module against the in-repo mock
//! server on loopback: wire-shape tests (bitRate-absent lossless,
//! extension-from-filename, comma-joined state flags, PascalCase enqueue,
//! searchTimeout milliseconds), single-op tests (429 retry, semaphore
//! serialization), search fan-out tests (ladder fallback past silent
//! specific rungs, multi-peer fan-out), correlation tests
//! (accepted-filenames handles, latest-attempt status, truncated stubs),
//! and query construction. No live contact ever.

use droppedneedle_acquire::client_error::{ClientError, Service};
use droppedneedle_acquire::slskd;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::SourceTag;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::sources::{DownloadSource as _, SourceHandle};
use droppedneedle_acquire::downloads::store::NewTask;
use droppedneedle_acquire::target::SearchTarget;
use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
use droppedneedle_kernel::runtime_config::sections::{
    DownloadPolicy as KernelPolicy, QualityRecipeEntry, RecipeFormat, RecipeQuality,
};

use crate::common::acquire::{FixedAlbums, no_targets, worker_over};
use crate::common::bundles::quiet_ticks;
use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
use slskd::{
    DownloadPolicy, EnqueueFile, HttpFault, HttpReply, Locator, ReqwestSlskdHttp, SlskdClient,
    SlskdHttp, SlskdRepository, SlskdSearchResponse, SlskdTransfer, SlskdUserSearchResponse,
    TaskHandle, aggregate_status, album_query_ladder, match_transfers,
};

fn test_policy() -> DownloadPolicy {
    DownloadPolicy {
        search_timeout: Duration::from_secs(2),
        completion_grace: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        ..DownloadPolicy::default()
    }
}

fn repository(mock: &MockSlskd) -> SlskdRepository<ReqwestSlskdHttp> {
    repository_with_key(mock, MOCK_API_KEY)
}

fn repository_with_key(mock: &MockSlskd, api_key: &str) -> SlskdRepository<ReqwestSlskdHttp> {
    repository_with_clock(
        mock,
        api_key,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
}

fn repository_with_clock(
    mock: &MockSlskd,
    api_key: &str,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
) -> SlskdRepository<ReqwestSlskdHttp> {
    let http = ReqwestSlskdHttp::new(reqwest::Client::new(), &mock.base_url(), api_key);
    // Never created: these repositories only talk to the mock.
    let mount = std::env::temp_dir().join(format!("slskd-unused-{}", std::process::id()));
    SlskdRepository::new(
        SlskdClient::new(http),
        &mock.base_url(),
        api_key,
        mount,
        test_policy(),
        clock,
    )
}

/// Scratch mount, removed when the test ends.
fn temp_mount(tag: &str) -> crate::common::ScratchDir {
    crate::common::ScratchDir::new(tag)
}

/// slskd's key travels in a header, but the base URL is the user's and
/// can hold a secret of its own (a proxy path, basic-auth userinfo). A
/// dead slskd must not put it in the error the worker logs, the transport's
/// Debug output never shows the key, and a wrong key's health message is
/// the same fixed sentence with no URL, host or key in it.
#[tokio::test]
async fn slskd_never_shows_its_key_or_url() {
    const MARKER: &str = "MARKERKEY7f3a91";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let base = format!("http://127.0.0.1:{port}/{MARKER}");
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &base,
        MOCK_API_KEY,
    ));
    let err = client.health_check().await.expect_err("refused");
    assert!(
        matches!(err, ClientError::Unavailable { .. }),
        "transport: {err:?}"
    );
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains(MARKER), "transport: {shown}");

    let transport =
        ReqwestSlskdHttp::new(reqwest::Client::new(), "http://127.0.0.1:9", "SUPERSECRET");
    let debug = format!("{transport:?}");
    assert!(debug.contains("<redacted>"), "debug: {debug}");
    assert!(!debug.contains("SUPERSECRET"), "debug: {debug}");

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.set_expected_api_key(Some(MOCK_API_KEY));
    let repo = repository_with_key(&mock, "wrong-key");
    let health = repo.health_check().await;
    assert!(!health.ok, "wrong key");
    assert!(
        health.message.contains("Authentication rejected (401)"),
        "wrong key: {}",
        health.message
    );
    // Never the URL/host/key/headers.
    assert!(!health.message.contains("wrong-key"), "wrong key");
    assert!(!health.message.contains(MOCK_API_KEY), "wrong key");
    assert!(!health.message.contains("127.0.0.1"), "wrong key");
}

/// Verified slskd wire quirks on one mock: bitRate absent for lossless,
/// the extension from the filename, searchTimeout in milliseconds, a plain
/// enqueue array with PascalCase `Enqueued`, and usernames kept across
/// peers in the flattened downloads list.
#[tokio::test]
async fn slskd_wire_shapes() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);

    let hits = repo
        .search_track("Radiohead", "Paranoid Android", Some("OK Computer"))
        .await
        .expect("search succeeds");

    // Multi-peer fan-out: 12 FLAC + 5 MP3 + 1 junk (the mock's canned set).
    assert_eq!(hits.len(), 18, "all three peers fan out: {hits:?}");
    let flac: Vec<_> = hits.iter().filter(|hit| hit.extension == "flac").collect();
    assert_eq!(flac.len(), 12, "bitrate");
    for hit in &flac {
        // bitRate ABSENT on the wire for lossless: None, never 0.
        assert_eq!(hit.bitrate, None, "lossless keeps bitrate None: {hit:?}");
        assert_eq!(hit.bit_depth, Some(16), "bitrate");
        assert_eq!(hit.sample_rate, Some(44100), "bitrate");
        // extension parsed from filename even though the wire field is "".
        assert_eq!(hit.extension, "flac", "extension");
        assert_eq!(
            hit.parent_directory, "Radiohead - OK Computer (1997)",
            "parent directory"
        );
    }
    let mp3: Vec<_> = hits.iter().filter(|hit| hit.extension == "mp3").collect();
    assert_eq!(mp3.len(), 6, "bitrate");
    assert!(mp3.iter().any(|hit| hit.bitrate == Some(320)), "bitrate");
    assert!(mp3.iter().any(|hit| hit.bitrate == Some(128)), "bitrate");

    mock.reset();
    repo.search_track("Radiohead", "Paranoid Android", None)
        .await
        .expect("search succeeds");
    // searchTimeout is MILLISECONDS (verified live).
    assert_eq!(mock.search_timeouts(), vec![2000], "search timeout");

    mock.reset();
    let handle = repo
        .enqueue(&[
            EnqueueFile {
                username: "alice".to_owned(),
                filename: "@@music\\Radiohead - OK Computer (1997)\\01 Track 1.flac".to_owned(),
                size: 30_000_000,
            },
            EnqueueFile {
                username: "alice".to_owned(),
                filename: "@@music\\Radiohead - OK Computer (1997)\\02 Track 2.flac".to_owned(),
                size: 30_000_000,
            },
        ])
        .await
        .expect("enqueue succeeds");
    // No batch GUID: correlation is (username, filenames).
    assert_eq!(handle.source, "soulseek", "enqueue");
    assert_eq!(handle.username, "alice", "enqueue");
    assert_eq!(handle.filenames.len(), 2, "enqueue");
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.status, "completed", "enqueue");
    assert_eq!(status.files_completed, 2, "enqueue");
    assert_eq!(status.matched_transfers, 2, "enqueue");

    mock.reset();
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    repo.enqueue(&[EnqueueFile {
        username: "alice".to_owned(),
        filename: "a.flac".to_owned(),
        size: 10,
    }])
    .await
    .expect("alice enqueues");
    repo.enqueue(&[EnqueueFile {
        username: "bob".to_owned(),
        filename: "b.mp3".to_owned(),
        size: 10,
    }])
    .await
    .expect("bob enqueues");
    // The flatten loses the username, so it is carried down from the
    // per-user block.
    let mut owners: Vec<String> = client
        .get_all_downloads()
        .await
        .expect("all downloads succeed")
        .iter()
        .map(|transfer| transfer.username.clone())
        .collect();
    owners.sort();
    assert_eq!(
        owners,
        vec!["alice".to_owned(), "bob".to_owned()],
        "usernames across peers"
    );
}

// Single-op tests.

/// A 429 on enqueue is retried with backoff; one whose `Retry-After` asks
/// for longer than a call may wait is not hammered: the call stops at once
/// and carries the wait to its caller.
#[tokio::test]
async fn rate_limits_are_retried_or_returned() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    mock.fail_next_enqueue();
    let handle = repo
        .enqueue(&[EnqueueFile {
            username: "alice".to_owned(),
            filename: "a.flac".to_owned(),
            size: 10,
        }])
        .await
        .expect("one 429 is retried into success");
    assert_eq!(handle.filenames, vec!["a.flac".to_owned()], "short 429");

    mock.reset();
    for _ in 0..4 {
        mock.statuses().answer_next(429, Some("3600"));
    }
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    let err = client.health_check().await.expect_err("rate limited");
    assert_eq!(
        err,
        ClientError::RateLimited {
            service: Service::Slskd,
            retry_after: Some(Duration::from_secs(3600)),
        },
        "long Retry-After"
    );
    assert_eq!(
        mock.statuses().requests(),
        1,
        "long Retry-After: no retry inside the wait"
    );
}

/// Any Soulseek user picks their own name. One holding `/`, `?` or `#`
/// reaches slskd as one path segment on every call that names a peer, and
/// a name no segment can carry (`..`) is refused before anything is sent.
#[tokio::test]
async fn a_peer_name_is_one_path_segment() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    let peer = "dj/../a?b#c";
    let file = r"@@music\Artist\Album\01 - Song.flac".to_owned();

    let enqueued = client
        .enqueue(peer, &[(file.clone(), 1000)])
        .await
        .expect("enqueue reaches the peer's route");
    assert_eq!(enqueued.enqueued.len(), 1, "{enqueued:?}");
    let transfers = client.get_downloads(peer).await.expect("peer's transfers");
    assert_eq!(transfers.len(), 1, "{transfers:?}");
    assert_eq!(transfers[0].username, peer);
    assert_eq!(transfers[0].filename, file);
    assert!(
        client
            .cancel_transfer(peer, &transfers[0].id)
            .await
            .expect("removal reaches the peer's route"),
        "the transfer is removed"
    );

    let sent = mock.statuses().requests();
    let refused = client
        .enqueue("..", &[(file, 1000)])
        .await
        .expect_err("no segment carries the name");
    assert!(
        matches!(refused, ClientError::BadRequest { .. }),
        "{refused:?}"
    );
    assert_eq!(mock.statuses().requests(), sent, "nothing is sent");
}

/// Scripted slskd answers, served in order, for the paused-clock test.
struct ScriptedHttp(Mutex<VecDeque<HttpReply>>);

impl ScriptedHttp {
    fn next(&self) -> Result<HttpReply, HttpFault> {
        self.0
            .lock()
            .expect("lock")
            .pop_front()
            .ok_or_else(|| HttpFault("no scripted answer left".to_owned()))
    }
}

impl SlskdHttp for ScriptedHttp {
    async fn get(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
        self.next()
    }
    async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
        self.next()
    }
    async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
        self.next()
    }
}

/// A 429 naming a short wait is waited out in full, then retried.
#[tokio::test(start_paused = true)]
async fn a_short_retry_after_is_waited_out_then_retried() {
    let client = SlskdClient::new(ScriptedHttp(Mutex::new(VecDeque::from([
        HttpReply {
            status: 429,
            retry_after: Some(Duration::from_secs(7)),
            body: Vec::new(),
        },
        HttpReply {
            status: 200,
            retry_after: None,
            body: br#"{"version": {"current": "0.25.1.0"}}"#.to_vec(),
        },
    ]))));
    let started = tokio::time::Instant::now();

    client.health_check().await.expect("retried into success");

    assert!(
        started.elapsed() >= Duration::from_secs(7),
        "{:?}",
        started.elapsed()
    );
}

/// Each refusal keeps its own meaning: a wrong key, a missing item, a bad
/// request and a rate limit with its wait never fold into one another.
#[tokio::test]
async fn statuses_map_to_distinct_client_errors() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let client = SlskdClient::new(ReqwestSlskdHttp::new(
        reqwest::Client::new(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    let mut seen = Vec::new();
    for (status, retry_after) in [(401, None), (404, None), (400, None), (429, Some("3600"))] {
        mock.statuses().answer_next(status, retry_after);
        seen.push(client.get_options().await.expect_err("scripted status"));
    }

    assert!(
        matches!(
            seen[0],
            ClientError::Auth {
                status: Some(401),
                ..
            }
        ),
        "{seen:?}"
    );
    assert!(matches!(seen[1], ClientError::NotFound { .. }), "{seen:?}");
    assert!(
        matches!(seen[2], ClientError::BadRequest { .. }),
        "{seen:?}"
    );
    assert_eq!(seen[3].retry_after(), Some(Duration::from_secs(3600)));
}

/// An answer missing its identity field fails decoding instead of
/// reading as an empty id.
#[test]
fn answers_without_their_identity_fail_to_decode() {
    let search = serde_json::json!({"state": "Completed, Succeeded", "isComplete": true});
    assert!(serde_json::from_value::<SlskdSearchResponse>(search).is_err());
    let peer = serde_json::json!({"files": [{"filename": "a.flac", "size": 1}]});
    assert!(serde_json::from_value::<SlskdUserSearchResponse>(peer).is_err());
    let nameless = serde_json::json!({"username": "alice", "files": [{"size": 1}]});
    assert!(serde_json::from_value::<SlskdUserSearchResponse>(nameless).is_err());
}

#[tokio::test]
async fn concurrent_enqueues_serialize_through_semaphore_one() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    mock.set_handler_delay_ms(150);

    let first_files = [EnqueueFile {
        username: "alice".to_owned(),
        filename: "a.flac".to_owned(),
        size: 10,
    }];
    let second_files = [EnqueueFile {
        username: "bob".to_owned(),
        filename: "b.flac".to_owned(),
        size: 10,
    }];
    let (first, second) = tokio::join!(repo.enqueue(&first_files), repo.enqueue(&second_files));
    first.expect("first enqueue succeeds");
    second.expect("second enqueue succeeds");

    // slskd permits only one concurrent enqueue; the repository owns a
    // Semaphore(1), so the mock never sees overlap.
    assert_eq!(mock.max_in_flight(), 1);
}

// Search fan-out tests.

/// The album ladder: un-yeared artist+album first with wildcard sibling for
/// non-self-titled albums, yeared disambiguating rung later, primary artist
/// only, deduped; self-titled albums keep the year at rung 0 and bound
/// un-yeared fallbacks with `ARTIST_ONLY_LIMITS`.
#[tokio::test]
async fn album_ladder() {
    // Multi-artist credits query the primary artist only: Soulseek ANDs
    // every term (issue #373).
    let ladder = album_query_ladder("YMO, Some Guest", "Solid State Survivor", Some(1979));
    assert_eq!(ladder[0], "YMO Solid State Survivor", "built");
    // The blocked-artist wildcard sibling follows the exact rung.
    assert_eq!(
        ladder[1],
        "YMO Solid State Survivor".replace("YMO", "*MO"),
        "built"
    );
    let year_pos = ladder
        .iter()
        .position(|query| query == "YMO Solid State Survivor 1979")
        .expect("yeared disambiguating rung present");
    assert!(
        year_pos > 1,
        "year rung comes after un-yeared exact and wildcard: {ladder:?}"
    );
    assert!(ladder.contains(&"YMO".to_owned()), "built: {ladder:?}");
    assert!(
        !ladder.iter().any(|query| query.contains("Guest")),
        "built: {ladder:?}"
    );
    // Deduped and non-empty throughout.
    let mut seen = std::collections::HashSet::new();
    for query in &ladder {
        assert!(!query.is_empty(), "built: {ladder:?}");
        assert!(
            seen.insert(query.to_lowercase()),
            "ladder dedupes: {ladder:?}"
        );
    }

    // Standard non-self-titled album answers on rung 0 without needing the year rung.
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    let hits = repo
        .search_album("Radiohead", "OK Computer", Some(1997))
        .await
        .expect("ladder search succeeds");
    assert_eq!(hits.len(), 18, "rung 0 answers immediately");
    let texts = mock.search_texts();
    assert_eq!(texts, ["Radiohead OK Computer"]);

    // Self-titled album keeps year at rung 0 and bounds un-yeared fallbacks.
    let st_mock = MockSlskd::start().await.expect("mock starts");
    let st_repo = repository(&st_mock);
    let st_hits = st_repo
        .search_album("Weezer", "Weezer", Some(2016))
        .await
        .expect("self-titled ladder search succeeds");
    assert_eq!(st_hits.len(), 18, "un-yeared fallback answers");
    let st_texts = st_mock.search_texts();
    let st_limits = st_mock.search_limits();
    assert_eq!(
        st_texts,
        ["Weezer Weezer 2016", "*eezer Weezer 2016", "Weezer Weezer"]
    );
    assert_eq!(st_limits, [None, None, Some((30, 2_000))]);
}

// Correlation + status tests.

/// Correlation and status on one mock: a handle keeps only the filenames
/// slskd accepted, each file is judged by its latest attempt, a truncated
/// stub flagged succeeded is failed, an exact spelling wins before a single
/// NFC alias, and abort and discard remove the matched records.
#[tokio::test]
async fn status_matches_and_judges_each_transfer() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);

    let handle = repo
        .enqueue(&[
            EnqueueFile {
                username: "alice".to_owned(),
                filename: "good.flac".to_owned(),
                size: 10,
            },
            EnqueueFile {
                username: "alice".to_owned(),
                filename: "bad-REJECT-ME.flac".to_owned(),
                size: 10,
            },
        ])
        .await
        .expect("enqueue succeeds");
    // The correlation key reflects what slskd accepted, not the input set,
    // or status/cancel poll forever on transfers never created.
    assert_eq!(handle.filenames, vec!["good.flac".to_owned()], "accepted");
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.status, "completed", "accepted");
    assert_eq!(status.matched_transfers, 1, "accepted");

    // Stale Succeeded shadowed by a newer TimedOut (issues #131/#253): the file
    // is failed, not completed.
    mock.reset();
    mock.inject_transfer(
        "alice",
        "stale.flac",
        100,
        "Completed, Succeeded",
        Some("2026-01-01T00:00:00Z"),
        None,
    );
    mock.inject_transfer(
        "alice",
        "stale.flac",
        100,
        "Completed, TimedOut",
        Some("2026-02-01T00:00:00Z"),
        None,
    );
    let handle = TaskHandle::new("alice", vec!["stale.flac".to_owned()]);
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.status, "failed", "latest attempt");
    assert_eq!(status.files_failed, 1, "latest attempt");
    assert_eq!(status.files_completed, 0, "latest attempt");
    // Byte totals use the latest attempt per file, not double-counting retries.
    assert_eq!(status.bytes_total, 100, "latest attempt");

    // And vice versa: a newer Succeeded beats an older Errored.
    mock.inject_transfer(
        "bob",
        "recovered.flac",
        100,
        "Completed, Errored",
        Some("2026-01-01T00:00:00Z"),
        None,
    );
    mock.inject_transfer(
        "bob",
        "recovered.flac",
        100,
        "Completed, Succeeded",
        Some("2026-02-01T00:00:00Z"),
        None,
    );
    let handle = TaskHandle::new("bob", vec!["recovered.flac".to_owned()]);
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.status, "completed", "latest attempt");
    assert_eq!(
        status.succeeded_filenames,
        vec!["recovered.flac".to_owned()],
        "latest attempt"
    );

    // Succeeded flag but only half the bytes moved: a truncated stub (issue
    // #122): never importable, so failed when terminal.
    mock.reset();
    mock.inject_transfer_progress(
        "alice",
        "stub.flac",
        100,
        50,
        "Completed, Succeeded",
        Some("2026-02-01T00:00:00Z"),
        None,
    );
    let handle = TaskHandle::new("alice", vec!["stub.flac".to_owned()]);
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.status, "failed", "truncated stub");
    assert_eq!(status.files_failed, 1, "truncated stub");

    mock.reset();
    mock.inject_transfer(
        "alice",
        "caf\u{e9}.flac",
        100,
        "Completed, Succeeded",
        None,
        None,
    );
    let handle = TaskHandle::new("alice", vec!["cafe\u{301}.flac".to_owned()]);
    let status = repo.get_status(&handle).await.expect("status succeeds");
    // One distinct NFC-equivalent spelling is claimed.
    assert_eq!(status.matched_transfers, 1, "nfc alias");
    assert_eq!(status.status, "completed", "nfc alias");
    assert!(
        aggregate_status(&handle, &[]).status == "queued",
        "nfc alias"
    );
    assert!(match_transfers(&handle, &[]).is_empty(), "nfc alias");

    mock.reset();
    let handle = repo
        .enqueue(&[EnqueueFile {
            username: "alice".to_owned(),
            filename: "doomed.flac".to_owned(),
            size: 10,
        }])
        .await
        .expect("enqueue succeeds");
    assert!(repo.abort(&handle).await.expect("abort succeeds"), "abort");
    let status = repo.get_status(&handle).await.expect("status succeeds");
    assert_eq!(status.matched_transfers, 0, "abort");
    assert_eq!(status.status, "queued", "abort");
    // Post-import record removal shares the same path.
    let second = repo
        .enqueue(&[EnqueueFile {
            username: "alice".to_owned(),
            filename: "imported.flac".to_owned(),
            size: 10,
        }])
        .await
        .expect("enqueue succeeds");
    assert!(
        repo.discard_client_artifacts(&second)
            .await
            .expect("discard succeeds"),
        "discard"
    );
}

/// Track counts exclude sidecars in any transfer state, and once all audio
/// tracks finish, an in-progress or errored sidecar never stalls or fails the
/// batch. A partial audio failure still reports `partial`.
#[test]
fn status_counts_audio_tracks_and_accounts_for_sidecar_transfers() {
    let track = SlskdTransfer {
        filename: r"Album\01 Track.FLAC".to_owned(),
        size: 100,
        bytes_transferred: 100,
        state: "Completed, Succeeded".to_owned(),
        ..SlskdTransfer::default()
    };
    let cover = SlskdTransfer {
        filename: r"Album\cover.jpg".to_owned(),
        size: 25,
        bytes_transferred: 25,
        state: "Completed, Succeeded".to_owned(),
        ..SlskdTransfer::default()
    };
    let mut cue = SlskdTransfer {
        filename: "Album/album.cue".to_owned(),
        size: 10,
        bytes_transferred: 5,
        state: "InProgress".to_owned(),
        ..SlskdTransfer::default()
    };
    let handle = TaskHandle::new(
        "peer",
        vec![
            track.filename.clone(),
            cover.filename.clone(),
            cue.filename.clone(),
        ],
    );

    // All audio tracks (1/1) succeeded -> completed immediately even while album.cue is InProgress.
    let finished_audio = aggregate_status(&handle, &[&track, &cover, &cue]);
    assert_eq!(finished_audio.status, "completed");
    assert!(
        !finished_audio.has_active_transfer,
        "in-progress sidecar must not hold finished audio batch active"
    );
    assert_eq!(
        (finished_audio.bytes_downloaded, finished_audio.bytes_total),
        (130, 135)
    );

    cue.state = "Completed, Errored".to_owned();
    let errored_sidecar = aggregate_status(&handle, &[&track, &cover, &cue]);
    assert_eq!(errored_sidecar.status, "completed");
    assert_eq!(
        errored_sidecar.succeeded_filenames,
        [track.filename.clone(), cover.filename.clone()]
    );
    assert_eq!(
        (
            errored_sidecar.files_total,
            errored_sidecar.files_completed,
            errored_sidecar.files_failed
        ),
        (1, 1, 0),
        "total, completed and failed audio tracks"
    );

    // Adding a second audio track that errored reports `partial`.
    let failed_track = SlskdTransfer {
        filename: r"Album\02 Track.FLAC".to_owned(),
        size: 120,
        bytes_transferred: 0,
        state: "Completed, Errored".to_owned(),
        ..SlskdTransfer::default()
    };
    let two_track_handle = TaskHandle::new(
        "peer",
        vec![
            track.filename.clone(),
            failed_track.filename.clone(),
            cover.filename.clone(),
            cue.filename.clone(),
        ],
    );
    let partial = aggregate_status(&two_track_handle, &[&track, &failed_track, &cover, &cue]);
    assert_eq!(partial.status, "partial");
    assert_eq!(
        (
            partial.files_total,
            partial.files_completed,
            partial.files_failed
        ),
        (2, 1, 1)
    );
}

// Locator tests.

/// The locator finds only this transfer's file: the leaf, flat and
/// username layouts, never through traversal or a link, never another
/// peer's same-named leftover, and partial files only by basename inside
/// the incomplete mount.
#[tokio::test]
async fn locator_finds_only_this_transfers_file() {
    let mount = temp_mount("locate");
    std::fs::create_dir_all(mount.join("OK Computer")).expect("leaf dir");
    std::fs::create_dir_all(mount.join("alice").join("deep")).expect("user dir");
    std::fs::write(mount.join("OK Computer").join("01 Track 1.flac"), b"leaf").expect("leaf file");
    std::fs::write(mount.join("flat.flac"), b"flat").expect("flat file");
    std::fs::write(
        mount.join("alice").join("deep").join("buried.flac"),
        b"buried",
    )
    .expect("user file");
    let locator = Locator::new(mount.to_path_buf(), None);

    // Step 1: {mount}/{leaf remote folder}/{filename}.
    let hit = locator
        .locate_file(
            "alice",
            "@@music\\Radiohead - OK Computer\\OK Computer\\01 Track 1.flac",
            None,
        )
        .expect("leaf layout resolves");
    assert!(
        hit.starts_with(mount.canonicalize().expect("mount resolves")),
        "leaf layout"
    );
    assert_eq!(hit.file_name().unwrap(), "01 Track 1.flac", "leaf layout");

    // Step 2: flat layout.
    let hit = locator
        .locate_file("alice", "@@music\\Other\\flat.flac", None)
        .expect("flat layout resolves");
    assert_eq!(hit.file_name().unwrap(), "flat.flac", "flat layout");

    // Step 3: {mount}/{username}/ at any depth.
    let hit = locator
        .locate_file("alice", "@@music\\Other\\buried.flac", None)
        .expect("username layout resolves");
    assert_eq!(hit.file_name().unwrap(), "buried.flac", "username layout");

    // Traversal is refused outright.
    assert_eq!(
        locator.locate_file("alice", "..\\..\\etc\\passwd", None),
        None,
        "traversal"
    );
    assert_eq!(locator.locate_file("alice", "", None), None, "empty name");

    // A link is never followed, even to a file inside the mount: importing
    // through it would remove the other download's file.
    #[cfg(unix)]
    {
        std::fs::create_dir_all(mount.join("Linked")).expect("link dir");
        std::os::unix::fs::symlink(
            mount.join("OK Computer").join("01 Track 1.flac"),
            mount.join("Linked").join("09 Link.flac"),
        )
        .expect("file link");
        std::os::unix::fs::symlink(mount.join("OK Computer"), mount.join("Alias"))
            .expect("folder link");
        assert_eq!(
            locator.locate_file("alice", "@@music\\Linked\\09 Link.flac", None),
            None,
            "file link"
        );
        assert_eq!(
            locator.locate_file("alice", "@@music\\Alias\\01 Track 1.flac", None),
            Some(
                mount
                    .canonicalize()
                    .expect("mount resolves")
                    .join("OK Computer")
                    .join("01 Track 1.flac")
            ),
            "found where it really is, never through the linked folder"
        );

        // Direct alias/fuzzy folder scans must also refuse symlinked leaf
        // folders instead of following them before canonicalization.
        std::fs::create_dir_all(mount.join("RealA")).expect("real a");
        std::fs::create_dir_all(mount.join("RealB")).expect("real b");
        std::fs::write(
            mount.join("RealA").join("01 Caf\u{00e9}.flac"),
            b"bytes-aaaa",
        )
        .expect("real a nfc");
        std::fs::write(
            mount.join("RealB").join("01 Caf\u{00e9}.flac"),
            b"bytes-bbbb",
        )
        .expect("real b nfc");
        std::fs::write(
            mount.join("RealA").join("02 Track_639000000000000001.flac"),
            b"bytes-aaaa",
        )
        .expect("real a fuzzy");
        std::fs::write(
            mount.join("RealB").join("02 Track_639000000000000001.flac"),
            b"bytes-bbbb",
        )
        .expect("real b fuzzy");
        std::os::unix::fs::symlink(mount.join("RealA"), mount.join("LinkedLeaf"))
            .expect("linked leaf");
        assert_eq!(
            locator.locate_file("alice", "@@music\\LinkedLeaf\\01 Cafe\u{0301}.flac", None),
            None,
            "NFC direct folder scan must not follow a symlinked leaf folder"
        );
        assert_eq!(
            locator.locate_file("alice", r"@@music\LinkedLeaf\02 Track.flac", Some(10)),
            None,
            "fuzzy direct folder scan must not follow a symlinked leaf folder"
        );
    }

    // A same-named file with the wrong bytes is another peer's stale
    // leftover, not this transfer (issue #397).
    let mount = temp_mount("sizes");
    std::fs::write(mount.join("stale.flac"), b"tiny").expect("stale file");
    let locator = Locator::new(mount.to_path_buf(), None);
    assert_eq!(
        locator.locate_file("alice", "stale.flac", Some(1_000_000)),
        None,
        "size mismatch"
    );
    // Unknown size keeps the old name-only behavior.
    assert!(
        locator.locate_file("alice", "stale.flac", None).is_some(),
        "unknown size"
    );

    let downloads = temp_mount("downloads");
    let incomplete = temp_mount("incomplete");
    std::fs::create_dir_all(incomplete.join("OK Computer")).expect("album dir");
    std::fs::write(incomplete.join("OK Computer").join("part.flac"), b"partial")
        .expect("partial file");
    let locator = Locator::new(downloads.to_path_buf(), Some(incomplete.to_path_buf()));
    // The incomplete layout is not username-scoped.
    let hit = locator
        .locate_partial("anyone", "@@music\\X\\part.flac", Some(30_000_000))
        .expect("partial resolves");
    assert_eq!(hit.file_name().unwrap(), "part.flac", "partial");
    // No incomplete mount disables the fallback entirely.
    let bare_mount = temp_mount("bare");
    let bare = Locator::new(bare_mount.to_path_buf(), None);
    assert_eq!(
        bare.locate_partial("anyone", "part.flac", Some(1)),
        None,
        "no incomplete mount"
    );

    // The repository looks for a partial file in its incomplete mount.
    let mock = MockSlskd::start().await.expect("mock starts");
    let downloads = temp_mount("repo-downloads");
    let incomplete = temp_mount("repo-incomplete");
    std::fs::write(incomplete.join("stranded.flac"), b"partial").expect("partial file");
    let http = ReqwestSlskdHttp::new(reqwest::Client::new(), &mock.base_url(), MOCK_API_KEY);
    let repo = SlskdRepository::new(
        SlskdClient::new(http),
        &mock.base_url(),
        MOCK_API_KEY,
        downloads.to_path_buf(),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_incomplete_mount(incomplete.to_path_buf());
    let handle = TaskHandle::new("alice", vec!["stranded.flac".to_owned()]);
    let hit = repo
        .locate_partial(&handle, "@@music\\X\\stranded.flac", Some(30_000_000))
        .await
        .expect("partial lookup succeeds")
        .expect("partial resolves");
    assert_eq!(
        hit.file_name().unwrap(),
        "stranded.flac",
        "repository partial"
    );
}

/// The downloads subfolder from settings sits in the volume slskd writes,
/// so slskd's host could swap it for a link to any folder the server can
/// read. Only the admin's root may be a link: a linked subfolder finds
/// nothing and confines nothing, whether a path names it or its target.
#[cfg(unix)]
#[test]
fn a_downloads_subfolder_that_is_a_link_is_refused() {
    use droppedneedle_acquire::landing::DownloadsFolder;
    use droppedneedle_acquire::landing::confine::{Place, place};

    let scratch = temp_mount("subpath-link");
    let real_root = scratch.join("volume");
    let elsewhere = scratch.join("elsewhere");
    std::fs::create_dir_all(real_root.join("complete").join("Album")).expect("subfolder");
    std::fs::create_dir_all(elsewhere.join("Album")).expect("outside folder");
    std::fs::write(real_root.join("complete/Album/01.flac"), b"ours").expect("file");
    std::fs::write(elsewhere.join("Album/01.flac"), b"secret").expect("file");
    // The admin's root may itself be a link.
    let root = scratch.join("root-link");
    std::os::unix::fs::symlink(&real_root, &root).expect("root link");
    let folder = DownloadsFolder::with_subpath(root.clone(), "complete");

    let found = Locator::new(folder.clone(), None)
        .locate_file("alice", "@@music\\Album\\01.flac", None)
        .expect("a real subfolder under a linked root is read");
    assert_eq!(std::fs::read(&found).expect("read"), b"ours");
    assert!(matches!(
        place(
            &root.join("complete/Album/01.flac"),
            std::slice::from_ref(&folder)
        ),
        Place::Inside(_)
    ));

    std::fs::rename(real_root.join("complete"), scratch.join("moved")).expect("move aside");
    std::os::unix::fs::symlink(&elsewhere, real_root.join("complete")).expect("subfolder link");

    assert_eq!(
        Locator::new(folder.clone(), None).locate_file("alice", "@@music\\Album\\01.flac", None),
        None
    );
    for path in [
        root.join("complete/Album/01.flac"),
        real_root.join("complete/Album/01.flac"),
        elsewhere.join("Album/01.flac"),
    ] {
        assert_eq!(
            place(&path, std::slice::from_ref(&folder)),
            Place::Outside,
            "{}",
            path.display()
        );
    }
    assert_eq!(
        std::fs::read(elsewhere.join("Album/01.flac")).expect("kept"),
        b"secret"
    );
}

// A failover walks every peer: each attempt takes the best group the task
// has not tried yet, even as failed peers are blocklisted and the search
// result shrinks, so no candidate is skipped.
#[tokio::test]
async fn failover_walks_every_peer() {
    use droppedneedle_acquire::downloads::state::AttemptState;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = std::sync::Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(
                &NewTask {
                    id: "t1".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )
        })
        .await
        .expect("task seeds");
    let source = SlskdSource::new(
        std::sync::Arc::new(repository(&mock)),
        journal.clone(),
        no_targets(&journal).await,
    );

    let mut peers: Vec<String> = Vec::new();
    for index in 0..10 {
        let Ok(handle) = source.enqueue("t1", index).await else {
            break;
        };
        let json = serde_json::to_string(&handle).expect("handle encodes");
        let attempt = format!("t1-a{index}");
        let (user, files) = (handle.username.clone(), handle.filenames.clone());
        journal
            .run("test.fail", move |store| {
                store.insert_attempt(
                    &attempt,
                    "t1",
                    "soulseek",
                    index,
                    "",
                    &json,
                    AttemptState::Complete,
                    1.0,
                )?;
                // The worker blocklists a failed peer's files.
                for file in &files {
                    store.record_quarantine(
                        "soulseek",
                        &droppedneedle_acquire::downloads::quarantine::canonical_soulseek_identity(
                            &format!("{user}/{file}"),
                        ),
                        "failed",
                        None,
                        None,
                        1.0e12,
                        86_400.0,
                    )?;
                }
                Ok(())
            })
            .await
            .expect("attempt records");
        peers.push(handle.username);
    }
    let mut distinct = peers.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        peers.len(),
        "no peer is tried twice: {peers:?}"
    );
    // Charlie's 128 kbps MP3 is below the default band, so it is never
    // offered; every other canned peer is tried.
    assert_eq!(
        distinct,
        ["alice", "bob"],
        "every peer in the band is tried"
    );
}

/// slskd answers an enqueue for an offline peer with 500 and "User <name>
/// appears to be offline" while it is itself fine (#882). That peer is
/// passed over for the next folder of the same search, with no new
/// search. Only when every peer is offline does the task wait as for an
/// outage, and never fail as having no source.
#[tokio::test]
async fn an_offline_peer_passes_to_the_next_folder() {
    use droppedneedle_acquire::downloads::sources::SourceError;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let repo = std::sync::Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone()));
    mock.set_offline_peers(&["alice"]);
    let err = repo
        .enqueue(&[EnqueueFile {
            username: "alice".to_owned(),
            filename: "a.flac".to_owned(),
            size: 10,
        }])
        .await
        .expect_err("alice is offline");
    assert!(matches!(err, ClientError::PeerOffline { .. }), "{err:?}");
    mock.set_offline_peers(&[]);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = std::sync::Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(
                &NewTask {
                    id: "t1".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Massive Attack".to_owned(),
                    album_title: "Blue Lines".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )
        })
        .await
        .expect("task seeds");
    let source = SlskdSource::new(repo, journal.clone(), no_targets(&journal).await);
    let first = source.enqueue("t1", 0).await.expect("enqueues");
    let best = first.username.clone();

    mock.set_offline_peers(&[best.as_str()]);
    // Expire the 5-minute search cache so the next enqueue runs one live
    // search and passes over the offline peer within that same search.
    clock.advance(6 * 60 * 1_000);
    let searches = mock.search_texts().len();
    let next = source.enqueue("t1", 0).await.expect("takes the next peer");
    assert_ne!(next.username, best, "the offline peer is passed over");
    // Each attempt gets its own job name, which keys the paths its landing
    // stores for cleanup.
    assert!(first.job_name.starts_with("slskd-"), "{}", first.job_name);
    assert!(next.job_name.starts_with("slskd-"), "{}", next.job_name);
    assert_ne!(first.job_name, next.job_name, "each attempt is named apart");
    assert_eq!(
        mock.search_texts().len(),
        searches + 1,
        "one search serves both peers"
    );

    // Charlie's 128 kbps MP3 is below the default band, so alice and bob
    // are the only peers offered.
    mock.set_offline_peers(&["alice", "bob"]);
    let err = source
        .enqueue("t1", 0)
        .await
        .expect_err("every peer is offline");
    assert!(matches!(err, SourceError::Unavailable(_)), "{err:?}");
}

/// A refill matched by file name (no tracklist) whose best peer is offline
/// and whose next folder holds none of the missing tracks waits as for an
/// outage. Answering "no source" would end the task while the offline peer
/// still has the track.
#[tokio::test]
async fn a_refill_past_an_offline_peer_waits_rather_than_ends() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::downloads::sources::SourceError;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    // Both folders are whole albums; only "best" holds track 2, and "zed"
    // ranks after it on its queue.
    let mut zed = album_peer("zed", "flac");
    zed["queueLength"] = 5.into();
    zed["files"][1]["filename"] = "@@music\\Artist\\Album\\03 Gamma.flac".into();
    mock.script_responses(vec![album_peer("best", "flac"), zed]);
    mock.set_offline_peers(&["best"]);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    seed_album_task(&journal, "t1").await;
    journal
        .run("test.landing", |store| {
            store.record_import_decision(&ImportDecisionRow {
                task_id: "t1".to_owned(),
                outcome: ImportOutcome::Partial,
                files_imported: 1,
                checks_json: "[]".to_owned(),
                missing_positions: "[[1,2]]".to_owned(),
                decided_at: 1_000.0,
                ..Default::default()
            })
        })
        .await
        .expect("short landing records");
    let source = SlskdSource::new(
        Arc::new(repository(&mock)),
        journal.clone(),
        no_targets(&journal).await,
    );

    let err = source
        .enqueue("t1", 0)
        .await
        .expect_err("the only peer with track 2 is offline");
    assert!(matches!(err, SourceError::Unavailable(_)), "{err:?}");
}

/// A folder a landing turned down as the wrong album comes back from
/// another peer with the same files (names and sizes). That copy would end
/// the same way, so it is passed over for a different folder, and with no
/// other folder the task ends with no source (#897).
#[tokio::test]
async fn a_wrong_album_copy_from_another_peer_is_passed_over() {
    use droppedneedle_acquire::downloads::sources::SourceError;
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    // "other" differs in one file's size and ranks after "twin" on its queue.
    let mut other = album_peer("other", "flac");
    other["queueLength"] = 5.into();
    other["files"][1]["size"] = 31_000_000.into();
    mock.script_responses(vec![album_peer("twin", "flac"), other]);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    seed_album_task(&journal, "t1").await;
    seed_album_task(&journal, "t2").await;
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let source = SlskdSource::new(
        Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone())),
        journal.clone(),
        no_targets(&journal).await,
    );

    let control = source.enqueue("t1", 0).await.expect("enqueues");
    assert_eq!(
        control.username, "twin",
        "with nothing turned down, twin ranks first"
    );

    // An earlier task fetched the same files from "first", and its landing
    // turned them down as the wrong album; the worker blocklisted them.
    turn_down_as_wrong_album(&journal, control.filenames).await;

    let handle = source.enqueue("t2", 0).await.expect("enqueues");
    assert_eq!(handle.username, "other", "twin holds the turned-down copy");

    clock.advance(6 * 60 * 1_000);
    mock.script_responses(vec![album_peer("twin", "flac")]);
    let err = source
        .enqueue("t2", 0)
        .await
        .expect_err("only the turned-down copy is left");
    assert!(
        matches!(
            &err,
            SourceError::Rejected {
                reason: Reason::NoSource,
                ..
            }
        ),
        "{err:?}"
    );
}

/// The search review's own pick of that copy from another peer is passed
/// over the same way, for the next folder of a fresh search. A person's
/// pick of it is asked as it is.
#[tokio::test]
async fn a_wrong_album_copy_the_search_review_took_is_passed_over() {
    use droppedneedle_acquire::search_jobs::candidates::Pin;
    use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    let mut other = album_peer("other", "flac");
    other["queueLength"] = 5.into();
    other["files"][1]["size"] = 31_000_000.into();
    mock.script_responses(vec![album_peer("twin", "flac"), other]);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    for task in ["t1", "t2", "t3"] {
        seed_album_task(&journal, task).await;
    }
    let source = SlskdSource::new(
        Arc::new(repository(&mock)),
        journal.clone(),
        no_targets(&journal).await,
    );
    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let candidates = source.search(&target).await.expect("search runs");
    let Pin::Soulseek {
        username, files, ..
    } = &candidates[0].pin
    else {
        panic!("a Soulseek folder comes first: {:?}", candidates[0].pin);
    };
    assert_eq!(username, "twin");
    let filenames = files.iter().map(|file| file.filename.clone()).collect();
    let jobs = JobStore::new(journal.db().clone());
    jobs.insert(NewJob {
        id: "job-1".to_owned(),
        user_id: "u1".to_owned(),
        artist_name: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        year: None,
        release_group_mbid: Some("33333333-3333-4333-8333-333333333333".to_owned()),
        release_mbid: None,
    })
    .await
    .expect("job inserts");
    let payload = JobPayload {
        candidates,
        ..JobPayload::default()
    };
    jobs.finish("job-1", JobStatus::Completed, payload, None)
        .await
        .expect("job finishes");
    turn_down_as_wrong_album(&journal, filenames).await;
    for (task, person) in [("t2", false), ("t3", true)] {
        journal
            .run("test.link", move |store| {
                store.link_candidate(task, "soulseek", Some("twin"), "job-1", 0, person, 1.0)
            })
            .await
            .expect("pick links");
    }

    let review = source.enqueue("t2", 0).await.expect("enqueues");
    assert_eq!(review.username, "other", "twin holds the turned-down copy");
    let picked = source.enqueue("t3", 0).await.expect("enqueues");
    assert_eq!(picked.username, "twin", "a person's pick is asked as it is");
}

/// A copy this task's own landing held as a weak match is passed over for
/// another peer's folder with the same files, as a wrong-album copy is. A
/// weak match depends on the edition a task checks, so another task for the
/// same album still gets that folder, and a hold for another reason passes
/// nothing over (#897).
#[tokio::test]
async fn a_weak_match_copy_is_passed_over_by_its_own_task_only() {
    use droppedneedle_acquire::downloads::landing_rows::ImportOutcome;
    use droppedneedle_acquire::downloads::sources::SourceError;
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    // "other" differs in one file's size and ranks after "twin" on its queue.
    let mut other = album_peer("other", "flac");
    other["queueLength"] = 5.into();
    other["files"][1]["size"] = 31_000_000.into();
    mock.script_responses(vec![album_peer("twin", "flac"), other]);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    for task in ["t0", "t1", "t2", "t3"] {
        seed_album_task(&journal, task).await;
    }
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let source = SlskdSource::new(
        Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone())),
        journal.clone(),
        no_targets(&journal).await,
    );

    let control = source.enqueue("t0", 0).await.expect("enqueues");
    assert_eq!(
        control.username, "twin",
        "with nothing held, twin ranks first"
    );

    // Task t1's landing held the same files from "first" as a weak match;
    // the worker blocklisted them.
    turn_down(
        &journal,
        "t1",
        control.filenames.clone(),
        ImportOutcome::Held,
        Reason::WeakMatch,
    )
    .await;
    // Task t3's landing held the same files for another reason, which says
    // nothing about the next copy.
    turn_down(
        &journal,
        "t3",
        control.filenames,
        ImportOutcome::Held,
        Reason::TagMismatch,
    )
    .await;

    let handle = source.enqueue("t1", 0).await.expect("enqueues");
    assert_eq!(handle.username, "other", "twin holds t1's weak-match copy");
    let elsewhere = source.enqueue("t2", 0).await.expect("enqueues");
    assert_eq!(
        elsewhere.username, "twin",
        "another task checks its own editions, so it asks twin"
    );

    let other_hold = source.enqueue("t3", 0).await.expect("enqueues");
    assert_eq!(
        other_hold.username, "twin",
        "only a weak match passes a copy over"
    );

    // Expire the 5-minute search cache so the next enqueue searches again.
    clock.advance(6 * 60 * 1_000);
    mock.script_responses(vec![album_peer("twin", "flac")]);
    let err = source
        .enqueue("t1", 0)
        .await
        .expect_err("only the weak-match copy is left");
    assert!(
        matches!(
            &err,
            SourceError::Rejected {
                reason: Reason::NoSource,
                ..
            }
        ),
        "{err:?}"
    );
}

/// Records that task t1 fetched `filenames` from peer "first" and its
/// landing turned them down as the wrong album, blocklisting each file.
async fn turn_down_as_wrong_album(journal: &Journal, filenames: Vec<String>) {
    use droppedneedle_acquire::downloads::landing_rows::ImportOutcome;
    use droppedneedle_acquire::reason::Reason;

    turn_down(
        journal,
        "t1",
        filenames,
        ImportOutcome::Rejected,
        Reason::WrongAlbum,
    )
    .await;
}

/// Records that task `task` fetched `filenames` from peer "first" and its
/// landing ended with `outcome` for `reason`, blocklisting each file.
async fn turn_down(
    journal: &Journal,
    task: &str,
    filenames: Vec<String>,
    outcome: droppedneedle_acquire::downloads::landing_rows::ImportOutcome,
    reason: droppedneedle_acquire::reason::Reason,
) {
    use droppedneedle_acquire::downloads::landing_rows::ImportDecisionRow;
    use droppedneedle_acquire::downloads::quarantine::canonical_soulseek_identity;
    use droppedneedle_acquire::downloads::state::AttemptState;

    let first = SourceHandle {
        username: "first".to_owned(),
        sizes: vec![30_000_000; filenames.len()],
        filenames,
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let json = serde_json::to_string(&first).expect("handle encodes");
    let task = task.to_owned();
    let attempt = format!("{task}-a9");
    journal
        .run("test.rejected", move |store| {
            store.insert_attempt(
                &attempt,
                &task,
                "soulseek",
                0,
                "",
                &json,
                AttemptState::Complete,
                1.0,
            )?;
            store.record_import_decision(&ImportDecisionRow {
                task_id: task.clone(),
                attempt_id: Some(attempt.clone()),
                outcome,
                reason_code: Some(reason),
                checks_json: "[]".to_owned(),
                missing_positions: "[]".to_owned(),
                decided_at: 1_000.0,
                ..Default::default()
            })?;
            for file in &first.filenames {
                store.record_quarantine(
                    "soulseek",
                    &canonical_soulseek_identity(&format!("first/{file}")),
                    "verify_failed",
                    None,
                    Some("33333333-3333-4333-8333-333333333333"),
                    1.0e12,
                    86_400.0,
                )?;
            }
            Ok(())
        })
        .await
        .expect("rejection records");
}

/// When every album rung finds nothing, the artist-only rungs ask slskd
/// for at most 30 peers and 2,000 files and the album rungs for slskd's own
/// limits, and every search is deleted once read, so none piles up in
/// slskd's search database (#735).
#[tokio::test]
async fn artist_only_rungs_ask_for_less_and_every_search_is_deleted() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    mock.script_responses(Vec::new());
    mock.script_query("Cave", vec![album_peer("someone", "flac")]);
    let found = repo
        .search_album("Cave", "Some Album", None)
        .await
        .expect("search runs");
    assert!(!found.is_empty(), "the artist-only rung answers");

    let artist_only = slskd::artist_only_queries("Cave");
    let texts = mock.search_texts();
    assert_eq!(texts.last().map(String::as_str), Some("Cave"), "{texts:?}");
    for (text, limits) in texts.iter().zip(mock.search_limits()) {
        let expected = artist_only.contains(text).then_some((30, 2_000));
        assert_eq!(limits, expected, "{text}");
    }
    assert_eq!(mock.deleted_searches(), texts.len(), "every search deleted");
}

/// An slskd whose searches never complete, counting the searches started
/// and deleted.
#[derive(Clone, Default)]
struct OpenSearchHttp {
    started: Arc<AtomicUsize>,
    deleted: Arc<AtomicUsize>,
}

const OPEN_SEARCH: &[u8] = br#"{"id": "s1", "state": "InProgress", "isComplete": false}"#;

impl SlskdHttp for OpenSearchHttp {
    async fn get(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
        let body = if path.last() == Some(&"responses") {
            b"[]".to_vec()
        } else {
            OPEN_SEARCH.to_vec()
        };
        Ok(HttpReply {
            status: 200,
            retry_after: None,
            body,
        })
    }
    async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(HttpReply {
            status: 200,
            retry_after: None,
            body: OPEN_SEARCH.to_vec(),
        })
    }
    async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
        self.deleted.fetch_add(1, Ordering::SeqCst);
        Ok(HttpReply {
            status: 204,
            retry_after: None,
            body: Vec::new(),
        })
    }
}

/// A search slskd has not finished by the deadline still salvages responses
/// and deletes the search record so timed-out searches do not accumulate in
/// slskd's search database.
#[tokio::test(start_paused = true)]
async fn a_search_still_running_salvages_and_is_deleted() {
    let http = OpenSearchHttp::default();
    let repo = SlskdRepository::new(
        SlskdClient::new(http.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-unused-open-search"),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );

    let found = repo
        .search_track("Cave", "Song", None)
        .await
        .expect("a search that runs out of time is not an error");

    assert!(found.is_empty());
    let started = http.started.load(Ordering::SeqCst);
    assert!(started > 0, "searches started");
    assert_eq!(
        http.deleted.load(Ordering::SeqCst),
        started,
        "every timed-out search is deleted after salvage"
    );
}

// Quality policy at the pick, through the production client builder.

/// A complete two-track album folder: FLAC or APE at 16-bit, or MP3 at 320 kbps.
fn album_peer(username: &str, extension: &str) -> serde_json::Value {
    let files: Vec<serde_json::Value> = ["Alpha", "Beta"]
        .iter()
        .enumerate()
        .map(|(index, title)| {
            let mut file = serde_json::json!({
                "filename": format!("@@music\\Artist\\Album\\0{} {title}.{extension}", index + 1),
                "size": 30_000_000, "extension": extension, "length": 200 + index,
            });
            if matches!(extension, "flac" | "ape") {
                file["bitDepth"] = 16.into();
                file["sampleRate"] = 44_100.into();
            } else {
                file["bitRate"] = 320.into();
            }
            file
        })
        .collect();
    serde_json::json!({"username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
        "queueLength": 0, "fileCount": files.len(), "lockedFileCount": 0,
        "files": files, "lockedFiles": [], "token": 1})
}

#[tokio::test]
async fn album_search_finds_the_same_title_with_different_punctuation() {
    use droppedneedle_acquire::downloads::plan::ExpectedTrack;
    use droppedneedle_acquire::target::soulseek::choose;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(Vec::new());
    let neutral = "Artist Album 1959 1986";
    mock.script_query(neutral, vec![album_peer("copy", "flac")]);
    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album 1959–1986".to_owned(),
        release_group_mbid: String::new(),
        year: Some(2024),
        tracklist: ["Alpha", "Beta"]
            .into_iter()
            .enumerate()
            .map(|(index, title)| ExpectedTrack {
                disc_number: 1,
                track_number: index as i64 + 1,
                duration_seconds: Some(200.0 + index as f64),
                title: Some(title.to_owned()),
                recording_mbid: None,
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect(),
        barcode: None,
        wanted: vec![],
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };

    let result = choose(&repository(&mock), &target, |_| true).await;
    let queries = mock.search_texts();
    let choice = result.unwrap_or_else(|reason| panic!("{reason:?}; queries: {queries:?}"));
    assert_eq!(choice[0].pick.coverage, 2);
    assert_eq!(
        queries,
        ["Artist Album 1959–1986", "*rtist Album 1959–1986", neutral]
    );
}

/// A saved policy keeping one tier, with a one-entry recipe, each source
/// grabbing its own best guess (no search review).
fn one_tier_policy(tier: &str, format: RecipeFormat, quality: RecipeQuality) -> KernelPolicy {
    KernelPolicy {
        quality_min: tier.to_owned(),
        quality_max: tier.to_owned(),
        quality_cutoff: tier.to_owned(),
        quality_recipe: vec![QualityRecipeEntry {
            format,
            quality,
            min_bitrate_kbps: (format == RecipeFormat::Mp3).then_some(320),
            max_bitrate_kbps: None,
            bit_depth: None,
            sample_rate_hz: None,
        }],
        search_review: "off".to_owned(),
        ..KernelPolicy::default()
    }
}

/// The peer the worker enqueued `task_id` from.
async fn enqueued_peer(journal: &Journal, task_id: &str) -> String {
    let handles = journal
        .read_source_handles(task_id, &SourceTag::Soulseek)
        .await
        .expect("handles read");
    assert_eq!(handles.len(), 1, "one enqueue: {handles:?}");
    let handle: SourceHandle = serde_json::from_str(&handles[0]).expect("handle decodes");
    handle.username
}

async fn seed_album_task(journal: &Journal, task_id: &'static str) {
    journal
        .run("test.seed", move |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Artist".to_owned(),
                    album_title: "Album".to_owned(),
                    release_group_mbid: "33333333-3333-4333-8333-333333333333".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_000.0,
            )
        })
        .await
        .expect("task seeds");
}

// Under a saved MP3-only policy the worker fetches the MP3 folder and a
// search offers the FLAC one only last, as outside the settings. A
// FLAC-only policy saved afterwards
// steers the next search, with no restart.
#[tokio::test]
async fn soulseek_picks_follow_the_saved_quality_policy() {
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![
        album_peer("lossless", "flac"),
        album_peer("lossy", "mp3"),
    ]);
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd connection saves");
    settings
        .save_blocking(one_tier_policy(
            "mp3_320",
            RecipeFormat::Mp3,
            RecipeQuality::Kbps320Plus,
        ))
        .expect("an MP3-only policy saves");

    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let (worker, _) = worker_over(
        &db,
        journal.clone(),
        &settings,
        dir.join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };

    seed_album_task(&journal, "task-mp3-only").await;
    worker.run_once(1).await;
    assert_eq!(enqueued_peer(&journal, "task-mp3-only").await, "lossy");
    let sources = worker.sources_now();
    let offered: Vec<(String, bool)> = sources[0]
        .search(&target)
        .await
        .expect("search runs")
        .into_iter()
        .filter_map(|candidate| {
            let refused = candidate.is_refused();
            candidate.view.username.map(|peer| (peer, refused))
        })
        .collect();
    assert_eq!(
        offered,
        [("lossy".to_owned(), false), ("lossless".to_owned(), true)],
        "the FLAC folder is offered last, as outside the settings"
    );

    settings
        .save_blocking(one_tier_policy(
            "lossless",
            RecipeFormat::Flac,
            RecipeQuality::Cd,
        ))
        .expect("a FLAC-only policy saves");
    seed_album_task(&journal, "task-flac-only").await;
    worker.run_once(2).await;
    assert_eq!(enqueued_peer(&journal, "task-flac-only").await, "lossless");
}

// A file counts as audio only when the landing can read it. APE has no
// reader there, so an APE folder is never offered, alone or beside a FLAC
// folder of the same album.
#[tokio::test]
async fn soulseek_counts_only_readable_files_as_audio() {
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let source = SlskdSource::new(
        Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone())),
        journal.clone(),
        no_targets(&journal).await,
    );
    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };

    mock.script_responses(vec![
        album_peer("monkeys", "ape"),
        album_peer("lossless", "flac"),
    ]);
    let offered: Vec<String> = source
        .search(&target)
        .await
        .expect("search runs")
        .into_iter()
        .filter_map(|candidate| candidate.view.username)
        .collect();
    assert_eq!(offered, ["lossless"], "the APE folder is not offered");

    clock.advance(6 * 60 * 1_000);
    mock.script_responses(vec![album_peer("monkeys", "ape")]);
    let offered = source.search(&target).await.expect("search runs");
    assert!(offered.is_empty(), "an APE-only folder is never offered");
}

/// A slskd logged out of the Soulseek network answers, but every search
/// finds nothing. That is slskd being away, not the music missing: a
/// search that finds nothing answers unavailable, so the task waits
/// instead of failing as "no source", and the status says why. Logged in,
/// a search that finds nothing is just empty.
#[tokio::test]
async fn a_logged_out_slskd_is_away_not_empty() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    mock.script_responses(Vec::new());
    let found = repo
        .search_album("Radiohead", "OK Computer", Some(1997))
        .await
        .expect("logged in, nothing found is an answer");
    assert!(found.is_empty());
    assert!(repo.health_check().await.ok);

    mock.log_out(true);
    let err = repo
        .search_album("Radiohead", "OK Computer", Some(1997))
        .await
        .expect_err("logged out");
    assert!(matches!(err, ClientError::Unavailable { .. }), "{err:?}");
    let err = repo
        .search_track("Radiohead", "Airbag", None)
        .await
        .expect_err("logged out");
    assert!(matches!(err, ClientError::Unavailable { .. }), "{err:?}");
    let health = repo.health_check().await;
    assert!(!health.ok, "a logged-out slskd is not ready");
    assert!(
        health
            .message
            .contains("not logged in to the Soulseek network"),
        "{}",
        health.message
    );
}

/// While its Soulseek server connection is down, slskd refuses searches
/// and enqueues with 409 "must be connected and logged in", even while
/// `/application` still says it is logged in. That is slskd being away:
/// both answer unavailable, so the task waits instead of failing as "no
/// source".
#[tokio::test]
async fn a_slskd_refusing_while_disconnected_is_away() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    let files = [EnqueueFile {
        username: "alice".to_owned(),
        filename: "a.flac".to_owned(),
        size: 10,
    }];
    for state in ["Disconnected", "Disconnecting", "Connected, LoggingIn"] {
        mock.refuse_while(Some(state));
        let err = repo
            .search_album("Radiohead", "OK Computer", Some(1997))
            .await
            .expect_err("search refused");
        assert!(
            matches!(err, ClientError::Unavailable { .. }),
            "{state}: {err:?}"
        );
        let err = repo.enqueue(&files).await.expect_err("enqueue refused");
        assert!(
            matches!(err, ClientError::Unavailable { .. }),
            "{state}: {err:?}"
        );
    }
    mock.refuse_while(None);
    repo.enqueue(&files)
        .await
        .expect("connected again, it enqueues");
}

/// If `/api/v0/application` fails or omits `server` after an empty search,
/// the search still answers empty instead of failing or looping in backoff.
#[tokio::test]
async fn empty_search_degrades_to_empty_when_application_check_fails() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OverrideApplication {
        inner: ReqwestSlskdHttp,
        reply: HttpReply,
        application_calls: Arc<AtomicUsize>,
    }

    impl SlskdHttp for OverrideApplication {
        async fn get(&self, path: &[&str], query: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            if path == ["application"] {
                self.application_calls.fetch_add(1, Ordering::SeqCst);
                return Ok(self.reply.clone());
            }
            self.inner.get(path, query).await
        }

        async fn post(&self, path: &[&str], body: Vec<u8>) -> Result<HttpReply, HttpFault> {
            self.inner.post(path, body).await
        }

        async fn delete(
            &self,
            path: &[&str],
            query: &[(&str, &str)],
        ) -> Result<HttpReply, HttpFault> {
            self.inner.delete(path, query).await
        }
    }

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(Vec::new());
    let mount = std::env::temp_dir().join(format!("slskd-unused-{}", std::process::id()));

    for (label, status, body) in [
        ("404", 404, b"not found".as_slice()),
        ("500", 500, b"internal error".as_slice()),
        (
            "missing server",
            200,
            br#"{"version": {"current": "0.25.1.0"}}"#.as_slice(),
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let transport = OverrideApplication {
            inner: ReqwestSlskdHttp::new(reqwest::Client::new(), &mock.base_url(), MOCK_API_KEY),
            reply: HttpReply {
                status,
                retry_after: None,
                body: body.to_vec(),
            },
            application_calls: calls.clone(),
        };
        let repo = SlskdRepository::new(
            SlskdClient::new(transport),
            &mock.base_url(),
            MOCK_API_KEY,
            mount.clone(),
            test_policy(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        );
        let found = repo
            .search_album("Radiohead", "OK Computer", Some(1997))
            .await
            .unwrap_or_else(|err| panic!("{label}: expected Ok(empty), got {err:?}"));
        assert!(found.is_empty(), "{label}: search should be empty");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{label}: login check ran once"
        );
        if status == 200 {
            assert!(repo.health_check().await.ok, "{label}: health stays ok");
        }
    }
}

/// A peer's answer can list every file twice. slskd refuses an enqueue
/// that names a file twice (500 "Two or more files in request are
/// duplicated"), and a task that read that as slskd being away kept
/// picking the same copy. Each file goes once, whether the repeat came
/// with the search or reaches the enqueue some other way.
#[tokio::test]
async fn a_file_a_peer_lists_twice_is_enqueued_once() {
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = repository(&mock);
    let twice = |filename: &str| EnqueueFile {
        username: "alice".to_owned(),
        filename: filename.to_owned(),
        size: 10,
    };
    let handle = repo
        .enqueue(&[twice("a.flac"), twice("b.flac"), twice("a.flac")])
        .await
        .expect("a repeated name is sent once");
    assert_eq!(handle.filenames, ["a.flac", "b.flac"]);

    let mut peer = album_peer("echo", "flac");
    let files = peer["files"].as_array().cloned().expect("files");
    peer["files"] = serde_json::Value::Array([files.clone(), files].concat());
    mock.script_responses(vec![peer]);
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd connection saves");
    settings
        .save_blocking(one_tier_policy(
            "lossless",
            RecipeFormat::Flac,
            RecipeQuality::Cd,
        ))
        .expect("a FLAC policy saves");
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let (worker, _) = worker_over(
        &db,
        journal.clone(),
        &settings,
        dir.join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    seed_album_task(&journal, "task-twice").await;
    worker.run_once(1).await;
    assert_eq!(enqueued_peer(&journal, "task-twice").await, "echo");
}

#[test]
fn enqueue_response_decodes_camelcase_and_pascalcase_filenames() {
    let body = serde_json::json!({
        "enqueued": [{"Filename": "Share\\Album\\a.flac"}],
        "failed": [{"filename": "Share\\Album\\b.flac"}],
    });
    let response: slskd::SlskdEnqueueResponse =
        serde_json::from_value(body).expect("camelCase enqueue response decodes");
    let accepted = slskd::repository::accepted_filenames(
        &response,
        &[
            "Share\\Album\\a.flac".to_owned(),
            "Share\\Album\\b.flac".to_owned(),
        ],
    );
    assert_eq!(accepted, vec!["Share\\Album\\a.flac".to_owned()]);
}

#[test]
fn transfer_recency_uses_subsecond_max_timestamp_and_attempts() {
    let t_old: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-1",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 100,
        "state": "Completed, Succeeded",
        "requestedAt": "2026-02-19T13:04:05.100Z",
        "endedAt": "2026-02-19T13:04:05.200Z",
        "attempts": 1
    }))
    .expect("t_old");
    let t_new: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-2",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 100,
        "state": "Completed, Errored",
        "requestedAt": "2026-02-19T13:04:05.100Z",
        "endedAt": "2026-02-19T13:04:05.800Z",
        "attempts": 1
    }))
    .expect("t_new");
    let handle = TaskHandle::new("peer", vec!["Album\\01.flac".to_owned()]);
    // Newer sub-second endedAt wins even when listed before the older record.
    let status = aggregate_status(&handle, &[&t_new, &t_old]);
    assert_eq!(status.status, "failed", "newer endedAt must win");
    assert_eq!(status.bytes_total, 100, "bytes_total uses latest only");

    // Higher attempts breaks exact timestamp ties even when listed first.
    let a2: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-a2",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 100,
        "state": "Completed, Succeeded",
        "requestedAt": "2026-02-19T13:04:05.500Z",
        "attempts": 2
    }))
    .expect("a2");
    let a1: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-a1",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 0,
        "state": "Completed, Errored",
        "requestedAt": "2026-02-19T13:04:05.500Z",
        "attempts": 1
    }))
    .expect("a1");
    let tie = aggregate_status(&handle, &[&a2, &a1]);
    assert_eq!(tie.status, "completed", "higher attempts wins tie");

    // Bare "Completed": full size -> completed; short size -> failed.
    let bare_full: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-bf",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 100,
        "state": "Completed"
    }))
    .expect("bare_full");
    assert_eq!(aggregate_status(&handle, &[&bare_full]).status, "completed");

    let bare_short: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-bs",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 40,
        "state": "Completed"
    }))
    .expect("bare_short");
    assert_eq!(aggregate_status(&handle, &[&bare_short]).status, "failed");

    // Empty latest with populated handle.sizes MUST keep bytes_total == 0 (never latch materialization).
    let sized_handle = TaskHandle::new(
        "peer",
        vec!["Album\\01.flac".to_owned(), "Album\\02.flac".to_owned()],
    )
    .with_sizes(vec![100, 200]);
    let unmaterialized = aggregate_status(&sized_handle, &[]);
    assert_eq!(unmaterialized.bytes_total, 0);
    assert_eq!(unmaterialized.bytes_downloaded, 0);

    // Once at least one transfer materializes, bytes_total uses latest + handle.sizes fallback.
    let partial_mat: SlskdTransfer = serde_json::from_value(serde_json::json!({
        "id": "t-p1",
        "username": "peer",
        "filename": "Album\\01.flac",
        "size": 100,
        "bytesTransferred": 50,
        "state": "InProgress"
    }))
    .expect("partial_mat");
    let materialized = aggregate_status(&sized_handle, &[&partial_mat]);
    assert_eq!(materialized.bytes_total, 300);
    assert_eq!(materialized.bytes_downloaded, 50);
}

#[tokio::test]
async fn get_status_recovers_removed_transfers_within_attempt_window_and_ignores_ancient_removed() {
    struct RemovedHttp {
        live_files: Vec<serde_json::Value>,
        all_files: Vec<serde_json::Value>,
        include_removed_calls: Arc<AtomicUsize>,
    }

    impl SlskdHttp for RemovedHttp {
        async fn get(
            &self,
            _path: &[&str],
            query: &[(&str, &str)],
        ) -> Result<HttpReply, HttpFault> {
            let include_removed = query
                .iter()
                .any(|(k, v)| *k == "includeRemoved" && *v == "true");
            if include_removed {
                self.include_removed_calls.fetch_add(1, Ordering::SeqCst);
            }
            let files = if include_removed {
                &self.all_files
            } else {
                &self.live_files
            };
            let body = serde_json::to_vec(&serde_json::json!({
                "username": "peer",
                "directories": [{
                    "directory": "Album",
                    "files": files
                }]
            }))
            .expect("body");
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body,
            })
        }

        async fn post(&self, _path: &[&str], _body: Vec<u8>) -> Result<HttpReply, HttpFault> {
            unreachable!("post unused")
        }

        async fn delete(
            &self,
            _path: &[&str],
            _query: &[(&str, &str)],
        ) -> Result<HttpReply, HttpFault> {
            unreachable!("delete unused")
        }
    }

    // Attempt enqueued at 2026-02-19T13:04:05.000Z = 1_771_506_245_000 ms.
    const ENQUEUED_MS: i64 = 1_771_506_245_000;
    let mount = std::env::temp_dir().join(format!("slskd-unused-{}", std::process::id()));

    // Case 1: Full batch removed within window (e.g. slskd auto-cleared 2/2 tracks) -> completed.
    let calls = Arc::new(AtomicUsize::new(0));
    let repo = SlskdRepository::new(
        SlskdClient::new(RemovedHttp {
            live_files: vec![],
            all_files: vec![
                serde_json::json!({
                    "id": "r1", "username": "peer", "filename": "Album\\01.flac",
                    "size": 100, "bytesTransferred": 100, "state": "Completed, Succeeded",
                    "endedAt": "2026-02-19T13:04:10.000Z", "removed": true
                }),
                serde_json::json!({
                    "id": "r2", "username": "peer", "filename": "Album\\02.flac",
                    "size": 120, "bytesTransferred": 120, "state": "Completed, Succeeded",
                    "endedAt": "2026-02-19T13:04:12.000Z", "removed": true
                }),
            ],
            include_removed_calls: calls.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount.clone(),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let handle = TaskHandle::new(
        "peer",
        vec!["Album\\01.flac".to_owned(), "Album\\02.flac".to_owned()],
    )
    .with_sizes(vec![100, 120])
    .with_enqueued_at_ms(Some(ENQUEUED_MS));
    let status = repo.get_status(&handle).await.expect("status");
    assert_eq!(status.status, "completed");
    assert_eq!(status.files_completed, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Case 2: Split batch (1 recent removed + 1 skewed live transfer from 2 hours ago) ->
    // live transfer is NEVER dropped by the 60s window, recent removed merges -> completed.
    let calls = Arc::new(AtomicUsize::new(0));
    let live_skewed = serde_json::json!({
        "id": "live-skew", "username": "peer", "filename": "Album\\02.flac",
        "size": 120, "bytesTransferred": 120, "state": "Completed, Succeeded",
        "endedAt": "2026-02-19T11:00:00.000Z", "removed": false
    });
    let removed_recent = serde_json::json!({
        "id": "rem-recent", "username": "peer", "filename": "Album\\01.flac",
        "size": 100, "bytesTransferred": 100, "state": "Completed, Succeeded",
        "endedAt": "2026-02-19T13:04:10.000Z", "removed": true
    });
    let repo = SlskdRepository::new(
        SlskdClient::new(RemovedHttp {
            live_files: vec![live_skewed.clone()],
            all_files: vec![live_skewed, removed_recent],
            include_removed_calls: calls.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount.clone(),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let split = repo.get_status(&handle).await.expect("split status");
    assert_eq!(split.status, "completed");
    assert_eq!(split.files_completed, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Case 3: Ancient removed transfer from an hour earlier is ignored.
    let calls = Arc::new(AtomicUsize::new(0));
    let repo = SlskdRepository::new(
        SlskdClient::new(RemovedHttp {
            live_files: vec![],
            all_files: vec![serde_json::json!({
                "id": "ancient", "username": "peer", "filename": "Album\\01.flac",
                "size": 100, "bytesTransferred": 100, "state": "Completed, Succeeded",
                "endedAt": "2026-02-19T12:00:00.000Z", "removed": true
            })],
            include_removed_calls: calls.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount.clone(),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let single = TaskHandle::new("peer", vec!["Album\\01.flac".to_owned()])
        .with_sizes(vec![100])
        .with_enqueued_at_ms(Some(ENQUEUED_MS));
    let ancient = repo.get_status(&single).await.expect("ancient status");
    assert_eq!(ancient.status, "queued");
    assert_eq!(ancient.matched_transfers, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Case 4: Pre-upgrade handle with enqueued_at_ms == None skips includeRemoved HTTP round-trip.
    let calls = Arc::new(AtomicUsize::new(0));
    let repo = SlskdRepository::new(
        SlskdClient::new(RemovedHttp {
            live_files: vec![],
            all_files: vec![],
            include_removed_calls: calls.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount,
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let legacy = TaskHandle::new("peer", vec!["Album\\01.flac".to_owned()]);
    let _ = repo.get_status(&legacy).await.expect("legacy status");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn abort_active_and_remove_transfer_records_continue_past_single_delete_error() {
    struct PartialDeleteFailHttp {
        transfers_body: Vec<u8>,
        fail_id: String,
        deleted: Arc<Mutex<Vec<String>>>,
    }

    impl SlskdHttp for PartialDeleteFailHttp {
        async fn get(
            &self,
            path: &[&str],
            _query: &[(&str, &str)],
        ) -> Result<HttpReply, HttpFault> {
            assert_eq!(path[0], "transfers");
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body: self.transfers_body.clone(),
            })
        }

        async fn post(&self, _path: &[&str], _body: Vec<u8>) -> Result<HttpReply, HttpFault> {
            unreachable!("post unused")
        }

        async fn delete(
            &self,
            path: &[&str],
            _query: &[(&str, &str)],
        ) -> Result<HttpReply, HttpFault> {
            let id = path.last().copied().unwrap_or_default().to_owned();
            self.deleted.lock().expect("deleted").push(id.clone());
            if id == self.fail_id {
                return Ok(HttpReply {
                    status: 500,
                    retry_after: None,
                    body: b"boom".to_vec(),
                });
            }
            Ok(HttpReply {
                status: 204,
                retry_after: None,
                body: Vec::new(),
            })
        }
    }

    let body = serde_json::to_vec(&serde_json::json!({
        "username": "peer",
        "directories": [{
            "directory": "Album",
            "files": [
                {"id": "id-1", "username": "peer", "filename": "Album\\01.flac", "size": 100, "bytesTransferred": 20, "state": "InProgress"},
                {"id": "id-2", "username": "peer", "filename": "Album\\02.flac", "size": 100, "bytesTransferred": 20, "state": "InProgress"},
                {"id": "id-3", "username": "peer", "filename": "Album\\03.flac", "size": 100, "bytesTransferred": 100, "state": "Completed, Succeeded"}
            ]
        }]
    }))
    .expect("body");
    let handle = TaskHandle::new(
        "peer",
        vec![
            "Album\\01.flac".to_owned(),
            "Album\\02.flac".to_owned(),
            "Album\\03.flac".to_owned(),
        ],
    );
    let mount = std::env::temp_dir().join(format!("slskd-unused-{}", std::process::id()));

    // abort_active fails on id-1 but still cancels id-2 (skipping succeeded id-3).
    let deleted = Arc::new(Mutex::new(Vec::new()));
    let repo = SlskdRepository::new(
        SlskdClient::new(PartialDeleteFailHttp {
            transfers_body: body.clone(),
            fail_id: "id-1".to_owned(),
            deleted: deleted.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount.clone(),
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert!(
        repo.abort_active(&handle).await.is_err(),
        "first error is propagated"
    );
    assert_eq!(
        *deleted.lock().expect("deleted"),
        vec!["id-1".to_owned(), "id-2".to_owned()],
        "abort_active must continue deleting id-2 past id-1 failure"
    );

    // remove_transfer_records (via abort) fails on id-1 but still deletes id-2 and id-3.
    let deleted = Arc::new(Mutex::new(Vec::new()));
    let repo = SlskdRepository::new(
        SlskdClient::new(PartialDeleteFailHttp {
            transfers_body: body,
            fail_id: "id-1".to_owned(),
            deleted: deleted.clone(),
        }),
        "http://127.0.0.1:9",
        MOCK_API_KEY,
        mount,
        test_policy(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    assert!(repo.abort(&handle).await.is_err(), "error is propagated");
    assert_eq!(
        *deleted.lock().expect("deleted"),
        vec!["id-1".to_owned(), "id-2".to_owned(), "id-3".to_owned()],
        "remove_transfer_records must continue deleting all remaining transfers"
    );
}

/// Complete, non-empty search results are reused from memory until the
/// 5-minute TTL expires; empty results, errors, and incomplete timed-out
/// searches are never cached.
#[tokio::test]
async fn search_cache_reuses_complete_non_empty_results_until_ttl_and_skips_empty_error_or_salvaged()
 {
    use droppedneedle_kernel::test_support::ManualClock;

    let clock = Arc::new(ManualClock::at(1_800_000_000_000));
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![album_peer("alice", "flac")]);
    let repo = repository_with_clock(&mock, MOCK_API_KEY, clock.clone());

    // 1. Complete, non-empty results hit slskd once and reuse cache within 5 min.
    let first = repo
        .search_album("Massive Attack", "Blue Lines", None)
        .await
        .expect("first search");
    assert!(!first.is_empty());
    let posts_after_first = mock.search_texts().len();
    assert!(posts_after_first >= 1);

    clock.advance(4 * 60 * 1_000);
    let second = repo
        .search_album("Massive Attack", "Blue Lines", None)
        .await
        .expect("cached search");
    assert_eq!(second, first, "cached hit returns identical results");
    assert_eq!(
        mock.search_texts().len(),
        posts_after_first,
        "identical query within 5 min must hit memory cache with zero POST /searches"
    );

    // 2. Advancing past 5 min (5m01s total elapsed) expires the entry.
    clock.advance(61 * 1_000);
    let third = repo
        .search_album("Massive Attack", "Blue Lines", None)
        .await
        .expect("re-search after TTL");
    assert_eq!(third, first);
    assert!(
        mock.search_texts().len() > posts_after_first,
        "expired entry must re-search slskd"
    );

    // 3. Empty results are never cached.
    mock.script_responses(vec![]);
    let before_empty = mock.search_texts().len();
    let empty_1 = repo
        .search_album("Unknown Artist", "Nothing Here", None)
        .await
        .expect("empty 1");
    assert!(empty_1.is_empty());
    let after_empty_1 = mock.search_texts().len();
    assert!(after_empty_1 > before_empty);
    let empty_2 = repo
        .search_album("Unknown Artist", "Nothing Here", None)
        .await
        .expect("empty 2");
    assert!(empty_2.is_empty());
    assert!(
        mock.search_texts().len() > after_empty_1,
        "empty search results must never be cached"
    );

    // 4. Error responses are never cached.
    mock.refuse_while(Some("Disconnected"));
    let err_1 = repo
        .search_album("Error Artist", "Error Album", None)
        .await
        .expect_err("refused 1");
    assert!(matches!(err_1, ClientError::Unavailable { .. }));
    mock.refuse_while(None);
    mock.script_responses(vec![album_peer("alice", "flac")]);
    let after_err = repo
        .search_album("Error Artist", "Error Album", None)
        .await
        .expect("succeeds once error clears");
    assert!(!after_err.is_empty(), "error must never be cached");

    // 5. Incomplete / timed-out searches are never cached.
    let open_http = OpenSearchHttp::default();
    let fast_policy = DownloadPolicy {
        search_timeout: Duration::from_millis(5),
        completion_grace: Duration::from_millis(5),
        poll_interval: Duration::from_millis(2),
        ..DownloadPolicy::default()
    };
    let open_repo = SlskdRepository::new(
        SlskdClient::new(open_http.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-unused-open-cache"),
        fast_policy,
        clock,
    );
    let first_open = open_repo
        .search_track("Cave", "Incomplete", None)
        .await
        .expect("timed-out 1");
    assert!(first_open.is_empty());
    let starts_after_1 = open_http.started.load(Ordering::SeqCst);
    assert!(starts_after_1 >= 1);
    let second_open = open_repo
        .search_track("Cave", "Incomplete", None)
        .await
        .expect("timed-out 2");
    assert!(second_open.is_empty());
    assert!(
        open_http.started.load(Ordering::SeqCst) > starts_after_1,
        "timed-out / incomplete search must never be cached"
    );
}

#[tokio::test]
async fn self_titled_album_keeps_year_at_rung_zero_and_bounds_unyeared_fallback() {
    // Wire-level check: yeared rungs omit limits while the un-yeared fallback
    // serializes bounded limits (30 responses / 2,000 files). Pure rung
    // matrices (including no-year self-titled) live in `slskd::query::tests`.
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(Vec::new());
    mock.script_query("Weezer Weezer", vec![album_peer("alice", "flac")]);
    let repo = repository(&mock);
    let found = repo
        .search_album("Weezer", "Weezer", Some(2016))
        .await
        .expect("search succeeds");
    assert!(!found.is_empty());
    assert_eq!(
        mock.search_texts(),
        ["Weezer Weezer 2016", "*eezer Weezer 2016", "Weezer Weezer"]
    );
    assert_eq!(mock.search_limits(), [None, None, Some((30, 2_000))]);
}

#[tokio::test]
async fn ladder_escalates_when_rung_zero_has_only_blocklisted_or_zero_coverage_folders() {
    use droppedneedle_acquire::downloads::plan::ExpectedTrack;
    use droppedneedle_acquire::target::soulseek::choose;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(Vec::new());
    // Rung 0 returns only a blocklisted peer and an unrelated zero-coverage folder.
    let unrelated = serde_json::json!({
        "username": "junk",
        "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000,
        "queueLength": 0,
        "fileCount": 1,
        "lockedFileCount": 0,
        "files": [{
            "filename": "@@music\\Other\\01 Totally Different.flac",
            "size": 30_000_000,
            "extension": "flac",
            "length": 500,
            "bitDepth": 16,
            "sampleRate": 44_100,
        }],
        "lockedFiles": [],
        "token": 1
    });
    mock.script_query(
        "Artist Album 1959–1986",
        vec![album_peer("blocked-peer", "flac"), unrelated],
    );
    // Rung 2 (punctuation-neutral) returns the viable untried peer.
    mock.script_query("Artist Album 1959 1986", vec![album_peer("good", "flac")]);

    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album 1959–1986".to_owned(),
        release_group_mbid: String::new(),
        year: Some(2024),
        tracklist: ["Alpha", "Beta"]
            .into_iter()
            .enumerate()
            .map(|(index, title)| ExpectedTrack {
                disc_number: 1,
                track_number: index as i64 + 1,
                duration_seconds: Some(200.0 + index as f64),
                title: Some(title.to_owned()),
                recording_mbid: None,
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect(),
        barcode: None,
        wanted: vec![],
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };

    let choices = choose(&repository(&mock), &target, |hit| {
        hit.username != "blocked-peer"
    })
    .await
    .expect("escalates past unviable rung 0");
    assert_eq!(choices[0].pick.username, "good");
    assert_eq!(choices[0].pick.coverage, 2);
    assert_eq!(
        mock.search_texts(),
        [
            "Artist Album 1959–1986",
            "*rtist Album 1959–1986",
            "Artist Album 1959 1986"
        ]
    );
}

#[tokio::test]
async fn ladder_does_not_run_artist_only_when_title_rung_has_viable_partial() {
    use droppedneedle_acquire::downloads::plan::ExpectedTrack;
    use droppedneedle_acquire::target::soulseek::choose;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(Vec::new());
    // Rung 0 returns 9 of 11 tracks (viable partial folder).
    let partial_files: Vec<serde_json::Value> = (1..=9)
        .map(|n| {
            serde_json::json!({
                "filename": format!("@@music\\Artist\\Album\\{n:02} Track {n}.flac"),
                "size": 25_000_000,
                "extension": "flac",
                "length": 200,
                "bitDepth": 16,
                "sampleRate": 44_100,
            })
        })
        .collect();
    let partial_peer = serde_json::json!({
        "username": "partial-peer",
        "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000,
        "queueLength": 0,
        "fileCount": partial_files.len(),
        "lockedFileCount": 0,
        "files": partial_files,
        "lockedFiles": [],
        "token": 1
    });
    mock.script_query("Artist Album", vec![partial_peer]);

    let target = SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: (1..=11)
            .map(|n| ExpectedTrack {
                disc_number: 1,
                track_number: n,
                duration_seconds: Some(200.0),
                title: Some(format!("Track {n}")),
                recording_mbid: None,
                release_track_mbid: None,
                isrcs: Vec::new(),
            })
            .collect(),
        barcode: None,
        wanted: vec![],
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::AnyOfGroup,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };

    let choices = choose(&repository(&mock), &target, |_| true)
        .await
        .expect("picks viable partial");
    assert_eq!(choices[0].pick.username, "partial-peer");
    assert_eq!(choices[0].pick.coverage, 9);
    let artist_only = slskd::artist_only_queries("Artist");
    let texts = mock.search_texts();
    assert!(
        texts.iter().all(|q| !artist_only.contains(q)),
        "artist-only rungs must not run when title rung found a viable partial: {texts:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn search_timeout_salvages_responses_and_delete_guard_cleans_up_on_abort_or_transport_error()
{
    use std::sync::Mutex;
    use tokio::sync::Notify;

    // (a) Timed-out search with trickling responses salvages responses, never caches them,
    //     and deletes the search.
    #[derive(Clone)]
    struct SalvageHttp {
        next_id: Arc<AtomicUsize>,
        deleted_ids: Arc<Mutex<Vec<String>>>,
        responses_json: Vec<u8>,
    }

    impl SlskdHttp for SalvageHttp {
        async fn get(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            let body = if path.last() == Some(&"responses") {
                self.responses_json.clone()
            } else {
                let id = path.get(1).copied().unwrap_or("s0");
                format!(r#"{{"id":"{id}","state":"InProgress","isComplete":false}}"#).into_bytes()
            };
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body,
            })
        }
        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            let n = self.next_id.fetch_add(1, Ordering::SeqCst);
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body: format!(r#"{{"id":"salvage-{n}","state":"InProgress","isComplete":false}}"#)
                    .into_bytes(),
            })
        }
        async fn delete(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            if let Some(id) = path.get(1) {
                self.deleted_ids
                    .lock()
                    .expect("lock")
                    .push((*id).to_owned());
            }
            Ok(HttpReply {
                status: 204,
                retry_after: None,
                body: Vec::new(),
            })
        }
    }

    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    let salvage_http = SalvageHttp {
        next_id: Arc::new(AtomicUsize::new(0)),
        deleted_ids: Arc::new(Mutex::new(Vec::new())),
        responses_json: serde_json::to_vec(&vec![album_peer("trickle", "flac")]).expect("json"),
    };
    let fast_policy = DownloadPolicy {
        search_timeout: Duration::from_millis(10),
        completion_grace: Duration::from_millis(10),
        poll_interval: Duration::from_millis(5),
        ..DownloadPolicy::default()
    };
    let salvage_repo = SlskdRepository::new(
        SlskdClient::new(salvage_http.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-salvage-test"),
        fast_policy.clone(),
        clock.clone(),
    );
    let first = salvage_repo
        .search_album("Artist", "Album", None)
        .await
        .expect("salvages partial responses");
    assert_eq!(first.len(), 2, "salvaged peer files returned");
    assert_eq!(
        *salvage_http.deleted_ids.lock().expect("lock"),
        vec!["salvage-0"]
    );
    // Second identical search must NOT hit cache (salvaged incomplete results are uncached).
    let second = salvage_repo
        .search_album("Artist", "Album", None)
        .await
        .expect("second search runs live");
    assert_eq!(second.len(), 2);
    assert_eq!(salvage_http.next_id.load(Ordering::SeqCst), 2);
    assert_eq!(
        *salvage_http.deleted_ids.lock().expect("lock"),
        vec!["salvage-0", "salvage-1"]
    );

    // (b) Transport error on read_search skips inline DELETE and queues id into
    //     pending_deletes (capped at 64, evicting oldest) for the next search.
    #[derive(Clone)]
    struct FaultThenRecoverHttp {
        next_id: Arc<AtomicUsize>,
        outage: Arc<std::sync::atomic::AtomicBool>,
        delete_attempts: Arc<AtomicUsize>,
        deleted_ids: Arc<Mutex<Vec<String>>>,
        responses_json: Vec<u8>,
    }

    impl SlskdHttp for FaultThenRecoverHttp {
        async fn get(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            if self.outage.load(Ordering::SeqCst) {
                return Err(HttpFault("connection reset".to_owned()));
            }
            let body = if path.last() == Some(&"responses") {
                self.responses_json.clone()
            } else {
                let id = path.get(1).copied().unwrap_or("s0");
                format!(r#"{{"id":"{id}","state":"Completed, Succeeded","isComplete":true}}"#)
                    .into_bytes()
            };
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body,
            })
        }
        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            let n = self.next_id.fetch_add(1, Ordering::SeqCst);
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body: format!(r#"{{"id":"fault-{n}","state":"InProgress","isComplete":false}}"#)
                    .into_bytes(),
            })
        }
        async fn delete(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            self.delete_attempts.fetch_add(1, Ordering::SeqCst);
            if self.outage.load(Ordering::SeqCst) {
                return Err(HttpFault("connection reset".to_owned()));
            }
            if let Some(id) = path.get(1) {
                self.deleted_ids
                    .lock()
                    .expect("lock")
                    .push((*id).to_owned());
            }
            Ok(HttpReply {
                status: 204,
                retry_after: None,
                body: Vec::new(),
            })
        }
    }

    let fault_http = FaultThenRecoverHttp {
        next_id: Arc::new(AtomicUsize::new(0)),
        outage: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        delete_attempts: Arc::new(AtomicUsize::new(0)),
        deleted_ids: Arc::new(Mutex::new(Vec::new())),
        responses_json: serde_json::to_vec(&vec![album_peer("ok", "flac")]).expect("json"),
    };
    let fault_repo = SlskdRepository::new(
        SlskdClient::new(fault_http.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-fault-test"),
        fast_policy.clone(),
        clock.clone(),
    );
    // First failing search must NOT attempt an inline DELETE after read_search fails.
    let first_err = fault_repo
        .search_track("Artist", "Song0", None)
        .await
        .expect_err("transport error surfaces");
    assert!(matches!(first_err, ClientError::Unavailable { .. }));
    assert_eq!(
        fault_http.delete_attempts.load(Ordering::SeqCst),
        0,
        "transport error on read_search must skip inline DELETE"
    );
    // Run 65 more searches that fail with transport error during the outage (66 total).
    for i in 1..66 {
        let err = fault_repo
            .search_track("Artist", &format!("Song{i}"), None)
            .await
            .expect_err("transport error surfaces");
        assert!(matches!(err, ClientError::Unavailable { .. }));
    }
    assert!(
        fault_http.deleted_ids.lock().expect("lock").is_empty(),
        "no delete succeeded during outage"
    );
    // Recover and run one search: drains the capped 64 pending deletes (fault-2..fault-65)
    // plus deletes the new search (fault-66).
    fault_http.outage.store(false, Ordering::SeqCst);
    let ok = fault_repo
        .search_track("Artist", "Recovered", None)
        .await
        .expect("recovered search succeeds");
    assert_eq!(ok.len(), 2);
    let deleted = fault_http.deleted_ids.lock().expect("lock").clone();
    assert_eq!(deleted.len(), 65, "64 capped deferred deletes + 1 live");
    assert_eq!(deleted[0], "fault-2", "oldest 2 evicted at cap 64");
    assert_eq!(deleted[63], "fault-65");
    assert_eq!(deleted[64], "fault-66");

    // (c) Dropping the future mid-delete_search leaves guard armed and queues id
    //     into pending_deletes for the next search.
    #[derive(Clone)]
    struct PauseOnFirstDeleteHttp {
        next_id: Arc<AtomicUsize>,
        delete_entered: Arc<Notify>,
        block_first_delete: Arc<std::sync::atomic::AtomicBool>,
        deleted_ids: Arc<Mutex<Vec<String>>>,
        responses_json: Vec<u8>,
    }

    impl SlskdHttp for PauseOnFirstDeleteHttp {
        async fn get(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            let body = if path.last() == Some(&"responses") {
                self.responses_json.clone()
            } else {
                let id = path.get(1).copied().unwrap_or("s0");
                format!(r#"{{"id":"{id}","state":"Completed, Succeeded","isComplete":true}}"#)
                    .into_bytes()
            };
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body,
            })
        }
        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            let n = self.next_id.fetch_add(1, Ordering::SeqCst);
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body: format!(r#"{{"id":"abort-{n}","state":"InProgress","isComplete":false}}"#)
                    .into_bytes(),
            })
        }
        async fn delete(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            if self.block_first_delete.swap(false, Ordering::SeqCst) {
                self.delete_entered.notify_one();
                std::future::pending::<()>().await;
            }
            if let Some(id) = path.get(1) {
                self.deleted_ids
                    .lock()
                    .expect("lock")
                    .push((*id).to_owned());
            }
            Ok(HttpReply {
                status: 204,
                retry_after: None,
                body: Vec::new(),
            })
        }
    }

    let pause_http = PauseOnFirstDeleteHttp {
        next_id: Arc::new(AtomicUsize::new(0)),
        delete_entered: Arc::new(Notify::new()),
        block_first_delete: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        deleted_ids: Arc::new(Mutex::new(Vec::new())),
        responses_json: serde_json::to_vec(&vec![album_peer("ok", "flac")]).expect("json"),
    };
    let pause_repo = SlskdRepository::new(
        SlskdClient::new(pause_http.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-abort-test"),
        fast_policy,
        clock,
    );
    {
        let entered = pause_http.delete_entered.notified();
        let search_fut = pause_repo.search_track("Artist", "AbortMe", None);
        tokio::select! {
            biased;
            () = entered => {}
            _ = search_fut => panic!("search should have paused inside delete_search"),
        }
    }
    assert!(
        pause_http.deleted_ids.lock().expect("lock").is_empty(),
        "first delete never completed"
    );
    // Next search drains abort-0 and deletes its own abort-1.
    pause_repo
        .search_track("Artist", "AfterAbort", None)
        .await
        .expect("next search succeeds");
    assert_eq!(
        *pause_http.deleted_ids.lock().expect("lock"),
        vec!["abort-0", "abort-1"]
    );
}

#[tokio::test]
async fn slskd_enqueue_500_peer_errors_map_to_peer_offline_without_catching_client_outages() {
    #[derive(Clone)]
    struct Fixed500Http(String);

    impl SlskdHttp for Fixed500Http {
        async fn get(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            unreachable!()
        }
        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            Ok(HttpReply {
                status: 500,
                retry_after: None,
                body: self.0.as_bytes().to_vec(),
            })
        }
        async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            unreachable!()
        }
    }

    let files = vec![("Music\\Album\\01.flac".to_owned(), 1000)];

    for body in [
        "User alice appears to be offline",
        "Failed to connect to user alice: Failed to establish a direct or indirect message connection to alice",
        "User is offline",
        "Peer is not connected",
        "User is not connected",
        "Transfer rejected",
        "User is blacklisted",
    ] {
        let client = SlskdClient::new(Fixed500Http(body.to_owned()));
        let err = client
            .enqueue("alice", &files)
            .await
            .expect_err("peer error must fail");
        assert!(
            matches!(err, ClientError::PeerOffline { .. }),
            "expected PeerOffline for {body:?}, got {err:?}"
        );
    }

    for body in [
        "The Soulseek client is not connected",
        "Not connected to the Soulseek network",
        "The server connection must be connected and logged in",
        "The wait timed out after 5000 milliseconds",
        "Failed to connect to user alice: The Soulseek client is not connected",
    ] {
        let client = SlskdClient::new(Fixed500Http(body.to_owned()));
        let err = client
            .enqueue("alice", &files)
            .await
            .expect_err("outage must fail");
        assert!(
            !matches!(err, ClientError::PeerOffline { .. }),
            "client/server outage {body:?} must NOT map to PeerOffline: {err:?}"
        );
        assert!(matches!(err, ClientError::Unavailable { .. }));
    }
}

#[tokio::test]
async fn note_attempt_failure_records_cooldown_for_all_peer_failure_reasons() {
    use droppedneedle_acquire::db::AcquireDb;
    use droppedneedle_acquire::downloads::journal::Journal;
    use droppedneedle_acquire::downloads::source_tag::SourceTag;
    use droppedneedle_acquire::downloads::sources::{DownloadSource, SourceHandle};
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::sources::SlskdSource;
    use droppedneedle_kernel::test_support::ManualClock;

    let clock = Arc::new(ManualClock::at(2_000_000));
    let mock = MockSlskd::start().await.expect("mock starts");
    let repo = Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone()));
    let db = AcquireDb::scratch().expect("scratch db");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let source = SlskdSource::new(repo.clone(), journal.clone(), no_targets(&journal).await);

    let reasons = [
        ("peer-stalled", Reason::Stalled),
        ("peer-source-failed", Reason::SourceFailed),
        ("peer-deadline", Reason::Deadline),
        ("peer-queue-timeout", Reason::QueueTimeout),
        ("peer-never-started", Reason::NeverStarted),
        ("peer-download-failed", Reason::DownloadFailed),
        ("peer-give-way", Reason::QueueGaveWay),
        ("peer-moved-on", Reason::MovedOn),
    ];
    for (peer, reason) in reasons {
        let mut handle = SourceHandle::new(SourceTag::Soulseek);
        handle.username = peer.to_owned();
        source.note_attempt_failure(&handle, reason);
        assert!(
            repo.peer_in_cooldown(peer),
            "{reason:?} must trigger peer cooldown"
        );
    }

    // Unrelated reason must not trigger cooldown.
    let mut cancelled = SourceHandle::new(SourceTag::Soulseek);
    cancelled.username = "peer-cancelled".to_owned();
    source.note_attempt_failure(&cancelled, Reason::Cancelled);
    assert!(!repo.peer_in_cooldown("peer-cancelled"));

    // After 30 minutes all cooldowns expire.
    clock.advance(30 * 60 * 1_000 + 1);
    assert!(repo.active_cooldown_peers().is_empty());
}

#[tokio::test]
async fn diagnose_downloads_mount_distinguishes_ambiguous_newest_first_and_unreadable_subpath() {
    use droppedneedle_acquire::imports::mount::{self, MountCheck, MountReason};
    use droppedneedle_acquire::landing::DownloadsFolder;

    let mock = MockSlskd::start().await.expect("mock starts");
    let make_repo = |folder: DownloadsFolder| {
        let http = ReqwestSlskdHttp::new(reqwest::Client::new(), &mock.base_url(), MOCK_API_KEY);
        SlskdRepository::new(
            SlskdClient::new(http),
            &mock.base_url(),
            MOCK_API_KEY,
            folder,
            test_policy(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
    };
    let ok_check = |path: &std::path::Path| MountCheck {
        ok: true,
        move_supported: true,
        reason: MountReason::Ok,
        path: path.display().to_string(),
    };

    // 1. Ambiguous copies on disk (e.g. >8 numbered copies) prove the mount is
    //    wired properly and must NOT trigger a misconfigured-mount advisory.
    let ambig_mount = temp_mount("diag-ambig");
    std::fs::create_dir_all(ambig_mount.join("AmbigAlbum")).expect("ambig dir");
    let payload = vec![7_u8; 256];
    for n in 1..=9 {
        std::fs::write(
            ambig_mount.join(format!("AmbigAlbum/01 Track_63900000000000000{n}.flac")),
            &payload,
        )
        .expect("numbered copy");
    }
    mock.reset();
    mock.inject_transfer(
        "alice",
        r"@@music\AmbigAlbum\01 Track.flac",
        payload.len() as i64,
        "Completed, Succeeded",
        Some("2026-06-01T12:00:00Z"),
        None,
    );
    let repo = make_repo(DownloadsFolder::new(ambig_mount.to_path_buf()));
    let diag = repo.diagnose_downloads_mount().await;
    let check = ok_check(&ambig_mount);
    let effective = ambig_mount.display().to_string();
    assert!(diag.mount_readable, "ambig mount is readable: {diag:?}");
    assert_eq!(
        diag.ambiguous_downloads, 1,
        "ambiguous copies must be counted as ambiguous: {diag:?}"
    );
    assert_eq!(
        diag.resolvable_downloads, 0,
        "ambiguous copies are not uniquely resolvable: {diag:?}"
    );
    assert_eq!(
        mount::advisory(&check, &diag, "", &effective),
        None,
        "ambiguous copies on disk prove the mount works; no false warning: {diag:?}"
    );

    // 2. Sampling newest-first skips strictly more than DIAGNOSIS_SAMPLE (10)
    //    older already-moved transfers and locates the newest completed file
    //    still on disk. All injected under one peer in chronological order so
    //    omitting or reversing the newest-first sort leaves the fresh file
    //    outside the 10-entry sample and fails.
    let newest_mount = temp_mount("diag-newest");
    std::fs::create_dir_all(newest_mount.join("RecentAlbum")).expect("recent dir");
    std::fs::write(
        newest_mount.join("RecentAlbum/01 Fresh.flac"),
        b"fresh-audio",
    )
    .expect("fresh file");
    mock.reset();
    for i in 1..=15 {
        mock.inject_transfer(
            "alice",
            &format!(r"@@music\MovedAlbum{i:02}\01 Gone.flac"),
            100,
            "Completed, Succeeded",
            Some(&format!("2026-01-{i:02}T00:00:00Z")),
            None,
        );
    }
    mock.inject_transfer(
        "alice",
        r"@@music\RecentAlbum\01 Fresh.flac",
        11,
        "Completed, Succeeded",
        Some("2026-06-15T12:00:00Z"),
        None,
    );
    let repo = make_repo(DownloadsFolder::new(newest_mount.to_path_buf()));
    let diag = repo.diagnose_downloads_mount().await;
    let check = ok_check(&newest_mount);
    let effective = newest_mount.display().to_string();
    assert!(diag.mount_readable, "newest mount is readable: {diag:?}");
    assert_eq!(
        diag.completed_downloads, 16,
        "all 16 unique completed transfers must be counted: {diag:?}"
    );
    assert_eq!(
        diag.sampled_downloads, 10,
        "diagnosis sample must cap at DIAGNOSIS_SAMPLE (10): {diag:?}"
    );
    assert_eq!(
        diag.resolvable_downloads, 1,
        "newest completed transfer must be sampled and resolved: {diag:?}"
    );
    assert_eq!(
        mount::advisory(&check, &diag, "", &effective),
        None,
        "healthy mount with older moved transfers must not warn: {diag:?}"
    );

    // 3. Unreadable/missing downloads_subpath warns even with 0 completed transfers.
    let sub_mount = temp_mount("diag-subpath");
    mock.reset();
    let repo = make_repo(DownloadsFolder::with_subpath(
        sub_mount.to_path_buf(),
        "does-not-exist",
    ));
    let diag = repo.diagnose_downloads_mount().await;
    let check = ok_check(&sub_mount);
    let effective = mount::effective_path(&sub_mount, "does-not-exist")
        .display()
        .to_string();
    assert!(
        !diag.mount_readable,
        "missing downloads_subpath must report mount_readable=false: {diag:?}"
    );
    let adv = mount::advisory(&check, &diag, "does-not-exist", &effective);
    assert!(
        adv.is_some(),
        "missing downloads_subpath must warn even with 0 completed downloads: {diag:?}"
    );

    // Existing subfolder that cannot be read (0o000) must also report
    // mount_readable=false and warn even with 0 completed downloads.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(std::path::PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let locked = sub_mount.join("locked");
        std::fs::create_dir_all(&locked).expect("locked dir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");
        let _guard = RestoreMode(locked.clone());
        if std::fs::read_dir(&locked).is_err() {
            let repo = make_repo(DownloadsFolder::with_subpath(
                sub_mount.to_path_buf(),
                "locked",
            ));
            let diag = repo.diagnose_downloads_mount().await;
            let effective = mount::effective_path(&sub_mount, "locked")
                .display()
                .to_string();
            assert!(
                !diag.mount_readable,
                "0o000 unreadable subfolder must report mount_readable=false: {diag:?}"
            );
            assert!(
                mount::advisory(&check, &diag, "locked", &effective).is_some(),
                "0o000 unreadable subfolder must warn even with 0 completed downloads: {diag:?}"
            );
        }
    }

    // 4. Genuine wrong mount (unrelated files on disk, completed transfer absent) still warns.
    let wrong_mount = temp_mount("diag-wrong");
    std::fs::write(wrong_mount.join("unrelated.txt"), b"other-share").expect("unrelated");
    mock.reset();
    mock.inject_transfer(
        "alice",
        r"@@music\MissingAlbum\01 Absent.flac",
        500,
        "Completed, Succeeded",
        Some("2026-06-20T00:00:00Z"),
        None,
    );
    let repo = make_repo(DownloadsFolder::new(wrong_mount.to_path_buf()));
    let diag = repo.diagnose_downloads_mount().await;
    let check = ok_check(&wrong_mount);
    let effective = wrong_mount.display().to_string();
    assert!(diag.mount_readable, "wrong mount is readable: {diag:?}");
    assert_eq!(diag.resolvable_downloads, 0);
    assert_eq!(diag.ambiguous_downloads, 0);
    let adv = mount::advisory(&check, &diag, "", &effective);
    assert!(
        adv.is_some(),
        "genuine wrong mount with unrelated files must still warn: {diag:?}"
    );
}

/// When slskd marks a search complete with `responseCount > 0` before its
/// responses endpoint flushes them, `read_search` re-polls inside its bounded
/// grace window instead of returning empty, and exits promptly once grace ends
/// if responses never arrive.
#[tokio::test(start_paused = true)]
async fn read_search_waits_for_flushed_responses() {
    #[derive(Clone)]
    struct DelayedFlushHttp {
        post_calls: Arc<AtomicUsize>,
        response_calls_by_id: Arc<Mutex<std::collections::HashMap<String, usize>>>,
        flush_on_call: usize,
        responses_json: Vec<u8>,
    }

    impl SlskdHttp for DelayedFlushHttp {
        async fn get(&self, path: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            let id = path.get(1).copied().unwrap_or("flush-0").to_owned();
            let body = if path.last() == Some(&"responses") {
                let mut map = self.response_calls_by_id.lock().expect("lock");
                let count = map.entry(id).or_insert(0);
                *count += 1;
                if *count >= self.flush_on_call {
                    self.responses_json.clone()
                } else {
                    b"[]".to_vec()
                }
            } else {
                format!(
                    r#"{{"id":"{id}","state":"Completed, Succeeded","isComplete":true,"responseCount":1}}"#
                )
                .into_bytes()
            };
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body,
            })
        }

        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            let n = self.post_calls.fetch_add(1, Ordering::SeqCst);
            Ok(HttpReply {
                status: 200,
                retry_after: None,
                body: format!(r#"{{"id":"flush-{n}"}}"#).into_bytes(),
            })
        }

        async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            Ok(HttpReply {
                status: 204,
                retry_after: None,
                body: Vec::new(),
            })
        }
    }

    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_000_000,
    ));
    let policy = DownloadPolicy {
        search_timeout: Duration::from_secs(5),
        completion_grace: Duration::from_secs(2),
        poll_interval: Duration::from_millis(100),
        ..DownloadPolicy::default()
    };

    // (a) Responses flush on the second poll inside completion_grace on the
    //     very first search without falling through to a second search query.
    let delayed = DelayedFlushHttp {
        post_calls: Arc::new(AtomicUsize::new(0)),
        response_calls_by_id: Arc::new(Mutex::new(std::collections::HashMap::new())),
        flush_on_call: 2,
        responses_json: serde_json::to_vec(&vec![album_peer("flushed", "flac")]).expect("json"),
    };
    let repo = SlskdRepository::new(
        SlskdClient::new(delayed.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-flush-test"),
        policy.clone(),
        clock.clone(),
    );
    let results = repo
        .search_album("Artist", "Album", None)
        .await
        .expect("search succeeds");
    assert_eq!(
        results.len(),
        2,
        "read_search must wait for flushed peer responses before returning empty"
    );
    assert_eq!(
        delayed.post_calls.load(Ordering::SeqCst),
        1,
        "must recover on the first search instead of issuing a second query"
    );
    assert_eq!(
        delayed
            .response_calls_by_id
            .lock()
            .expect("lock")
            .get("flush-0")
            .copied(),
        Some(2),
        "first search must re-poll responses once after seeing responseCount > 0 with []"
    );

    // (b) Permanently empty responses exit once the bounded grace expires
    //     rather than stalling for the full search timeout.
    let stuck = DelayedFlushHttp {
        post_calls: Arc::new(AtomicUsize::new(0)),
        response_calls_by_id: Arc::new(Mutex::new(std::collections::HashMap::new())),
        flush_on_call: usize::MAX,
        responses_json: Vec::new(),
    };
    let stuck_repo = SlskdRepository::new(
        SlskdClient::new(stuck.clone()),
        "http://slskd.invalid",
        MOCK_API_KEY,
        std::env::temp_dir().join("slskd-stuck-test"),
        policy,
        clock,
    );
    let start = tokio::time::Instant::now();
    let empty = stuck_repo
        .search_album("Artist", "Stuck Album", None)
        .await
        .expect("bounded grace returns cleanly");
    let elapsed = start.elapsed();
    let posts = stuck.post_calls.load(Ordering::SeqCst);
    assert!(empty.is_empty());
    assert!(
        elapsed <= Duration::from_secs(2) * posts as u32 + Duration::from_millis(500),
        "grace must stay bounded by completion_grace per search (posts={posts}), waited {elapsed:?}"
    );
    assert!(
        stuck
            .response_calls_by_id
            .lock()
            .expect("lock")
            .get("flush-0")
            .copied()
            .unwrap_or(0)
            >= 2,
        "stuck search must retry responses inside completion_grace before returning empty"
    );
}

/// A targeted album search passes `target.wanted` into folder ranking so a
/// complete folder is sliced to only the requested positions, an incomplete
/// wanted folder is marked Possible with a requested-track note, and a target
/// with no tracklist still lists folders (wanted ignored by name-less ranking).
#[tokio::test]
async fn search_album_slices_to_target_wanted_and_marks_incomplete_wanted_possible() {
    use droppedneedle_acquire::downloads::plan::{ExpectedTrack, TrackPosition};
    use droppedneedle_acquire::search_jobs::candidates::{CandidateNoteCode, CandidateTier, Pin};
    use droppedneedle_acquire::sources::SlskdSource;

    let peer = |username: &str, tracks: &[(usize, &str)]| {
        let files: Vec<serde_json::Value> = tracks
            .iter()
            .map(|(number, title)| {
                serde_json::json!({
                    "filename": format!("@@music\\Artist\\Album\\{number:02} {title}.flac"),
                    "size": 30_000_000,
                    "extension": "flac",
                    "length": 200,
                    "bitDepth": 16,
                    "sampleRate": 44_100,
                })
            })
            .collect();
        serde_json::json!({
            "username": username,
            "hasFreeUploadSlot": true,
            "uploadSpeed": 1_000_000,
            "queueLength": 0,
            "fileCount": files.len(),
            "lockedFileCount": 0,
            "files": files,
            "lockedFiles": [],
            "token": 1,
        })
    };
    let tracklist: Vec<ExpectedTrack> = ["Alpha", "Beta", "Gamma"]
        .into_iter()
        .enumerate()
        .map(|(index, title)| ExpectedTrack {
            disc_number: 1,
            track_number: index as i64 + 1,
            duration_seconds: Some(200.0),
            recording_mbid: None,
            title: Some(title.to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        })
        .collect();
    let target = |tracks: Vec<ExpectedTrack>, wanted: Vec<TrackPosition>| SearchTarget {
        artist: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist: tracks,
        barcode: None,
        wanted,
        track: None,
        edition_mode: droppedneedle_acquire::edition::EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let wanted = vec![
        TrackPosition { disc: 1, track: 1 },
        TrackPosition { disc: 1, track: 2 },
    ];

    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_800_000_000_000,
    ));
    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let source = SlskdSource::new(
        Arc::new(repository_with_clock(&mock, MOCK_API_KEY, clock.clone())),
        journal.clone(),
        no_targets(&journal).await,
    );

    // A complete 3-track folder is sliced to the 2 wanted files.
    mock.script_responses(vec![peer(
        "full",
        &[(1, "Alpha"), (2, "Beta"), (3, "Gamma")],
    )]);
    let candidates = source
        .search(&target(tracklist.clone(), wanted.clone()))
        .await
        .expect("search runs");
    assert_eq!(candidates.len(), 1, "{candidates:?}");
    let Pin::Soulseek { files, .. } = &candidates[0].pin else {
        panic!("expected a Soulseek pin");
    };
    assert_eq!(
        files.len(),
        2,
        "only the wanted tracks are pinned: {files:?}"
    );
    let pin_json = serde_json::to_value(&candidates[0].pin).expect("pin json");
    assert!(
        pin_json["files"]
            .as_array()
            .is_some_and(|files| files.iter().all(|file| file.get("position").is_some())),
        "pinned files carry their requested positions: {pin_json}"
    );
    assert_eq!(candidates[0].view.tier, CandidateTier::Recommended);

    // A folder missing one wanted track is Possible and says how many wanted
    // tracks it holds, even when it holds another unrequested album track.
    clock.advance(6 * 60 * 1_000);
    mock.script_responses(vec![peer("short", &[(1, "Alpha"), (3, "Gamma")])]);
    let candidates = source
        .search(&target(tracklist.clone(), wanted.clone()))
        .await
        .expect("search runs");
    assert_eq!(candidates.len(), 1, "{candidates:?}");
    assert_eq!(candidates[0].view.tier, CandidateTier::Possible);
    assert_eq!(candidates[0].view.note.code, CandidateNoteCode::Incomplete);
    assert_eq!(
        candidates[0].view.note.text,
        "Holds 1 of the 2 requested tracks."
    );

    // Without a tracklist the wanted positions are ignored by folder ranking,
    // so folders are still listed instead of every folder being dropped.
    clock.advance(6 * 60 * 1_000);
    mock.script_responses(vec![peer("notracklist", &[(1, "Alpha"), (2, "Beta")])]);
    let candidates = source
        .search(&target(Vec::new(), wanted))
        .await
        .expect("search runs");
    assert_eq!(candidates.len(), 1, "{candidates:?}");
}

/// A health-replace refill keeps the live narrowed `album_wanted`: a stale
/// partial decision listing the cancelled position must not widen the next
/// Soulseek enqueue back to it.
#[tokio::test]
async fn health_replace_refill_keeps_live_narrowed_wanted_over_stale_missing_decision() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::downloads::plan::TaskPlan;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![album_peer("refill-peer", "flac")]);
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    seed_album_task(&journal, "t-health-refill").await;
    let plan: TaskPlan = serde_json::from_value(serde_json::json!({
        "release_mbid": "rel-health",
        "expected_tracks": [
            {"track_number": 1, "disc_number": 1, "duration_seconds": 200.0, "title": "Alpha"},
            {"track_number": 2, "disc_number": 1, "duration_seconds": 201.0, "title": "Beta"},
        ],
        "album_wanted": [{"disc": 1, "track": 2}],
        "health_replace": {
            "targets": [{
                "local_track_id": "track-b",
                "disc": 1,
                "track": 2,
            }],
        },
    }))
    .expect("health replace plan decodes");
    journal
        .run("test.health_refill", move |store| {
            store.set_task_plan("t-health-refill", &plan, 1_000.0)?;
            store.record_import_decision(&ImportDecisionRow {
                task_id: "t-health-refill".to_owned(),
                outcome: ImportOutcome::Partial,
                files_imported: 1,
                checks_json: "[]".to_owned(),
                missing_positions: "[[1,1],[1,2]]".to_owned(),
                decided_at: 1_000.0,
                ..Default::default()
            })
        })
        .await
        .expect("plan and stale decision record");
    let source = SlskdSource::new(
        Arc::new(repository(&mock)),
        journal.clone(),
        no_targets(&journal).await,
    );
    let handle = source
        .enqueue("t-health-refill", 0)
        .await
        .expect("enqueues");
    assert_eq!(
        handle.filenames,
        vec!["@@music\\Artist\\Album\\02 Beta.flac".to_owned()],
        "only the still-wanted position is requested, not the cancelled one"
    );
}

/// A health-replace enqueue during a MusicBrainz outage (empty tracklist)
/// still matches the wanted position by file name and requests only that
/// track, rather than rejecting every folder for lack of a tracklist.
#[tokio::test]
async fn health_replace_enqueue_without_tracklist_matches_wanted_by_file_name() {
    use droppedneedle_acquire::downloads::plan::TaskPlan;
    use droppedneedle_acquire::sources::SlskdSource;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![album_peer("outage-peer", "flac")]);
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    seed_album_task(&journal, "t-health-outage").await;
    let plan: TaskPlan = serde_json::from_value(serde_json::json!({
        "release_mbid": "rel-health",
        "album_wanted": [{"disc": 1, "track": 2}],
        "health_replace": {
            "targets": [{
                "local_track_id": "track-b",
                "disc": 1,
                "track": 2,
            }],
        },
    }))
    .expect("health replace plan decodes");
    journal
        .run("test.health_outage", move |store| {
            store.set_task_plan("t-health-outage", &plan, 1_000.0)
        })
        .await
        .expect("plan records");
    let source = SlskdSource::new(
        Arc::new(repository(&mock)),
        journal.clone(),
        no_targets(&journal).await,
    );
    let handle = source
        .enqueue("t-health-outage", 0)
        .await
        .expect("enqueues without a tracklist");
    assert_eq!(
        handle.filenames,
        vec!["@@music\\Artist\\Album\\02 Beta.flac".to_owned()],
        "only the wanted position is requested, matched by file name"
    );
}
