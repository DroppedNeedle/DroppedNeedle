//! Usenet contract tests: SABnzbd, Newznab, Prowlarr.
//!
//! Coverage of the Usenet module against the in-repo loopback
//! mocks: per-client contract tests plus the live-version-cited quirk
//! tests (SABnzbd 5.0.4 suffix params, the addurl fallback, and the
//! multipart add; Newznab's 202 fallback; Prowlarr's never-logged key).
//! Transport is real HTTP over `127.0.0.1` only: no live contact, ever.

use droppedneedle_acquire::client_error::ClientError;
use droppedneedle_acquire::usenet;

use std::path::PathBuf;
use std::time::Duration;

use crate::common::acquire::no_targets;
use crate::common::bundles::quiet_ticks;
use droppedneedle_acquire::downloads::state::TaskStatus;
use droppedneedle_acquire::downloads::store::TaskRow;
use droppedneedle_acquire::downloads::worker::DownloadWorker;
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_providers::newznab::NewznabIndexers;
use droppedneedle_providers::{ProviderEndpoints, ProviderError, Providers, RequestPriority};
use droppedneedle_testkit::slskd::MockSlskd;
use droppedneedle_testkit::usenet::{
    NewznabMock, NewznabScenario, ProwlarrMock, ProwlarrScenario, SabnzbdMock, ServerGuard,
    serve_loopback,
};
use usenet::newznab::{
    NewznabClient, NewznabError, NewznabIndexer, NewznabIndexerEntry, UsenetRelease,
    normalize_newznab_query, usenet_identity,
};
use usenet::policy::UsenetPolicy;
use usenet::prowlarr::{ProwlarrClient, ProwlarrIndexerInfo, ProwlarrRelease};
use usenet::sabnzbd::{
    HistorySlot, NzbFetchError, NzbGrab, QueueSlot, SabnzbdClient, SabnzbdError, SabnzbdQueue,
    TaskHandle, redact_query_secrets,
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// Newznab calls in these tests are a person's: never queued for long.
const USER: RequestPriority = RequestPriority::UserInitiated;

fn http() -> reqwest::Client {
    reqwest::Client::builder().build().expect("test client")
}

/// The client a direct NZB fetch goes through: it follows no redirect.
fn grab_http() -> reqwest::Client {
    droppedneedle_kernel::http_client::HttpClientFactory::new()
        .expect("http client factory")
        .no_redirect()
        .clone()
}

/// The client a public-only NZB hop goes through: no redirect, public only.
fn public_grab_http() -> reqwest::Client {
    droppedneedle_kernel::http_client::HttpClientFactory::new()
        .expect("http client factory")
        .public_no_redirect()
        .clone()
}

fn sab_client(base: &str) -> SabnzbdClient {
    SabnzbdClient::new(
        http(),
        grab_http(),
        public_grab_http(),
        base,
        "SABKEY",
        3,
        Duration::from_millis(1),
    )
}

fn test_policy() -> UsenetPolicy {
    UsenetPolicy {
        indexer_timeout: TIMEOUT,
        enqueue_timeout: TIMEOUT,
        poll_timeout: TIMEOUT,
        ..UsenetPolicy::v2_defaults()
    }
}

fn queue_for(_mock: &SabnzbdMock, base: &str, mount: PathBuf) -> SabnzbdQueue {
    SabnzbdQueue::new(sab_client(base), base, "SABKEY", mount, test_policy())
}

/// Scratch directory, removed when the test ends.
fn temp_dir(name: &str) -> crate::common::ScratchDir {
    crate::common::ScratchDir::new(name)
}

fn write_file(path: &std::path::Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parents");
    }
    std::fs::write(path, bytes).expect("write");
}

/// A loopback URL nothing answers (listener bound, then dropped).
async fn refused_url(path: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}{path}")
}

// ---------------------------------------------------------------------------
// SABnzbd: suffix params + multipart add.
// ---------------------------------------------------------------------------

/// Verified on SABnzbd 5.0.4: every call appends `output=json` + `apikey`
/// as suffix query params (Lidarr `SabnzbdProxy`); `mode=addfile` is a
/// multipart POST with `cat` (not `category`), the `name` field carrying
/// `{job}.nzb` as `application/x-nzb`, and the validated NZB bytes in the
/// body; and a proxy answering that POST with a 308 costs nothing: the
/// upload is sent again, whole, and the job is added once.
#[tokio::test]
async fn sab_request_wire_shape() {
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let client = sab_client(&base);

    client.version(TIMEOUT).await.expect("version");
    client.queue(TIMEOUT).await.expect("queue");

    let calls = mock.state().api_calls.clone();
    assert_eq!(calls.len(), 2, "suffix params");
    for call in &calls {
        let keys: Vec<&str> = call
            .raw_query
            .split('&')
            .map(|pair| pair.split('=').next().unwrap_or(""))
            .collect();
        assert!(keys.len() >= 3, "params carry mode + suffixes: {keys:?}");
        assert_eq!(
            &keys[keys.len() - 2..],
            &["output", "apikey"],
            "suffix params"
        );
        assert!(call.raw_query.contains("output=json"), "suffix params");
        assert!(call.raw_query.contains("apikey=SABKEY"), "suffix params");
    }

    let mount = temp_dir("addfile");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let handle = queue
        .enqueue_album(
            "t1",
            Some(&format!("{base}/nzb/good")),
            NzbGrab::Direct,
            Some("audio"),
            None,
            None,
        )
        .await
        .expect("enqueue");
    assert_eq!(handle.source, "usenet", "multipart");
    assert_eq!(handle.job_name, "droppedneedle-t1", "multipart");
    assert_eq!(handle.nzo_id, "nzo-test-1", "multipart");

    let calls = mock.state().add_file_requests.clone();
    assert_eq!(calls.len(), 1, "multipart");
    let call = &calls[0];
    let get = |key: &str| {
        call.params
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(get("mode").as_deref(), Some("addfile"), "multipart");
    assert_eq!(
        get("nzbname").as_deref(),
        Some("droppedneedle-t1"),
        "multipart"
    );
    assert_eq!(get("cat").as_deref(), Some("audio"), "multipart");
    assert!(get("category").is_none(), "cat, never category, on add");

    let content_type = call.content_type.clone().unwrap_or_default();
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "multipart: {content_type}"
    );
    let body = String::from_utf8_lossy(&call.body);
    assert!(
        body.contains("name=\"name\"; filename=\"droppedneedle-t1.nzb\""),
        "multipart: {body}"
    );
    assert!(body.contains("application/x-nzb"), "multipart: {body}");
    assert!(body.contains("<nzb"), "multipart: {body}");

    let mock = SabnzbdMock::new();
    mock.state().addfile_redirect_308 = 1;
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("addfile-308");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let handle = queue
        .enqueue_album(
            "t1",
            Some(&format!("{base}/nzb/good")),
            NzbGrab::Direct,
            Some("audio"),
            None,
            None,
        )
        .await
        .expect("enqueue");
    assert_eq!(handle.nzo_id, "nzo-test-1", "308");
    let calls = mock.state().add_file_requests.clone();
    assert_eq!(calls.len(), 1, "308: the job is added once");
    assert!(
        String::from_utf8_lossy(&calls[0].body).contains("<nzb"),
        "308: the upload is sent whole"
    );
}

/// A no-response transport failure falls back to `addurl`: SABnzbd
/// fetches the enclosure itself, for indexers only it can reach. A
/// deterministic content rejection (indexer error page, not an NZB) never
/// does: the indexer answered, so SABnzbd would fetch the same error page.
#[tokio::test]
async fn sab_enqueue_falls_back_only_on_transport_failure() {
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("addurl");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let nzb_url = refused_url("/getnzb/x.nzb?apikey=SECRET").await;
    let handle = queue
        .enqueue_album(
            "t9",
            Some(&nzb_url),
            NzbGrab::Direct,
            Some("audio"),
            None,
            None,
        )
        .await
        .expect("addurl fallback");

    assert_eq!(handle.job_name, "droppedneedle-t9", "fallback");
    assert_eq!(handle.nzo_id, "nzo-test-1", "fallback");
    assert!(mock.state().add_file_requests.is_empty(), "fallback");
    let calls = mock.state().add_url_requests.clone();
    assert_eq!(calls.len(), 1, "fallback");
    let get = |key: &str| {
        calls[0]
            .params
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(get("mode").as_deref(), Some("addurl"), "fallback");
    assert_eq!(get("name").as_deref(), Some(nzb_url.as_str()), "fallback");
    assert_eq!(
        get("nzbname").as_deref(),
        Some("droppedneedle-t9"),
        "fallback"
    );

    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("rejection");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let err = queue
        .enqueue_album(
            "t2",
            Some(&format!("{base}/nzb/errorpage")),
            NzbGrab::Direct,
            None,
            None,
            None,
        )
        .await
        .expect_err("content rejection fails");
    assert!(err.to_string().contains("non-NZB body"), "rejection: {err}");
    assert!(mock.state().add_file_requests.is_empty(), "rejection");
    assert!(mock.state().add_url_requests.is_empty(), "rejection");

    // The raw client marks the rejection for blocklist handling.
    let client = sab_client(&base);
    let err = client
        .fetch_nzb(&format!("{base}/nzb/errorpage"), TIMEOUT)
        .await
        .expect_err("rejection");
    assert!(
        matches!(err, NzbFetchError::ContentRejection { .. }),
        "rejection: {err:?}"
    );
}

/// A Prowlarr or plugin release's NZB link redirects only where an
/// indexer's grab may go: an http or https address with no credentials.
/// Such a hop is followed. Any other ends the grab, and the link is never
/// handed to SABnzbd, which would follow the redirect itself.
#[tokio::test]
async fn a_direct_nzb_link_redirects_only_where_a_grab_goes() {
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("nzb-hops");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let link = format!("{base}/nzb/hop");

    mock.statuses().redirect_next(&format!("{base}/nzb/good"));
    queue
        .enqueue_album("t-hop", Some(&link), NzbGrab::Direct, None, None, None)
        .await
        .expect("a web hop is followed");
    assert_eq!(mock.state().add_file_requests.len(), 1);

    for location in [
        "http://user:secret@127.0.0.1:9/x.nzb",
        "ftp://127.0.0.1:9/x.nzb",
    ] {
        mock.statuses().redirect_next(location);
        let err = queue
            .enqueue_album("t-refused", Some(&link), NzbGrab::Direct, None, None, None)
            .await
            .expect_err("the hop is refused");
        assert!(
            matches!(err, SabnzbdError::RejectedNzb),
            "{location}: {err:?}"
        );
    }
    assert_eq!(
        mock.state().add_file_requests.len(),
        1,
        "nothing more added"
    );
    assert!(
        mock.state().add_url_requests.is_empty(),
        "never handed to SABnzbd"
    );
}

/// A direct fetch refuses a link that is not a plain web address, and the
/// queue never falls back to addurl for it: the address is a policy
/// refusal, not a transport failure.
#[tokio::test]
async fn a_direct_nzb_refusal_never_falls_back_to_addurl() {
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("nzb-refused");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let client = sab_client(&base);

    for refused in [
        "ftp://indexer.test/x.nzb",
        "file:///etc/passwd",
        "https://user:secret@indexer.test/x.nzb",
    ] {
        let err = client
            .fetch_nzb(refused, TIMEOUT)
            .await
            .expect_err("the link is refused");
        assert!(
            matches!(err, NzbFetchError::Refused(_)),
            "{refused}: {err:?}"
        );
        let err = queue
            .enqueue_album(
                "t-refused",
                Some(refused),
                NzbGrab::Direct,
                None,
                None,
                None,
            )
            .await
            .expect_err("the link is refused");
        assert!(
            matches!(err, SabnzbdError::RejectedNzb),
            "{refused}: {err:?}"
        );
    }
    assert!(mock.state().add_file_requests.is_empty());
    assert!(
        mock.state().add_url_requests.is_empty(),
        "a refused link is never handed to SABnzbd"
    );
}

/// A release the indexer no longer has is told from every other failed
/// grab on a direct link: code 300 under a 2xx or a 4xx, and 404 and 410,
/// are `Gone`; a refused key, a limit, an outage or any other 4xx are
/// still a plain refusal, and an error page that is not code 300 is still a
/// rejected body. Both clients carry the verdict.
#[tokio::test]
async fn a_direct_nzb_link_tells_a_gone_release_from_other_failures() {
    use axum::http::{StatusCode, Uri};
    use droppedneedle_acquire::usenet::nzbget::NzbgetError;

    const GONE: &str =
        r#"<?xml version="1.0" encoding="UTF-8"?><error code="300" description="No such item"/>"#;
    const KEY: &str =
        r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#;
    const LIMIT: &str =
        r#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#;
    const DISABLED: &str =
        r#"<?xml version="1.0"?><error code="410" description="Indexer is disabled"/>"#;
    const NO_FUNCTION: &str =
        r#"<?xml version="1.0"?><error code="202" description="No such function"/>"#;
    const NZB: &str = r#"<?xml version="1.0" encoding="utf-8"?><!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd"><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"/>"#;

    // `/<status>/<body>`: the status and the named body, whatever the link.
    let router = axum::Router::new().fallback(axum::routing::get(|uri: Uri| async move {
        let mut parts = uri.path().trim_matches('/').split('/');
        let status = parts.next().and_then(|raw| raw.parse::<u16>().ok());
        let body = match parts.next() {
            Some("gone") => GONE,
            Some("key") => KEY,
            Some("limit") => LIMIT,
            Some("disabled") => DISABLED,
            Some("html") => "<html><title>Not found</title></html>",
            Some("json") => r#"{"error":"gone"}"#,
            Some("function") => NO_FUNCTION,
            Some("nzb") => NZB,
            _ => "",
        };
        (
            StatusCode::from_u16(status.unwrap_or(500)).expect("status"),
            body,
        )
    }));
    let (base, _server) = serve_loopback(router).await.expect("link serves");
    let mock = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("gone-direct");
    let client = sab_client(&sab_base);
    let queue = queue_for(&mock, &sab_base, mount.to_path_buf());

    #[derive(Debug, PartialEq)]
    enum Seen {
        Nzb,
        Gone,
        Refused(u16),
        Rejected,
    }
    let cases = [
        ("200/nzb", Seen::Nzb),
        ("200/gone", Seen::Gone),
        ("200/function", Seen::Rejected),
        ("200/key", Seen::Rejected),
        ("404/none", Seen::Gone),
        ("410/none", Seen::Gone),
        ("404/html", Seen::Gone),
        ("410/json", Seen::Gone),
        ("410/gone", Seen::Gone),
        // A 404 or 410 whose body is an indexer error of another code speaks
        // about the request, not the release.
        ("404/limit", Seen::Refused(404)),
        ("404/key", Seen::Refused(404)),
        ("410/disabled", Seen::Refused(410)),
        ("410/function", Seen::Refused(410)),
        ("400/gone", Seen::Gone),
        ("409/gone", Seen::Gone),
        ("400/none", Seen::Refused(400)),
        ("400/key", Seen::Refused(400)),
        ("401/gone", Seen::Refused(401)),
        ("403/gone", Seen::Refused(403)),
        ("429/gone", Seen::Refused(429)),
        ("500/gone", Seen::Refused(500)),
        ("503/none", Seen::Refused(503)),
    ];
    for (path, expected) in cases {
        let url = format!("{base}/{path}");
        let seen = match client.fetch_nzb(&url, TIMEOUT).await {
            Ok(_) => Seen::Nzb,
            Err(NzbFetchError::Gone) => Seen::Gone,
            Err(NzbFetchError::Definitive { status, .. }) => Seen::Refused(status),
            Err(NzbFetchError::ContentRejection { .. }) => Seen::Rejected,
            Err(other) => panic!("{path}: {other:?}"),
        };
        assert_eq!(seen, expected, "{path}");
    }

    // SABnzbd and NZBGet each name it, and hand the client nothing.
    for path in ["200/gone", "404/none", "410/none", "400/gone"] {
        let url = format!("{base}/{path}");
        let err = queue
            .enqueue_album("t-gone", Some(&url), NzbGrab::Direct, None, None, None)
            .await
            .expect_err("the release is gone");
        assert!(matches!(err, SabnzbdError::NzbGone), "{path}: {err:?}");
        assert!(!err.to_string().contains("127.0.0.1"), "{err}");
    }
    for path in ["404/limit", "410/disabled"] {
        let url = format!("{base}/{path}");
        let err = queue
            .enqueue_album("t-gone", Some(&url), NzbGrab::Direct, None, None, None)
            .await
            .expect_err("the grab fails");
        assert!(
            matches!(err, SabnzbdError::NzbRefused { .. }),
            "{path}: {err:?}"
        );
    }
    assert!(mock.state().add_file_requests.is_empty());
    assert!(mock.state().add_url_requests.is_empty());

    let nzbget = droppedneedle_testkit::nzbget::NzbgetMock::new();
    let (nzbget_base, _nzbget_server) = serve_loopback(nzbget.router()).await.expect("serves");
    let nzbget_queue = usenet::nzbget::NzbgetQueue::new(
        usenet::nzbget::NzbgetClient::new(
            http(),
            grab_http(),
            public_grab_http(),
            &nzbget_base,
            "",
            "",
            3,
            Duration::from_millis(1),
        ),
        &nzbget_base,
        mount.join("nzbget"),
        test_policy(),
    );
    for path in ["200/gone", "404/none", "410/none"] {
        let url = format!("{base}/{path}");
        let err = nzbget_queue
            .enqueue_album("t-gone", Some(&url), NzbGrab::Direct, None, None, None)
            .await
            .expect_err("the release is gone");
        assert!(matches!(err, NzbgetError::NzbGone), "{path}: {err:?}");
    }
    assert!(nzbget.calls_to("append").is_empty());
}

/// A native indexer's grab that its client refuses by policy is a definite
/// answer: the URL is never handed to SABnzbd's addurl.
#[tokio::test]
async fn a_newznab_policy_refusal_never_falls_back_to_addurl() {
    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("nzb-indexer-refused");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let indexer = newznab_client(&base, "idx", "Indexer");

    let err = queue
        .enqueue_album(
            "t-invalid",
            Some("ftp://indexer.test/x.nzb"),
            NzbGrab::Indexer(&indexer),
            None,
            None,
            None,
        )
        .await
        .expect_err("the link is refused");
    assert!(matches!(err, SabnzbdError::RejectedNzb), "{err:?}");

    let hop = format!("{base}/nzb/hop");
    mock.statuses()
        .redirect_next("http://user:secret@127.0.0.1:9/x.nzb");
    let err = queue
        .enqueue_album(
            "t-redirect",
            Some(&hop),
            NzbGrab::Indexer(&indexer),
            None,
            None,
            None,
        )
        .await
        .expect_err("the hop is refused");
    assert!(matches!(err, SabnzbdError::RejectedNzb), "{err:?}");

    assert!(mock.state().add_file_requests.is_empty());
    assert!(
        mock.state().add_url_requests.is_empty(),
        "a refused grab is never handed to SABnzbd"
    );
}

/// A SABnzbd that refuses the name in its address says so on the health
/// card, and is never read as a refused key.
#[tokio::test]
async fn sab_host_not_whitelisted_names_the_whitelist() {
    use droppedneedle_testkit::usenet::SabErrorForm;

    let mock = SabnzbdMock::new();
    mock.state().api_error = Some(SabErrorForm::HostNotWhitelisted);
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");

    let err = sab_client(&base)
        .version(TIMEOUT)
        .await
        .expect_err("refused");
    assert!(!err.is_auth(), "not a key problem: {err:?}");

    let mount = temp_dir("sab-host-refused");
    let health = queue_for(&mock, &base, mount.to_path_buf())
        .health_check()
        .await;
    assert_eq!(health.status, "error");
    assert!(
        health.message.contains("host whitelist"),
        "{}",
        health.message
    );
}

/// All three SABnzbd error forms, plus auth detection by message. Idempotent
/// GETs retry 5xx with backoff; queue mutations never retry (a retried add
/// could double-add the job).
#[tokio::test]
async fn sab_errors_and_retry_discipline() {
    use droppedneedle_testkit::usenet::SabErrorForm;

    let mock = SabnzbdMock::new();
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let client = sab_client(&base);

    mock.state().api_error = Some(SabErrorForm::JsonFalse("nope".to_owned()));
    let err = client.queue(TIMEOUT).await.expect_err("json false");
    assert_eq!(err.to_string(), "nope", "error forms");
    assert!(!err.is_auth(), "error forms");

    mock.state().api_error = Some(SabErrorForm::JsonFalseString("stringly".to_owned()));
    let err = client.queue(TIMEOUT).await.expect_err("stringly false");
    assert_eq!(err.to_string(), "stringly", "error forms");

    mock.state().api_error = Some(SabErrorForm::PlainText("boom".to_owned()));
    let err = client.queue(TIMEOUT).await.expect_err("plain text");
    assert_eq!(err.to_string(), "boom", "error forms");

    mock.state().api_error = Some(SabErrorForm::JsonFalse("API Key Incorrect".to_owned()));
    let err = client.queue(TIMEOUT).await.expect_err("auth");
    assert!(err.is_auth(), "error forms: {err:?}");

    mock.state().api_error = Some(SabErrorForm::JsonFalse("API key required".to_owned()));
    let err = client.queue(TIMEOUT).await.expect_err("auth");
    assert!(err.is_auth(), "error forms: {err:?}");

    mock.state().api_error = None;
    client.queue(TIMEOUT).await.expect("recovered");

    let mock = SabnzbdMock::new();
    mock.state().queue_fail_500 = 2;
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let client = sab_client(&base);

    client.queue(TIMEOUT).await.expect("retried queue");
    let queue_calls = mock
        .state()
        .api_calls
        .iter()
        .filter(|call| call.raw_query.contains("mode=queue"))
        .count();
    assert_eq!(queue_calls, 3, "retry: two blips + success");

    mock.state().addfile_fail_500 = 1;
    let err = client
        .add_file("job", b"<?xml <nzb/>", None, None, None, TIMEOUT)
        .await
        .expect_err("add is not retried");
    assert!(
        matches!(&err, SabnzbdError::Client(ClientError::Unavailable { detail, .. }) if detail == "HTTP 500"),
        "retry: {err:?}"
    );
    let add_calls = mock
        .state()
        .api_calls
        .iter()
        .filter(|call| call.raw_query.contains("mode=addfile"))
        .count();
    assert_eq!(add_calls, 1, "mutations fire exactly once");
}

fn handle(job: &str, nzo: &str) -> TaskHandle {
    TaskHandle {
        source: "usenet".to_owned(),
        job_name: job.to_owned(),
        nzo_id: nzo.to_owned(),
    }
}

async fn status_for(
    mock: &SabnzbdMock,
    queue: &SabnzbdQueue,
    job: &str,
    nzo: &str,
) -> usenet::sabnzbd::TaskStatus {
    let _ = mock;
    queue.get_status(&handle(job, nzo)).await.expect("status")
}

/// The queue→history walk: only true `Downloading` is active; queued
/// states stay `queued`; post-processing holds 100% as `processing`;
/// history maps completed/failed/deleted; ambiguity refuses to guess.
#[tokio::test]
async fn sab_status_walk() {
    // Downloading: active, bytes from the stringly megabytes.
    let mock = SabnzbdMock::new();
    mock.queue_job(
        "nzo-1",
        "droppedneedle-a",
        "Downloading",
        "100.0",
        "25.0",
        "75",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("walk");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let status = status_for(&mock, &queue, "droppedneedle-a", "nzo-1").await;
    assert_eq!(status.status, "downloading");
    assert!(status.has_active_transfer);
    assert_eq!(status.matched_transfers, 1);
    assert_eq!(status.bytes_total, 100 * 1024 * 1024);
    assert_eq!(status.bytes_downloaded, 75 * 1024 * 1024);
    assert_eq!(status.progress_percent, 75.0);

    // Queued-family states move 0 bytes: never active transfers.
    for state in ["Queued", "Grabbing", "Paused"] {
        let mock = SabnzbdMock::new();
        mock.queue_job("nzo-q", "droppedneedle-q", state, "100.0", "100.0", "0");
        let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
        let queue = queue_for(&mock, &base, mount.to_path_buf());
        let status = status_for(&mock, &queue, "droppedneedle-q", "nzo-q").await;
        assert_eq!(status.status, "queued", "{state}");
        assert!(!status.has_active_transfer, "{state}");
    }

    // Post-download phases: all bytes in, bar held at 100%.
    let mock = SabnzbdMock::new();
    mock.queue_job(
        "nzo-p",
        "droppedneedle-p",
        "Verifying",
        "100.0",
        "100.0",
        "0",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let status = status_for(&mock, &queue, "droppedneedle-p", "nzo-p").await;
    assert_eq!(status.status, "processing");
    assert!(!status.has_active_transfer);
    assert_eq!(status.progress_percent, 100.0);
    assert_eq!(status.bytes_downloaded, status.bytes_total);

    // History: completed, failed (verbatim message), deleted (terminal).
    let mock = SabnzbdMock::new();
    mock.history_job(
        "nzo-c",
        "job-c",
        "Completed",
        "/data/Downloads/complete/job-c",
        42,
        "",
    );
    mock.history_job("nzo-f", "job-f", "Failed", "", 10, "out of articles");
    mock.history_job("nzo-d", "job-d", "Deleted", "", 0, "");
    mock.history_job("nzo-x", "job-x", "Extracting", "", 99, "");
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let status = status_for(&mock, &queue, "job-c", "nzo-c").await;
    assert_eq!(status.status, "completed");
    assert_eq!((status.bytes_total, status.bytes_downloaded), (42, 42));
    let status = status_for(&mock, &queue, "job-f", "nzo-f").await;
    assert_eq!(status.status, "failed");
    assert_eq!(status.error.as_deref(), Some("out of articles"));
    let status = status_for(&mock, &queue, "job-d", "nzo-d").await;
    assert_eq!(status.status, "failed");
    assert_eq!(status.error.as_deref(), Some("job removed from SABnzbd"));
    let status = status_for(&mock, &queue, "job-x", "nzo-x").await;
    assert_eq!(status.status, "processing");
    assert_eq!(status.progress_percent, 100.0);

    // Missing everywhere: just added or gone, never reported as live.
    let status = status_for(&mock, &queue, "job-?", "nzo-?").await;
    assert_eq!(status.status, "missing");
    assert_eq!(status.matched_transfers, 0);

    // Ambiguous identity: two rows, one handle, no guessing.
    let mock = SabnzbdMock::new();
    mock.queue_job("nzo-amb", "job-one", "Downloading", "1.0", "1.0", "0");
    mock.queue_job("nzo-amb", "job-two", "Queued", "1.0", "1.0", "0");
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let err = queue
        .get_status(&handle("", "nzo-amb"))
        .await
        .expect_err("ambiguous");
    assert!(matches!(err, SabnzbdError::AmbiguousIdentity));

    std::fs::remove_dir_all(&mount).ok();
}

/// History is queried by `nzo_ids` ALONE when known: also passing
/// `search=job_name` risks an AND that drops renamed rows.
#[tokio::test]
async fn sab_history_filter_nzo_only() {
    let mock = SabnzbdMock::new();
    mock.history_job("nzo-1", "renamed-by-sab", "Completed", "", 1, "");
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("filter");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let status = queue
        .get_status(&handle("droppedneedle-t", "nzo-1"))
        .await
        .expect("status");
    assert_eq!(status.status, "completed");
    let calls = mock.state().history_requests.clone();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0]
            .iter()
            .any(|(key, value)| key == "nzo_ids" && value == "nzo-1")
    );
    assert!(
        !calls[0].iter().any(|(key, _)| key == "search"),
        "{calls:?}"
    );

    // Without an nzo_id the job_name search is the crash-recovery fallback.
    let status = queue
        .get_status(&handle("renamed-by-sab", ""))
        .await
        .expect("status");
    assert_eq!(status.status, "completed");
    let calls = mock.state().history_requests.clone();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].iter().any(|(key, _)| key == "search"));

    std::fs::remove_dir_all(&mount).ok();
}

/// Abort and discard split ownership: queue bytes and failed history go
/// with `del_files=1`; completed output is never client-owned.
#[tokio::test]
async fn sab_abort_and_discard_ownership() {
    let mock = SabnzbdMock::new();
    mock.queue_job("nzo-live", "job-live", "Downloading", "10.0", "5.0", "50");
    mock.history_job(
        "nzo-fail",
        "job-fail",
        "Failed",
        "/incomplete/job-fail",
        5,
        "bad",
    );
    mock.history_job(
        "nzo-done",
        "job-done",
        "Completed",
        "/data/Downloads/complete/job-done",
        9,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("abort");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    assert!(
        queue
            .abort(&handle("job-live", "nzo-live"))
            .await
            .expect("abort queue")
    );
    assert!(
        queue
            .abort(&handle("job-fail", "nzo-fail"))
            .await
            .expect("abort failed")
    );
    assert!(
        !queue
            .abort(&handle("job-done", "nzo-done"))
            .await
            .expect("abort done")
    );
    assert!(
        queue
            .abort(&handle("job-gone", "nzo-gone"))
            .await
            .expect("abort gone")
    );

    let deletes = mock.state().delete_requests.clone();
    assert_eq!(deletes.len(), 2);
    let flag = |call: &Vec<(String, String)>, key: &str| {
        call.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(flag(&deletes[0], "mode").as_deref(), Some("queue"));
    assert_eq!(flag(&deletes[0], "del_files").as_deref(), Some("1"));
    assert_eq!(flag(&deletes[1], "mode").as_deref(), Some("history"));
    assert_eq!(flag(&deletes[1], "del_files").as_deref(), Some("1"));
    assert_eq!(flag(&deletes[1], "archive").as_deref(), Some("0"));
    assert_eq!(
        mock.state().deleted_storage,
        vec!["/incomplete/job-fail".to_owned()]
    );

    // Discard after durable local cleanup: completed MUST use del_files=0.
    assert!(
        queue
            .discard_client_artifacts(&handle("job-done", "nzo-done"))
            .await
            .expect("discard")
    );
    let deletes = mock.state().delete_requests.clone();
    assert_eq!(deletes.len(), 3);
    assert_eq!(flag(&deletes[2], "mode").as_deref(), Some("history"));
    assert_eq!(flag(&deletes[2], "del_files").as_deref(), Some("0"));
    assert!(mock.state().retained_completed_storage.is_empty());

    std::fs::remove_dir_all(&mount).ok();
}

/// A job's output is read only from its own folder: a job folder that is
/// a link (here to the downloads folder itself) is not read by the
/// diagnosis, and a link inside a job folder is not a file, so neither
/// counts as resolvable; and a job whose storage is
/// SABnzbd's complete folder itself names no job folder, so nothing in the
/// downloads folder is read as that job's output, though other jobs' files
/// sit there.
#[tokio::test]
async fn sab_job_output_never_reaches_past_its_folder() {
    #[cfg(unix)]
    {
        let mount = temp_dir("diag-link");
        write_file(&mount.join("loose.flac"), b"FLAC");
        std::os::unix::fs::symlink(".", mount.join("evil")).expect("link");
        std::fs::create_dir(mount.join("linkonly")).expect("dir");
        std::os::unix::fs::symlink("../loose.flac", mount.join("linkonly/track.flac"))
            .expect("link");
        let mock = SabnzbdMock::new();
        for job in ["evil", "linkonly"] {
            let storage = format!("/data/Downloads/complete/{job}");
            mock.history_job(&format!("nzo-{job}"), job, "Completed", &storage, 4, "");
        }
        let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
        let queue = queue_for(&mock, &base, mount.to_path_buf());

        let diagnosis = queue.diagnose_downloads_mount().await;
        assert_eq!(diagnosis.sampled_downloads, 1, "linked job folder unread");
        assert_eq!(diagnosis.resolvable_downloads, 0, "a link is not a file");
    }

    let mount = temp_dir("complete-root");
    write_file(&mount.join("other-job/track.flac"), b"FLAC");
    write_file(&mount.join("loose.flac"), b"FLAC");
    let mock = SabnzbdMock::new();
    mock.history_job(
        "nzo-root",
        "job-root",
        "Completed",
        "/data/Downloads/complete",
        4,
        "",
    );
    mock.history_job("nzo-slash", "job-slash", "Completed", "/", 4, "");
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    for job in [
        handle("job-root", "nzo-root"),
        handle("job-slash", "nzo-slash"),
    ] {
        let material = queue.inspect_materialization(&job).await.expect("done");
        assert_eq!(material.state, "completed", "complete folder");
        assert_eq!(
            material.workspace_path, "",
            "complete folder: {}",
            material.remote_storage
        );
    }
    assert_eq!(
        queue.diagnose_downloads_mount().await.resolvable_downloads,
        0,
        "complete folder"
    );
}

/// Materialization evidence and the mount-health split: a missing mount
/// root is an environment fault; an empty per-job folder is not. The
/// storage remap, as the mount diagnosis reads it: `complete_dir` prefix
/// strip, backslash folding for a Windows-native SAB, basename fallback.
#[tokio::test]
async fn sab_materialization_and_mount() {
    let mount = temp_dir("material");
    write_file(&mount.join("job1/track.flac"), b"FLAC");
    let mock = SabnzbdMock::new();
    mock.queue_job("nzo-live", "job-live", "Downloading", "10.0", "5.0", "50");
    mock.history_job(
        "nzo-1",
        "job1",
        "Completed",
        "/data/Downloads/complete/job1",
        4,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let material = queue
        .inspect_materialization(&handle("job-live", "nzo-live"))
        .await
        .expect("active");
    assert_eq!(material.state, "active");
    assert_eq!(material.nzo_id, "nzo-live");
    assert!(material.mount_healthy);

    let material = queue
        .inspect_materialization(&handle("job1", "nzo-1"))
        .await
        .expect("done");
    assert_eq!(material.state, "completed");
    assert_eq!(material.remote_storage, "/data/Downloads/complete/job1");
    assert_eq!(
        material.workspace_path,
        mount.join("job1").display().to_string()
    );

    let material = queue
        .inspect_materialization(&handle("job-?", "nzo-?"))
        .await
        .expect("missing");
    assert_eq!(material.state, "missing");
    assert!(material.mount_healthy);

    let broken = queue_for(&mock, &base, mount.join("no-such-mount"));
    let material = broken
        .inspect_materialization(&handle("job-?", "nzo-?"))
        .await
        .expect("missing");
    assert!(!material.mount_healthy);

    let diagnosis = queue.diagnose_downloads_mount().await;
    assert!(diagnosis.supported);
    assert_eq!(diagnosis.completed_downloads, 1);
    assert_eq!(diagnosis.sampled_downloads, 1);
    assert_eq!(diagnosis.resolvable_downloads, 1);
    assert!(diagnosis.mount_has_files);
    assert!(diagnosis.mount_readable);
    assert_eq!(
        diagnosis.client_downloads_dir.as_deref(),
        Some("/data/Downloads/complete")
    );

    // Newer jobs: one moved out after import (not sampled), one with its
    // file in a subfolder, one holding only empty folders.
    write_file(&mount.join("nested/album/track.flac"), b"FLAC");
    std::fs::create_dir_all(mount.join("empty/sub")).expect("empty dirs");
    mock.state().history_slots.clear();
    for job in ["moved", "nested", "empty"] {
        let storage = format!("/data/Downloads/complete/{job}");
        mock.history_job(&format!("nzo-{job}"), job, "Completed", &storage, 4, "");
    }
    let diagnosis = queue.diagnose_downloads_mount().await;
    assert_eq!(diagnosis.completed_downloads, 3);
    assert_eq!(diagnosis.sampled_downloads, 2, "moved job not sampled");
    assert_eq!(diagnosis.resolvable_downloads, 1, "file at any depth");
    // A wrong mount: no job folder there, and the root does not read.
    let diagnosis = broken.diagnose_downloads_mount().await;
    assert_eq!(diagnosis.sampled_downloads, 0);
    assert!(!diagnosis.mount_readable);

    let health = queue.health_check().await;
    assert_eq!(health.status, "ok");
    assert_eq!(health.version.as_deref(), Some("5.0.4"));
    assert!(queue.is_configured());
    assert_eq!(queue.client_name(), "sabnzbd");
    assert!(
        queue
            .get_categories()
            .await
            .expect("cats")
            .contains(&"audio".to_owned())
    );

    // Backslash paths from a Windows-native SAB fold before the remap.
    let windows = SabnzbdMock::new();
    windows.state().complete_dir = "C:\\data\\complete".to_owned();
    windows.history_job(
        "nzo-2",
        "job1",
        "Completed",
        "C:\\data\\complete\\job1",
        4,
        "",
    );
    // Prefix mismatch falls back to the job-folder basename.
    let elsewhere = SabnzbdMock::new();
    elsewhere.history_job("nzo-3", "job1", "Completed", "/elsewhere/job1", 4, "");
    for (mock, nzo) in [(windows, "nzo-2"), (elsewhere, "nzo-3")] {
        let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
        let queue = queue_for(&mock, &base, mount.to_path_buf());
        let diagnosis = queue.diagnose_downloads_mount().await;
        assert_eq!(diagnosis.resolvable_downloads, 1, "remap {nzo}");
    }

    std::fs::remove_dir_all(&mount).ok();
}

/// A category with an absolute folder outside SABnzbd's complete folder:
/// the job's `storage` lies under that folder, and the downloads mount is
/// set to it. The job's own category supplies the root, so the folder is
/// found; another category's folder, a relative folder, and the category
/// folder itself map to nothing.
#[tokio::test]
async fn sab_job_in_a_category_folder_outside_the_complete_folder() {
    let mount = temp_dir("category-folder");
    write_file(&mount.join("droppedneedle-t1-0/track.flac"), b"FLAC");
    let mock = SabnzbdMock::new();
    mock.state()
        .category_dirs
        .insert("audio".to_owned(), "/media/music/complete".to_owned());
    mock.state()
        .category_dirs
        .insert("movies".to_owned(), "/media/films".to_owned());
    mock.history_job(
        "nzo-cat",
        "droppedneedle-t1-0",
        "Completed",
        "/media/music/complete/droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-other",
        "droppedneedle-t2-0",
        "Completed",
        "/media/films/droppedneedle-t2-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-root",
        "droppedneedle-t3-0",
        "Completed",
        "/media/music/complete",
        4,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let material = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-cat"))
        .await
        .expect("done");
    assert_eq!(material.state, "completed");
    assert_eq!(
        material.remote_storage,
        "/media/music/complete/droppedneedle-t1-0"
    );
    assert_eq!(
        material.workspace_path,
        mount.join("droppedneedle-t1-0").display().to_string(),
        "the job's category folder is its root"
    );

    for (job, nzo, why) in [
        (
            "droppedneedle-t2-0",
            "nzo-other",
            "another category's folder",
        ),
        (
            "droppedneedle-t3-0",
            "nzo-root",
            "the category folder itself",
        ),
    ] {
        let material = queue
            .inspect_materialization(&handle(job, nzo))
            .await
            .expect("done");
        assert_eq!(material.workspace_path, "", "{why}");
    }

    // A relative category folder lies below the complete folder, so it
    // adds no root of its own.
    mock.state()
        .category_dirs
        .insert("audio".to_owned(), "music".to_owned());
    let material = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-cat"))
        .await
        .expect("done");
    assert_eq!(material.workspace_path, "", "a relative category folder");

    std::fs::remove_dir_all(&mount).ok();
}

/// Hardening on category folder mapping: root-only, traversal, flat-unpack
/// `*`, sibling-prefix, and Windows drive-relative paths map to nothing,
/// while trailing slashes, Windows drive paths, UNC paths, and
/// case-insensitive (with exact preference) category lookups resolve.
#[tokio::test]
async fn sab_category_folder_hardening_and_windows_unc_paths() {
    let mount = temp_dir("category-folder-hardening");
    let expected = mount.join("droppedneedle-t1-0").display().to_string();
    let mock = SabnzbdMock::new();
    mock.history_job(
        "nzo-posix",
        "droppedneedle-t1-0",
        "Completed",
        "/media/music/complete/droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-sibling",
        "droppedneedle-t2-0",
        "Completed",
        "/media/music/complete-2/droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-win",
        "droppedneedle-t3-0",
        "Completed",
        "D:\\Music\\Complete\\droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-unc",
        "droppedneedle-t4-0",
        "Completed",
        "\\\\nas\\music\\droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-drive-rel",
        "droppedneedle-t5-0",
        "Completed",
        "D:music\\droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-bs-rel",
        "droppedneedle-t6-0",
        "Completed",
        "\\music\\droppedneedle-t1-0",
        4,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    for (dir, job, nzo, why) in [
        ("/", "droppedneedle-t1-0", "nzo-posix", "root-only /"),
        ("\\", "droppedneedle-t1-0", "nzo-posix", "root-only \\"),
        ("/.", "droppedneedle-t1-0", "nzo-posix", "root-only /."),
        ("/..", "droppedneedle-t1-0", "nzo-posix", "traversal /.."),
        (
            "/media/music/..",
            "droppedneedle-t1-0",
            "nzo-posix",
            "traversal /media/music/..",
        ),
        (
            "/media/music/complete*",
            "droppedneedle-t1-0",
            "nzo-posix",
            "trailing * flat-unpack",
        ),
        (
            "/media/music/complete/*",
            "droppedneedle-t1-0",
            "nzo-posix",
            "trailing /* flat-unpack",
        ),
        (
            "/media/music/complete",
            "droppedneedle-t2-0",
            "nzo-sibling",
            "sibling prefix complete-2",
        ),
        (
            "D:music",
            "droppedneedle-t5-0",
            "nzo-drive-rel",
            "Windows drive-relative D:music",
        ),
        (
            "\\music",
            "droppedneedle-t6-0",
            "nzo-bs-rel",
            "Windows drive-relative \\music",
        ),
    ] {
        mock.state()
            .category_dirs
            .insert("audio".to_owned(), dir.to_owned());
        let material = queue
            .inspect_materialization(&handle(job, nzo))
            .await
            .expect("done");
        assert_eq!(material.workspace_path, "", "{why}");
    }

    for (dir, job, nzo, why) in [
        (
            "/media/music/complete/",
            "droppedneedle-t1-0",
            "nzo-posix",
            "trailing slash",
        ),
        (
            "D:\\Music\\Complete",
            "droppedneedle-t3-0",
            "nzo-win",
            "Windows absolute path",
        ),
        (
            "\\\\nas\\music",
            "droppedneedle-t4-0",
            "nzo-unc",
            "UNC path",
        ),
    ] {
        mock.state()
            .category_dirs
            .insert("audio".to_owned(), dir.to_owned());
        let material = queue
            .inspect_materialization(&handle(job, nzo))
            .await
            .expect("done");
        assert_eq!(material.workspace_path, expected, "{why}");
    }

    // Case-insensitive category match when exact case is absent.
    {
        let mut state = mock.state();
        state.categories = vec!["AUDIO".to_owned()];
        state.category_dirs.clear();
        state
            .category_dirs
            .insert("AUDIO".to_owned(), "/media/music/complete".to_owned());
    }
    let material = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-posix"))
        .await
        .expect("done");
    assert_eq!(
        material.workspace_path, expected,
        "case-insensitive category match"
    );

    // Exact-case category match takes precedence over an earlier case-folded row.
    {
        let mut state = mock.state();
        state.categories = vec!["AUDIO".to_owned(), "audio".to_owned()];
        state.category_dirs.clear();
        state
            .category_dirs
            .insert("AUDIO".to_owned(), "/media/other".to_owned());
        state
            .category_dirs
            .insert("audio".to_owned(), "/media/music/complete".to_owned());
    }
    let material = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-posix"))
        .await
        .expect("done");
    assert_eq!(
        material.workspace_path, expected,
        "exact category name wins over earlier case-insensitive match"
    );

    std::fs::remove_dir_all(&mount).ok();
}

/// Cold-cache lookup for a job in a category folder calls `get_config` once
/// and populates `complete_dir_cache` so subsequent jobs under `complete_dir`
/// make no further `get_config` requests.
#[tokio::test]
async fn sab_category_folder_fetches_get_config_once_and_caches_complete_dir() {
    let mount = temp_dir("category-folder-cache");
    let mock = SabnzbdMock::new();
    mock.state()
        .category_dirs
        .insert("audio".to_owned(), "/media/music/complete".to_owned());
    mock.history_job(
        "nzo-cat",
        "droppedneedle-t1-0",
        "Completed",
        "/media/music/complete/droppedneedle-t1-0",
        4,
        "",
    );
    mock.history_job(
        "nzo-complete",
        "droppedneedle-t2-0",
        "Completed",
        "/data/Downloads/complete/droppedneedle-t2-0",
        4,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let get_config_calls = || {
        mock.state()
            .api_calls
            .iter()
            .filter(|call| {
                call.params
                    .iter()
                    .any(|(key, value)| key == "mode" && value == "get_config")
            })
            .count()
    };

    let material = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-cat"))
        .await
        .expect("category lookup");
    assert_eq!(
        material.workspace_path,
        mount.join("droppedneedle-t1-0").display().to_string()
    );
    assert_eq!(
        get_config_calls(),
        1,
        "cold-cache category lookup fetches get_config once"
    );

    let material = queue
        .inspect_materialization(&handle("droppedneedle-t2-0", "nzo-complete"))
        .await
        .expect("cached complete_dir lookup");
    assert_eq!(
        material.workspace_path,
        mount.join("droppedneedle-t2-0").display().to_string()
    );
    assert_eq!(
        get_config_calls(),
        1,
        "complete_dir_cache serves subsequent jobs under complete_dir"
    );

    std::fs::remove_dir_all(&mount).ok();
}

/// A `get_config` failure during materialization propagates as an error
/// instead of returning `Ok` with an empty `workspace_path`.
#[tokio::test]
async fn sab_category_folder_propagates_get_config_errors() {
    use droppedneedle_testkit::usenet::SabErrorForm;

    let mount = temp_dir("category-folder-errors");
    let mock = SabnzbdMock::new();
    mock.state()
        .category_dirs
        .insert("audio".to_owned(), "/media/music/complete".to_owned());
    mock.history_job(
        "nzo-cat",
        "droppedneedle-t1-0",
        "Completed",
        "/media/music/complete/droppedneedle-t1-0",
        4,
        "",
    );
    mock.state().get_config_error = Some(SabErrorForm::JsonFalse("config unavailable".to_owned()));
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let queue = queue_for(&mock, &base, mount.to_path_buf());

    let err = queue
        .inspect_materialization(&handle("droppedneedle-t1-0", "nzo-cat"))
        .await
        .expect_err("get_config error must propagate");
    assert!(
        matches!(err, SabnzbdError::Api(ref msg) if msg.contains("config unavailable")),
        "unexpected error: {err:?}"
    );

    std::fs::remove_dir_all(&mount).ok();
}

/// Every key form is scrubbed like a plain `apikey=`: echoed enclosure
/// credentials (`apikey=`, `api_key=`, DrunkenSlug `r=`, Prowlarr `link=`),
/// a key in a URL path, percent-encoded inside another URL's query, as a
/// JSON member (escaped or under a longer name), as a URL's password, or
/// in a URL's last segment (DrunkenSlug's enclosure); identifiers and
/// innocent words pass through. An addurl error SABnzbd echoes and a job's
/// stored failure text are scrubbed the same way.
#[tokio::test]
async fn redaction_scrubs_every_key_form() {
    let cases = [
        (
            "fetch failed for https://x/getnzb?a=1&apikey=SECRET&x=2",
            "fetch failed for https://x/getnzb?a=1&apikey=***&x=2",
        ),
        ("https://x/nzb?i=7&r=PERUSERKEY", "https://x/nzb?i=7&r=***"),
        ("error=oops&apikey=Z", "error=oops&apikey=***"),
        (
            "https://prowlarr/9/download?apikey=K&link=ezQxYw&file=a",
            "https://prowlarr/9/download?apikey=***&link=***&file=a",
        ),
        (
            "nothing secret here, hyperlink=kept",
            "nothing secret here, hyperlink=kept",
        ),
        (
            "fetch failed for https://dognzb.cr/fetch/5f1e2a/0123456789abcdef0123456789abcdef",
            "fetch failed for https://dognzb.cr/fetch/5f1e2a/***",
        ),
        (
            "url=https%3A%2F%2Fx%2Fapi%3Ft%3Dget%26apikey%3DSECRETKEY%26id%3D9 failed",
            "url=https%3A%2F%2Fx%2Fapi%3Ft%3Dget%26apikey%3D***%26id%3D9 failed",
        ),
        (
            r#"{"status": false, "apikey": "SECRETKEY", "error": "x"}"#,
            r#"{"status": false, "apikey": "***", "error": "x"}"#,
        ),
        (
            "https://drunkenslug.com/getnzb/93bc.nzb&i=1&r=PERUSERKEY",
            "https://drunkenslug.com/getnzb/93bc.nzb&i=1&r=***",
        ),
        ("https://x/api;apikey=SECRET", "https://x/api;apikey=***"),
        ("x%3Fi%3D1%26r%3DPERUSERKEY%26y", "x%3Fi%3D1%26r%3D***%26y"),
        ("x%26link%3DTOKEN", "x%26link%3D***"),
        (
            "https://x/api?nzbkey=K1&nzb_key=K2",
            "https://x/api?nzbkey=***&nzb_key=***",
        ),
        (
            "login?user=a&password=P1&pass=P2",
            "login?user=a&password=***&pass=***",
        ),
        ("bypass=kept", "bypass=kept"),
        (
            r#"{"error": "{\"apikey\": \"SECRET\", \"x\": 1}"}"#,
            r#"{"error": "{\"apikey\": \"***\", \"x\": 1}"}"#,
        ),
        (
            r#"{"url": "https:\/\/x\/fetch\/0123456789abcdef0123456789abcdef\/a"}"#,
            r#"{"url": "https:\/\/x\/fetch\/***\/a"}"#,
        ),
        (
            r#"{"sabnzbd_apikey": "SECRET", "error": "x"}"#,
            r#"{"sabnzbd_apikey": "***", "error": "x"}"#,
        ),
        (
            "fetch failed for https://user:SECRET@x/getnzb",
            "fetch failed for https://user:***@x/getnzb",
        ),
    ];
    let leaks: Vec<String> = cases
        .iter()
        .map(|(text, _)| redact_query_secrets(text))
        .zip(cases.iter())
        .filter(|(got, (_, want))| got != want)
        .map(|(got, (_, want))| format!("got {got}, want {want}"))
        .collect();
    assert!(leaks.is_empty(), "{leaks:#?}");

    let mock = SabnzbdMock::new();
    mock.state().addurl_echo_url = true;
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("redact");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let nzb_url = format!("{}/getnzb/x.nzb?i=7&r=PERUSERKEY", refused_url("").await);
    let err = queue
        .enqueue_album("t7", Some(&nzb_url), NzbGrab::Direct, None, None, None)
        .await
        .expect_err("echoed");
    assert!(err.to_string().contains("r=***"), "echoed addurl: {err}");
    assert!(
        !err.to_string().contains("PERUSERKEY"),
        "echoed addurl: {err}"
    );
    assert!(err.to_string().contains("i=7"), "echoed addurl: {err}");

    // If SABnzbd's failure text for a job quotes the URL it was given, the
    // indexer key in it never reaches the task error.
    let mock = SabnzbdMock::new();
    mock.history_job(
        "nzo-f",
        "job-f",
        "Failed",
        "",
        0,
        "URL Fetching failed; https://idx.test/getnzb?id=1&apikey=SECRETKEY",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    let mount = temp_dir("fail-text");
    let queue = queue_for(&mock, &base, mount.to_path_buf());
    let status = status_for(&mock, &queue, "job-f", "nzo-f").await;
    assert_eq!(
        status.error.as_deref(),
        Some("URL Fetching failed; https://idx.test/getnzb?id=1&apikey=***"),
        "stored failure text"
    );
}

// ---------------------------------------------------------------------------
// Newznab: caps gating, 202 fallback, ladder, fan-out.
// ---------------------------------------------------------------------------

/// The providers' Newznab indexers over real HTTP to loopback, unpaced.
fn newznab_indexers() -> NewznabIndexers {
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    Providers::unpaced_at(
        std::sync::Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
        ProviderEndpoints::closed(),
    )
    .newznab
}

fn newznab_client(base: &str, id: &str, name: &str) -> NewznabClient {
    newznab_indexers().client(id, name, &format!("{base}/api"), "NZKEY")
}

fn newznab_indexer(entries: Vec<NewznabIndexerEntry>) -> NewznabIndexer {
    NewznabIndexer::new(entries, Duration::from_secs(300), Duration::from_secs(60))
}

fn entry_for(client: NewznabClient, id: &str, name: &str, priority: u32) -> NewznabIndexerEntry {
    NewznabIndexerEntry {
        client,
        id: id.to_owned(),
        name: name.to_owned(),
        categories: vec![3040, 3010],
        enabled: true,
        priority,
        limit: 100,
    }
}

/// Item parsing: MIME-enforced enclosures, entity decoding, attr mapping
/// with the enclosure-length fallback, Torznab bail, and the hardening
/// path for malformed XML.
#[tokio::test]
async fn newznab_item_parsing() {
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::DrunkenSlug))
        .await
        .expect("mock serves");
    let client = newznab_client(&base, "ds", "DrunkenSlug");
    let (releases, limits) = client.search("x", &[], 0, 100, USER).await.expect("feed");
    assert_eq!(releases.len(), 3);
    let first = &releases[0];
    assert!(
        first.title.contains("\"Radiohead-In_Rainbows"),
        "entities decoded: {}",
        first.title
    );
    assert!(
        first
            .nzb_url
            .starts_with("https://drunkenslug.com/getnzb/93bc.nzb")
    );
    assert!(
        first.nzb_url.contains("r=KEY"),
        "enclosure kept: {}",
        first.nzb_url
    );
    assert_eq!(first.size_bytes, 2_315_726_631);
    assert_eq!(first.category_ids, vec![3040]);
    assert_eq!(first.grabs, Some(205));
    assert_eq!(first.files, Some(113));
    assert_eq!(first.password, 0);
    assert!(first.usenet_date.is_some_and(|date| date > 1_700_000_000.0));
    assert_eq!(releases[1].category_ids, vec![3999]);
    assert_eq!(releases[2].password, 0, "absent password attr means none");
    assert!(releases[2].usenet_date.is_none());
    let limits = limits.expect("apilimits");
    assert_eq!(
        (limits.api_current, limits.grab_current),
        (Some(183), Some(46))
    );

    // Torrent enclosures mean a Torznab mix-up: the whole feed bails.
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::TorznabFeed))
        .await
        .expect("mock serves");
    let client = newznab_client(&base, "tor", "Tor");
    let (releases, _) = client.search("x", &[], 0, 100, USER).await.expect("feed");
    assert!(releases.is_empty());

    // Bare ampersands, &nbsp;, and control chars still parse.
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::MalformedXml))
        .await
        .expect("mock serves");
    let client = newznab_client(&base, "mal", "Mal");
    let (releases, _) = client.search("x", &[], 0, 100, USER).await.expect("feed");
    assert_eq!(releases.len(), 1);
    assert!(
        releases[0].title.contains("Fish & Chips"),
        "{}",
        releases[0].title
    );
    assert!(
        releases[0].title.contains("Trouble"),
        "{}",
        releases[0].title
    );
    assert!(!releases[0].title.contains('\u{7}'));
}

/// The #259/#711 ladder: canonical first, then punctuation-stripped and
/// German-spelled retries on a genuine clean empty (free-text even when caps
/// offers `t=music`), silence on unclean pools.
#[tokio::test]
async fn newznab_query_ladder() {
    assert_eq!(
        normalize_newznab_query("Drake Honestly, Nevermind"),
        "Drake Honestly Nevermind"
    );
    assert_eq!(
        normalize_newznab_query("Man\u{2019}s Best Friend"),
        "Mans Best Friend"
    );
    assert_eq!(
        normalize_newznab_query("AC/DC Back in Black"),
        "ACDC Back in Black"
    );
    assert_eq!(
        normalize_newznab_query("Mötley Crüe Girls, Girls, Girls"),
        "Mötley Crüe Girls Girls Girls",
        "punctuation normalization leaves umlauts intact"
    );
    assert_eq!(normalize_newznab_query("plain query"), "plain query");

    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::DrunkenSlug))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&base, "ds", "DS"),
        "ds",
        "DS",
        1,
    )]);
    let hits = indexer
        .search_album("Drake", "Honestly, Nevermind", None, USER)
        .await
        .hits;
    assert_eq!(hits.len(), 1);
    assert!(hits[0].usenet.title.contains("Honestly_Nevermind"));
    let queries: Vec<String> = log.calls().iter().map(|call| call.q.clone()).collect();
    assert_eq!(
        queries,
        vec!["Drake Honestly, Nevermind", "Drake Honestly Nevermind"]
    );

    // A genuinely empty (but punctuated) query runs both rungs, then gives up.
    let search = indexer.search_album("x", "xyzzynomatch,", None, USER).await;
    assert!(search.hits.is_empty());
    assert!(search.complete);
    assert_eq!(log.calls().len(), 4);

    // Diacritic and German spelling folds: ASCII diacritic fold first, then
    // German umlaut/ß spelling fold, skipping punctuation when none exists.
    let before = log.calls().len();
    let hits = indexer
        .search_album("ä ö ü ß", "Ä Ö Ü ẞ xyzzynomatch", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec![
            "ä ö ü ß Ä Ö Ü ẞ xyzzynomatch",
            "a o u ss A O U SS xyzzynomatch",
            "ae oe ue ss Ae Oe Ue SS xyzzynomatch",
        ]
    );

    // NFD decomposed umlauts (u + combining diaeresis) fold to ASCII, then German spelling.
    let before = log.calls().len();
    let hits = indexer
        .search_album("Marteria", "Zum Glu\u{0308}ck nfd xyzzynomatch", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec![
            "Marteria Zum Glu\u{0308}ck nfd xyzzynomatch",
            "Marteria Zum Gluck nfd xyzzynomatch",
            "Marteria Zum Glueck nfd xyzzynomatch",
        ]
    );

    // Clean ASCII and already-folded text fire no retry rungs, while non-German
    // NFD accents retry once with ASCII diacritics folded.
    for (artist, album) in [
        ("Plain", "xyzzynomatch"),
        ("Marteria", "Zum Glueck idempotent xyzzynomatch"),
    ] {
        let before = log.calls().len();
        let hits = indexer.search_album(artist, album, None, USER).await.hits;
        assert!(hits.is_empty());
        assert_eq!(
            log.calls().len() - before,
            1,
            "no retry for {artist} {album}"
        );
    }
    let before = log.calls().len();
    let hits = indexer
        .search_album("Cafe\u{0301}", "xyzzynomatch", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec!["Cafe\u{0301} xyzzynomatch", "Cafe xyzzynomatch"]
    );

    // Umlaut-only query skips punctuation and tries ASCII then German spelling.
    let before = log.calls().len();
    let hits = indexer
        .search_album("Marteria", "Zum Glück xyzzynomatch", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec![
            "Marteria Zum Glück xyzzynomatch",
            "Marteria Zum Gluck xyzzynomatch",
            "Marteria Zum Glueck xyzzynomatch",
        ]
    );

    // Punctuated umlaut title tries punctuation-only first and stops when it hits.
    let before = log.calls().len();
    let hits = indexer
        .search_album("Mötley Crüe", "Honestly, Nevermind", None, USER)
        .await
        .hits;
    assert_eq!(hits.len(), 1);
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec![
            "Mötley Crüe Honestly, Nevermind",
            "Mötley Crüe Honestly Nevermind",
        ]
    );

    // Punctuated umlaut title that stays cleanly empty tries punctuation, ASCII, then German.
    let before = log.calls().len();
    let hits = indexer
        .search_album("Mötley Crüe", "xyzzynomatch,", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(
        queries,
        vec![
            "Mötley Crüe xyzzynomatch,",
            "Mötley Crüe xyzzynomatch",
            "Motley Crue xyzzynomatch",
            "Moetley Cruee xyzzynomatch",
        ]
    );

    // Prowlarr follows the same multi-rung ladder on clean empties.
    let prowlarr_log = ProwlarrMock::new();
    let (p_base, _p_server) = serve_loopback(prowlarr_log.router(ProwlarrScenario {
        torrents_only: true,
        ..ProwlarrScenario::default()
    }))
    .await
    .expect("mock serves");
    let prowlarr = usenet::prowlarr::ProwlarrIndexer::new(
        Some(prowlarr_client(&p_base)),
        vec![3000],
        true,
        Duration::from_secs(300),
        Duration::from_secs(300),
        TIMEOUT,
    );
    let search = prowlarr
        .search_album("Mötley Crüe", "Girls, Girls, Girls", TIMEOUT)
        .await;
    assert!(search.hits.is_empty());
    assert!(search.complete);
    let p_queries: Vec<String> = prowlarr_log
        .calls()
        .iter()
        .map(|call| call.query.clone())
        .collect();
    assert_eq!(
        p_queries,
        vec![
            "Mötley Crüe Girls, Girls, Girls",
            "Mötley Crüe Girls Girls Girls",
            "Motley Crue Girls Girls Girls",
            "Moetley Cruee Girls Girls Girls",
        ]
    );

    // An unclean pool (rate-limited member) never retries.
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::RateLimitError))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&base, "lim", "L"),
        "lim",
        "L",
        1,
    )]);
    let search = indexer
        .search_album("Drake", "Honestly, Nevermind", None, USER)
        .await;
    assert!(search.hits.is_empty());
    assert!(!search.complete);
    assert_eq!(log.calls().len(), 1);

    // The retry rung forces t=search even when caps offers t=music.
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::BrokenMusic))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&base, "bm", "BM"),
        "bm",
        "BM",
        1,
    )]);
    let hits = indexer
        .search_album("Drake", "Honestly, Nevermind", None, USER)
        .await
        .hits;
    assert_eq!(hits.len(), 1);
    let recorded = log.calls();
    let kinds: Vec<&str> = recorded.iter().map(|call| call.kind.as_str()).collect();
    assert_eq!(kinds, vec!["music", "search", "search"]);
}

/// Fan-out: cross-indexer dedup by (title, size) with priority winning,
/// one bad member never failing the pool, backoff skips and cache hits.
#[tokio::test]
async fn newznab_fanout() {
    assert_eq!(
        usenet_identity("  Radiohead  X ", 2_315_726_631),
        usenet_identity("radiohead x", 2_315_726_632)
    );
    assert_ne!(usenet_identity("a", 100), usenet_identity("b", 100));

    let ds_log = NewznabMock::new();
    let (ds_base, _ds) = serve_loopback(ds_log.router(NewznabScenario::DrunkenSlug))
        .await
        .expect("mock serves");
    let ax_log = NewznabMock::new();
    let (ax_base, _ax) = serve_loopback(ax_log.router(NewznabScenario::Audionix))
        .await
        .expect("mock serves");
    // Audionix outranks DrunkenSlug: its FLAC copy (grabs 999) must win.
    let indexer = newznab_indexer(vec![
        entry_for(newznab_client(&ds_base, "ds", "DS"), "ds", "DS", 1),
        entry_for(newznab_client(&ax_base, "ax", "AX"), "ax", "AX", 0),
    ]);
    let hits = indexer
        .search_album("Radiohead", "In Rainbows", None, USER)
        .await
        .hits;
    let flac: Vec<_> = hits
        .iter()
        .filter(|hit| hit.usenet.title.contains("REETKEVER"))
        .collect();
    assert_eq!(flac.len(), 1, "cross-indexer duplicate deduped");
    assert_eq!(flac[0].usenet.grabs, Some(999), "priority copy wins");
    assert!(hits.iter().any(|hit| hit.usenet.title.contains("MP3-320")));

    // One member erroring (auth) never fails the pool, and marks it incomplete.
    let bad_log = NewznabMock::new();
    let (bad_base, _bad) = serve_loopback(bad_log.router(NewznabScenario::AuthError))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![
        entry_for(newznab_client(&bad_base, "bad", "Bad"), "bad", "Bad", 0),
        entry_for(newznab_client(&ds_base, "ds", "DS"), "ds", "DS", 1),
    ]);
    let search = indexer
        .search_album("Radiohead", "In Rainbows", None, USER)
        .await;
    assert_eq!(search.hits.len(), 3);
    assert!(!search.complete);

    // A dead caps fetch keeps the indexer on permissive defaults.
    let dead_log = NewznabMock::new();
    let (dead_base, _dead) = serve_loopback(dead_log.router(NewznabScenario::CapsDead))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&dead_base, "dead", "Dead"),
        "dead",
        "Dead",
        1,
    )]);
    let hits = indexer
        .search_album("Radiohead", "In Rainbows", None, USER)
        .await
        .hits;
    assert_eq!(hits.len(), 3);
    assert_eq!(dead_log.calls()[0].kind, "search");

    // Backoff: after a 429 the member sits out the next search, both incomplete.
    let lim_log = NewznabMock::new();
    let (lim_base, _lim) = serve_loopback(lim_log.router(NewznabScenario::Http429))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&lim_base, "lim", "L"),
        "lim",
        "L",
        1,
    )]);
    let first_429 = indexer.search_album("a", "b", None, USER).await;
    assert!(first_429.hits.is_empty() && !first_429.complete);
    let second_429 = indexer.search_album("a", "b", None, USER).await;
    assert!(second_429.hits.is_empty() && !second_429.complete);
    assert_eq!(lim_log.calls().len(), 1);

    // Cache: a repeat query never re-hits the indexer.
    let hits = indexer
        .search_album("Radiohead", "In Rainbows", None, USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let before = ds_log.calls().len();
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&ds_base, "ds", "DS"),
        "ds",
        "DS",
        1,
    )]);
    assert_eq!(
        indexer
            .search_album("Radiohead", "In Rainbows", None, USER)
            .await
            .hits
            .len(),
        3
    );
    assert_eq!(
        indexer
            .search_album("Radiohead", "In Rainbows", None, USER)
            .await
            .hits
            .len(),
        3
    );
    assert_eq!(ds_log.calls().len(), before + 1);

    // Two identical searches at once (two songs of one album) share one call.
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&ds_base, "ds", "DS"),
        "ds",
        "DS",
        1,
    )]);
    indexer
        .search_album("Drake", "Honestly, Nevermind", None, USER)
        .await;
    let before = ds_log.calls().len();
    let (first, second) = tokio::join!(
        indexer.search_album("Radiohead", "In Rainbows", None, USER),
        indexer.search_album("Radiohead", "In Rainbows", None, USER),
    );
    assert_eq!((first.hits.len(), second.hits.len()), (3, 3));
    assert_eq!(ds_log.calls().len(), before + 1);

    assert!(indexer.is_configured());
    assert!(!newznab_indexer(vec![]).is_configured());
}

// ---------------------------------------------------------------------------
// Prowlarr: header auth and mixed-feed mapping.
// ---------------------------------------------------------------------------

fn prowlarr_client(base: &str) -> ProwlarrClient {
    ProwlarrClient::new(http(), base, "SUPERSECRET", "prowlarr")
}

/// The mixed feed maps to usenet-with-URL only; repeated params and the
/// limit ride the wire; the key travels in the header.
#[tokio::test]
async fn prowlarr_search_mapping() {
    let log = ProwlarrMock::new();
    let (base, _server) = serve_loopback(log.router(ProwlarrScenario::default()))
        .await
        .expect("mock serves");
    let client = prowlarr_client(&base);

    let releases = client
        .search("Radiohead In Rainbows", &[3040, 3000], &[7], 50, TIMEOUT)
        .await
        .expect("search");
    assert_eq!(releases.len(), 1, "torrent + URL-less rows skipped");
    let release = &releases[0];
    assert_eq!(release.indexer_id, "prowlarr:7");
    assert_eq!(release.indexer_name, "NZBGeek");
    assert_eq!(release.size_bytes, 2_315_726_631);
    assert_eq!(release.category_ids, vec![3040]);
    assert_eq!(release.grabs, Some(205));
    assert_eq!(release.files, Some(113));
    assert_eq!(
        release.password, 0,
        "ReleaseResource carries no password signal"
    );
    assert!(
        release
            .usenet_date
            .is_some_and(|date| date > 1_700_000_000.0)
    );
    assert!(
        release.nzb_url.contains("apikey=MOCKKEY"),
        "self-contained URL kept as-is"
    );

    let calls = log.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].query, "Radiohead In Rainbows");
    assert_eq!(
        calls[0].categories,
        vec!["3040".to_owned(), "3000".to_owned()]
    );
    assert_eq!(calls[0].indexer_ids, vec!["7".to_owned()]);
    assert_eq!(calls[0].limit, "50");
    assert!(calls[0].api_key_present);

    let log = ProwlarrMock::new();
    let (base, _server) = serve_loopback(log.router(ProwlarrScenario {
        torrents_only: true,
        ..ProwlarrScenario::default()
    }))
    .await
    .expect("mock serves");
    let client = prowlarr_client(&base);
    let releases = client
        .search("x", &[], &[], 100, TIMEOUT)
        .await
        .expect("search");
    assert!(releases.is_empty(), "v1 is usenet-only");
}

/// Secrets never surface: the SAB key, the key-bearing NZB URLs and the
/// history password render redacted in Debug, and the Prowlarr instance
/// key appears in no Debug output and no error string, even though the
/// NZB URLs embed it.
#[tokio::test]
async fn usenet_secrets_never_logged() {
    let client = sab_client("http://127.0.0.1:9");
    let debug = format!("{client:?}");
    assert!(debug.contains("<redacted>"), "{debug}");
    assert!(!debug.contains("SABKEY"), "{debug}");

    let release = UsenetRelease {
        indexer_id: "idx".to_owned(),
        indexer_name: "idx".to_owned(),
        guid: "g".to_owned(),
        title: "t".to_owned(),
        nzb_url: "https://idx/getnzb?apikey=SUPERSECRET".to_owned(),
        size_bytes: 1,
        category_ids: Vec::new(),
        grabs: None,
        files: None,
        usenet_date: None,
        password: 0,
    };
    let debug = format!("{release:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");

    let prowlarr = ProwlarrRelease {
        download_url: "https://prowlarr/dl?apikey=SUPERSECRET".to_owned(),
        ..ProwlarrRelease::default()
    };
    let debug = format!("{prowlarr:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");

    let slot = HistorySlot {
        password: Some("nzb-password".to_owned()),
        ..HistorySlot::default()
    };
    let debug = format!("{slot:?}");
    assert!(!debug.contains("nzb-password"), "{debug}");

    let log = ProwlarrMock::new();
    let (base, _server) = serve_loopback(log.router(ProwlarrScenario {
        search_500: true,
        ..ProwlarrScenario::default()
    }))
    .await
    .expect("mock serves");
    let client = prowlarr_client(&base);

    let debug = format!("{client:?}");
    assert!(debug.contains("<redacted>"), "prowlarr: {debug}");
    assert!(!debug.contains("SUPERSECRET"), "prowlarr: {debug}");

    let err = client
        .search("x", &[], &[], 100, TIMEOUT)
        .await
        .expect_err("500");
    assert!(
        !err.to_string().contains("SUPERSECRET"),
        "prowlarr 500: {err}"
    );

    let dead = ProwlarrClient::new(http(), &refused_url("").await, "SUPERSECRET", "prowlarr");
    let err = dead
        .search("x", &[], &[], 100, TIMEOUT)
        .await
        .expect_err("transport");
    assert!(
        !err.to_string().contains("SUPERSECRET"),
        "prowlarr transport: {err}"
    );
}

// ---------------------------------------------------------------------------
// Hostile indexer responses: too deep, too large.
// ---------------------------------------------------------------------------

/// An indexer that answers every path with `body`, streamed in pieces
/// with no `Content-Length`, the way a hostile one would hide its size.
async fn serve_streamed(body: Vec<u8>) -> (String, droppedneedle_testkit::usenet::ServerGuard) {
    let body = std::sync::Arc::new(body);
    let router = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move {
            let pieces: Vec<Result<axum::body::Bytes, std::io::Error>> = body
                .chunks(64 * 1024)
                .map(|piece| Ok(axum::body::Bytes::copy_from_slice(piece)))
                .collect();
            axum::body::Body::from_stream(futures_util::stream::iter(pieces))
        }
    });
    serve_loopback(router).await.expect("mock serves")
}

/// A hostile server's body is refused, never a crash: a document nested
/// far deeper than any feed is an error, not a stack overflow; and an
/// indexer body, an NZB or a SABnzbd answer past its cap is refused while
/// it is read, whatever it holds and however it is sent (in pieces, with
/// no declared length).
#[tokio::test]
async fn hostile_bodies_are_refused() {
    let depth = 100_000;
    let body = format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
    let (base, _server) = serve_streamed(body.into_bytes()).await;
    let err = newznab_client(&base, "deep", "Deep")
        .caps(USER)
        .await
        .expect_err("too deep");
    assert!(
        matches!(err, NewznabError::Provider(ProviderError::Payload { .. })),
        "deep: {err:?}"
    );

    // A well-formed feed padded with one long comment.
    let padding = "x".repeat(usenet::MAX_INDEXER_BODY_BYTES);
    let feed = format!("<rss><channel><!-- {padding} --></channel></rss>");
    let (base, _server) = serve_streamed(feed.into_bytes()).await;
    let err = newznab_client(&base, "big", "Big")
        .search("x", &[], 0, 100, USER)
        .await
        .expect_err("too large");
    assert!(
        matches!(err, NewznabError::Provider(ProviderError::Payload { .. })),
        "indexer body: {err:?}"
    );

    let rows = format!("[{}]", " ".repeat(usenet::MAX_INDEXER_BODY_BYTES));
    let (base, _server) = serve_streamed(rows.into_bytes()).await;
    let err = prowlarr_client(&base)
        .search("x", &[], &[], 100, TIMEOUT)
        .await
        .expect_err("too large");
    assert!(
        matches!(err, ClientError::Decode { .. }),
        "prowlarr body: {err:?}"
    );

    let nzb = format!(
        "<nzb><!-- {} --></nzb>",
        "x".repeat(usenet::sabnzbd::MAX_NZB_BYTES)
    );
    let (base, _server) = serve_streamed(nzb.into_bytes()).await;
    let err = sab_client(&base)
        .fetch_nzb(&format!("{base}/big.nzb"), TIMEOUT)
        .await
        .expect_err("too large");
    assert!(matches!(err, NzbFetchError::TooLarge), "nzb: {err:?}");

    let answer = format!(
        "{{\"queue\": {{\"slots\": []}}{}}}",
        " ".repeat(usenet::sabnzbd::MAX_SABNZBD_BODY_BYTES)
    );
    let (base, _server) = serve_streamed(answer.into_bytes()).await;
    let err = sab_client(&base)
        .queue(TIMEOUT)
        .await
        .expect_err("too large");
    assert!(
        matches!(err, SabnzbdError::Client(ClientError::Decode { .. })),
        "sabnzbd answer: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Transport failures never carry the request URL.
// ---------------------------------------------------------------------------

/// Stands in for an API key. Anything that prints it has leaked a URL.
const MARKER: &str = "MARKERKEY7f3a91";

use crate::common::logs::{capture_guard as capture_logs, read_captured as logged};

/// The error as a log line, a stored reason or a debug dump would show it.
fn shown(error: &(impl std::fmt::Display + std::fmt::Debug)) -> String {
    format!("{error} {error:?}")
}

/// A dead client never puts the request URL in an error or a log line.
/// SABnzbd takes its key as a query parameter on every call, and the NZB
/// fetch's enclosure URL carries the indexer's key; Newznab takes its key
/// as a query parameter too, and a dead indexer is logged by the caps
/// fetch and the search fan-out; Prowlarr's key travels
/// in a header, but the base URL is the user's and can hold a secret of
/// its own (a proxy path, basic-auth userinfo). The clock is paused so
/// the providers' retry backoff costs no wall time.
#[tokio::test(start_paused = true)]
async fn transport_errors_never_carry_the_url() {
    let (logs, _guard) = capture_logs();
    let base = refused_url("").await;
    let client = || {
        SabnzbdClient::new(
            http(),
            grab_http(),
            public_grab_http(),
            &base,
            MARKER,
            1,
            Duration::from_millis(1),
        )
    };

    let err = client().queue(TIMEOUT).await.expect_err("refused");
    assert!(
        matches!(err, SabnzbdError::Client(ClientError::Unavailable { .. })),
        "sabnzbd: {err:?}"
    );
    assert!(!shown(&err).contains(MARKER), "sabnzbd: {}", shown(&err));

    let err = client()
        .add_file("job", b"<nzb/>", None, None, None, TIMEOUT)
        .await
        .expect_err("refused");
    assert!(!shown(&err).contains(MARKER), "sabnzbd: {}", shown(&err));

    let enclosure = format!("{base}/getnzb?id=1&token={MARKER}");
    let err = client()
        .add_url("job", &enclosure, None, None, None, TIMEOUT)
        .await
        .expect_err("refused");
    assert!(!shown(&err).contains(MARKER), "sabnzbd: {}", shown(&err));

    let err = client()
        .fetch_nzb(&enclosure, TIMEOUT)
        .await
        .expect_err("refused");
    assert!(
        matches!(err, NzbFetchError::Transport(_)),
        "sabnzbd: {err:?}"
    );
    assert!(!shown(&err).contains(MARKER), "sabnzbd: {}", shown(&err));

    let mount = temp_dir("sab-dead");
    let queue = SabnzbdQueue::new(client(), &base, MARKER, mount.to_path_buf(), test_policy());
    assert_eq!(queue.health_check().await.status, "error", "sabnzbd");
    let text = logged(&logs);
    assert!(
        text.contains("sabnzbd health check failed"),
        "sabnzbd: {text}"
    );
    assert!(!text.contains(MARKER), "sabnzbd: {text}");

    let base = refused_url("/api").await;
    let indexers = newznab_indexers();
    let client = || indexers.client("dead", "Dead", &base, MARKER);

    let err = client().caps(USER).await.expect_err("refused");
    assert!(!shown(&err).contains(MARKER), "newznab: {}", shown(&err));

    let indexer = newznab_indexer(vec![entry_for(client(), "dead", "Dead", 0)]);
    let dead = indexer
        .search_album("Radiohead", "In Rainbows", None, USER)
        .await;
    assert!(dead.hits.is_empty() && !dead.complete, "newznab");
    let text = logged(&logs);
    assert!(
        text.contains("newznab indexer search failed"),
        "newznab: {text}"
    );
    assert!(!text.contains(MARKER), "newznab: {text}");

    let base = refused_url(&format!("/{MARKER}")).await;
    let client = || ProwlarrClient::new(http(), &base, "SUPERSECRET", "prowlarr");

    let err = client()
        .search("x", &[], &[], 100, TIMEOUT)
        .await
        .expect_err("refused");
    assert!(!shown(&err).contains(MARKER), "prowlarr: {}", shown(&err));

    let indexer = usenet::prowlarr::ProwlarrIndexer::new(
        Some(client()),
        vec![3000],
        true,
        Duration::from_secs(300),
        Duration::from_secs(300),
        TIMEOUT,
    );
    let dead = indexer
        .search_album("Radiohead", "In Rainbows", TIMEOUT)
        .await;
    assert!(dead.hits.is_empty() && !dead.complete, "prowlarr");
    let text = logged(&logs);
    assert!(text.contains("prowlarr search failed"), "prowlarr: {text}");
    assert!(!text.contains(MARKER), "prowlarr: {text}");
}

// ---------------------------------------------------------------------------
// Policy: tiers, recipe, timeouts, retention.
// ---------------------------------------------------------------------------

/// Crash-retry usenet enqueue re-attaches instead of double-adding: the
/// deterministic job name is already on the client, so the adapter
/// returns it with zero add calls. With no job present the search still
/// runs and reports no candidate.
#[tokio::test]
async fn usenet_enqueue_reattaches_to_existing_job() {
    use droppedneedle_acquire::downloads::journal::Journal;
    use droppedneedle_acquire::downloads::sources::{DownloadSource, SourceError};
    use droppedneedle_acquire::downloads::store::NewTask;
    use droppedneedle_acquire::sources::UsenetSource;
    use droppedneedle_acquire::usenet::queue::UsenetQueue;
    use std::sync::Arc;

    let task_id = "0123456789abcdef0123456789abcdef";
    let job_name = format!("droppedneedle-{task_id}-0");
    let mock = SabnzbdMock::new();
    mock.queue_job("nzo-1", &job_name, "Downloading", "100.0", "50.0", "50");
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");

    let db = droppedneedle_acquire::db::AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(
                &NewTask {
                    id: task_id.to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "artist".to_owned(),
                    album_title: "album".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1_700_000_000.0,
            )
        })
        .await
        .expect("task inserts");
    let policy = UsenetPolicy::v2_defaults();
    let queue = Arc::new(SabnzbdQueue::new(
        SabnzbdClient::new(
            reqwest::Client::new(),
            grab_http(),
            public_grab_http(),
            &base,
            "SABKEY",
            3,
            Duration::from_millis(1),
        ),
        &base,
        "SABKEY",
        std::env::temp_dir(),
        policy.clone(),
    ));
    let source = UsenetSource::new(
        UsenetQueue::Sabnzbd(queue).into(),
        vec![Arc::new(NewznabIndexer::new(
            Vec::new(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        ))],
        policy,
        journal.clone(),
        None,
        no_targets(&journal).await,
    );
    let handle = source.enqueue(task_id, 0).await.expect("re-attaches");
    assert_eq!(handle.job_name, job_name);
    assert!(mock.state().add_file_requests.is_empty());
    assert!(mock.state().add_url_requests.is_empty());
    assert_eq!(handle.nzo_id, "nzo-1", "the handle keeps SABnzbd's job id");

    // SABnzbd renames the finished job; the poll still finds it by id.
    mock.state().queue_slots.clear();
    mock.history_job(
        "nzo-1",
        &format!("{job_name}.1"),
        "Completed",
        "/downloads/complete/renamed",
        1024,
        "",
    );
    let progress = source.poll(&handle).await.expect("poll answers");
    assert!(
        progress.all_terminal && progress.all_succeeded,
        "{progress:?}"
    );

    let missing = "fedcba9876543210fedcba9876543210";
    let err = source
        .enqueue(missing, 0)
        .await
        .expect_err("unknown task rejects");
    assert!(matches!(err, SourceError::Rejected { .. }));
}

// ---------------------------------------------------------------------------
// One error for every client.
// ---------------------------------------------------------------------------

/// The statuses each mock answers in turn: a wrong key, a missing item, a
/// bad request, and a rate limit naming its wait.
const REFUSALS: [(u16, Option<&str>); 4] =
    [(401, None), (404, None), (400, None), (429, Some("5"))];

/// The four refusals came back as four different errors, the rate limit
/// with its wait.
fn assert_distinct(errors: &[ClientError]) {
    assert!(
        matches!(
            errors[0],
            ClientError::Auth {
                status: Some(401),
                ..
            }
        ),
        "{errors:?}"
    );
    assert!(
        matches!(errors[1], ClientError::NotFound { .. }),
        "{errors:?}"
    );
    assert!(
        matches!(errors[2], ClientError::BadRequest { .. }),
        "{errors:?}"
    );
    assert_eq!(
        errors[3].retry_after(),
        Some(Duration::from_secs(5)),
        "{errors:?}"
    );
}

/// SABnzbd, Newznab and Prowlarr each keep a wrong key, a missing item, a
/// bad request and a rate limit apart.
#[tokio::test]
async fn statuses_map_to_distinct_client_errors() {
    let sab = SabnzbdMock::new();
    let (base, _sab) = serve_loopback(sab.router()).await.expect("mock serves");
    let client = sab_client(&base);
    let mut errors = Vec::new();
    for (status, wait) in REFUSALS {
        sab.statuses().answer_next(status, wait);
        match client.version(TIMEOUT).await.expect_err("scripted") {
            SabnzbdError::Client(error) => errors.push(error),
            other => panic!("not a client error: {other:?}"),
        }
    }
    assert_distinct(&errors);

    let newznab = NewznabMock::new();
    let (base, _newznab) = serve_loopback(newznab.router(NewznabScenario::DrunkenSlug))
        .await
        .expect("mock serves");
    let client = newznab_client(&base, "ds", "DrunkenSlug");
    let mut errors = Vec::new();
    for (status, wait) in REFUSALS {
        newznab.statuses().answer_next(status, wait);
        match client.caps(USER).await.expect_err("scripted") {
            NewznabError::Provider(error) => errors.push(error),
            other => panic!("not a provider error: {other:?}"),
        }
    }
    assert!(
        matches!(
            errors.as_slice(),
            [
                ProviderError::Unauthorized { .. },
                ProviderError::NotFound { .. },
                ProviderError::BadRequest { status: 400, .. },
                ProviderError::RateLimited {
                    retry_after: Some(wait),
                    ..
                },
            ] if *wait == Duration::from_secs(5)
        ),
        "{errors:?}"
    );

    let prowlarr = ProwlarrMock::new();
    let (base, _prowlarr) = serve_loopback(prowlarr.router(ProwlarrScenario::default()))
        .await
        .expect("mock serves");
    let client = prowlarr_client(&base);
    let mut errors = Vec::new();
    for (status, wait) in REFUSALS {
        prowlarr.statuses().answer_next(status, wait);
        errors.push(client.list_indexers(TIMEOUT).await.expect_err("scripted"));
    }
    assert_distinct(&errors);
}

/// A row missing its identity field fails decoding instead of reading as
/// an empty id.
#[test]
fn rows_without_their_identity_fail_to_decode() {
    let queue = serde_json::json!({"status": "Downloading", "filename": "job"});
    assert!(serde_json::from_value::<QueueSlot>(queue).is_err());
    let history = serde_json::json!({"nzo_id": "nzo-1", "status": "Completed"});
    assert!(serde_json::from_value::<HistorySlot>(history).is_err());

    let release = serde_json::json!({
        "title": "Radiohead - In Rainbows (2007) [FLAC]",
        "size": 2315726631_i64,
        "indexerId": 7,
        "protocol": "usenet",
        "downloadUrl": "https://prowlarr.test/9/download",
    });
    assert!(serde_json::from_value::<ProwlarrRelease>(release).is_err());
    let member = serde_json::json!({"name": "NZBGeek", "protocol": "usenet", "enable": true});
    assert!(serde_json::from_value::<ProwlarrIndexerInfo>(member).is_err());
}

/// The one release the worker rig's indexer lists, and its size.
const RIG_RELEASE: &str = "Portishead - Dummy (1994) [FLAC]";
const RIG_RELEASE_SIZE: u64 = 314_572_800;

/// The production download worker on a scratch journal holding one queued
/// album task, `t-1` of `u1`, with the search review off and SABnzbd on.
/// Its indexer lists [`RIG_RELEASE`], whose NZB SABnzbd's mock serves;
/// SABnzbd names every job it takes `nzo-test-1`. With `soulseek`, slskd's
/// mock is on too.
struct WorkerRig {
    journal: std::sync::Arc<droppedneedle_acquire::downloads::journal::Journal>,
    worker: std::sync::Arc<DownloadWorker>,
    clock: std::sync::Arc<ManualClock>,
    sab: SabnzbdMock,
    slskd: Option<MockSlskd>,
    _servers: Vec<ServerGuard>,
}

impl WorkerRig {
    async fn new(soulseek: bool) -> Self {
        use droppedneedle_acquire::db::AcquireDb;
        use droppedneedle_acquire::downloads::journal::Journal;
        use droppedneedle_acquire::downloads::store::NewTask;
        use droppedneedle_kernel::clock::Clock;
        use droppedneedle_kernel::runtime_config::secret_sections::NewznabIndexer as Indexer;
        use std::sync::Arc;

        const NOW: i64 = 1_700_000_000;
        let clock = Arc::new(ManualClock::at(NOW * 1000));
        let db = AcquireDb::new(
            droppedneedle_kernel::db::Db::scratch("worker-rig").expect("scratch db"),
            clock.clone(),
        );
        db.add_user("u1", "U", "user").await.expect("user seeds");
        let dir = db.path().parent().expect("scratch dir").to_path_buf();
        let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
        journal
            .run("test.seed", |store| {
                let task = NewTask {
                    id: "t-1".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "artist".to_owned(),
                    album_title: "album".to_owned(),
                    release_group_mbid: "rg-1".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                };
                store.insert_task(&task, NOW as f64)
            })
            .await
            .expect("task inserts");
        let platform = crate::common::TestPlatform::on(db.db(), &dir)
            .clock(clock.clone() as Arc<dyn Clock>)
            .build()
            .await;
        let settings = platform.settings.clone();

        let sab = SabnzbdMock::new();
        let (sab_base, sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
        let feed = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>
  <newznab:response offset="0" total="1"/>
  <item>
   <title>{RIG_RELEASE}</title>
   <guid>dummy-flac</guid>
   <enclosure url="{sab_base}/nzb/good" length="{RIG_RELEASE_SIZE}" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="{RIG_RELEASE_SIZE}"/>
   <newznab:attr name="files" value="12"/>
  </item>
 </channel>
</rss>"#
        );
        let indexer = axum::Router::new().route(
            "/api",
            axum::routing::get(move || {
                let feed = feed.clone();
                async move {
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/rss+xml")],
                        feed,
                    )
                }
            }),
        );
        let (indexer_base, indexer_server) = serve_loopback(indexer).await.expect("indexer serves");
        std::fs::create_dir_all(dir.join("sab")).expect("mount");
        crate::common::acquire::save_sabnzbd(&settings, &sab_base, &dir.join("sab"));
        settings
            .save_indexer_blocking(Indexer {
                name: "Dummy".to_owned(),
                url: format!("{indexer_base}/api"),
                api_key: "NZKEY".into(),
                categories: vec![3040],
                enabled: true,
                ..Default::default()
            })
            .expect("indexer saves");
        let slskd = if soulseek {
            let mock = MockSlskd::start().await.expect("slskd mock starts");
            crate::common::acquire::save_slskd(&settings, &mock.base_url());
            Some(mock)
        } else {
            None
        };
        crate::common::acquire::review_off_in(&settings);
        let worker = crate::common::acquire::worker_with_newznab(
            &platform,
            journal.clone(),
            clock.clone() as Arc<dyn Clock>,
            &settings,
            &dir,
        )
        .await;
        WorkerRig {
            journal,
            worker,
            clock,
            sab,
            slskd,
            _servers: vec![sab_server, indexer_server],
        }
    }

    fn slskd(&self) -> &MockSlskd {
        self.slskd.as_ref().expect("soulseek is on")
    }

    /// `t-1` as the journal holds it.
    async fn task(&self) -> TaskRow {
        self.journal
            .read_task("t-1")
            .await
            .expect("task reads")
            .expect("task exists")
    }

    /// `t-1`'s attempts as (source, index within the source, state), in
    /// the journal's order.
    async fn attempts(&self) -> Vec<(String, i64, String)> {
        self.journal
            .read_attempts("t-1")
            .await
            .expect("attempts read")
            .into_iter()
            .map(|attempt| {
                (
                    attempt.source.to_string(),
                    attempt.candidate_index,
                    attempt.state.as_str().to_owned(),
                )
            })
            .collect()
    }

    /// A person picks for `t-1` the one copy a finished search listed on
    /// `source`: `pin` says what to fetch, `username` is its Soulseek peer.
    async fn pick(&self, source: &str, username: Option<&str>, pin: serde_json::Value) {
        use droppedneedle_acquire::search_jobs::candidates::Candidate;
        use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};

        let candidate: Candidate = serde_json::from_value(serde_json::json!({
            "view": {
                "candidate_index": 0, "source": source, "title": "picked",
                "tier": "recommended", "note": {"code": "complete", "text": "picked"},
                "username": username, "files": [], "file_count": 1, "size_bytes": 1,
            },
            "pin": pin,
        }))
        .expect("candidate decodes");
        let jobs = JobStore::new(self.journal.db().clone());
        jobs.insert(NewJob {
            id: "job-1".to_owned(),
            user_id: "u1".to_owned(),
            artist_name: "artist".to_owned(),
            album_title: "album".to_owned(),
            year: None,
            release_group_mbid: Some("rg-1".to_owned()),
            release_mbid: None,
        })
        .await
        .expect("job inserts");
        let payload = JobPayload {
            candidates: vec![candidate],
            ..JobPayload::default()
        };
        jobs.finish("job-1", JobStatus::Completed, payload, None)
            .await
            .expect("job finishes");
        let (source, username) = (source.to_owned(), username.map(str::to_owned));
        self.journal
            .run("test.pick", move |store| {
                store.link_candidate("t-1", &source, username.as_deref(), "job-1", 0, true, 1.0)
            })
            .await
            .expect("pick links");
    }
}

/// A download the worker starts by itself names the source it is on: with
/// only SABnzbd set up and the search review off, the downloads list reads
/// the album's task as `usenet`, never the column's `soulseek` default.
#[tokio::test]
async fn a_download_names_the_source_it_is_on() {
    use axum::body::Body;
    use axum::http::Request;
    use droppedneedle_auth::Role;
    use droppedneedle_auth::session::store::SessionKind;
    use tower::ServiceExt as _;

    let rig = WorkerRig::new(false).await;
    rig.worker.run_once(1).await;
    assert_eq!(rig.task().await.status, TaskStatus::Downloading);

    let router = droppedneedle_acquire::test_support::downloads_router(rig.worker.clone())
        .expect("router builds");
    let principal =
        crate::common::auth::test_principal("u1", Role::User, "sess-1", SessionKind::Standard);
    let response = crate::common::auth::with_test_principal(router, principal)
        .oneshot(
            Request::get("/api/v3/downloads/tasks")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("answers");
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    let list: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(list["items"][0]["id"], "t-1", "{list}");
    assert_eq!(list["items"][0]["source"], "usenet", "{list}");
}

/// A failover moves the task's source with it, and only the copy a person
/// picked counts as their pick.
///
/// A picked Soulseek copy moved on by hand fails over to Usenet: the task
/// reads `usenet` and no longer names the peer. A picked Usenet release
/// that fails goes on to Soulseek's own search: the task reads `soulseek`
/// with the peer it found, and that copy, waiting in its peer's queue past
/// the preferred-quality wait, gives way to the next peer as any automatic
/// copy does, and the task names that peer.
#[tokio::test]
async fn a_failover_names_its_new_source_and_is_never_a_pick() {
    use crate::common::acquire::{PEER_FILE, soulseek_peer};

    let rig = WorkerRig::new(true).await;
    rig.slskd().script_responses(vec![soulseek_peer(0)]);
    rig.slskd().queue_enqueued(true);
    let folder = serde_json::json!({
        "kind": "soulseek", "username": "peer-0", "folder": "@@music\\artist\\album",
        "files": [{"filename": PEER_FILE, "size": 30_000_000}],
    });
    rig.pick("soulseek", Some("peer-0"), folder).await;
    rig.worker.run_once(1).await;
    let task = rig.task().await;
    assert_eq!(
        (task.source.as_str(), task.source_username.as_deref()),
        ("soulseek", Some("peer-0")),
        "the pick is fetched first"
    );
    rig.worker
        .next_source("t-1", 0)
        .await
        .expect("moves on by hand");
    rig.worker.run_once(2).await;
    let attempts = rig.attempts().await;
    assert_eq!(attempts[1].0, "usenet", "{attempts:?}");
    let task = rig.task().await;
    assert_eq!(task.source, "usenet", "the task follows the failover");
    assert_eq!(task.source_username, None, "no peer stays on a Usenet job");

    let rig = WorkerRig::new(true).await;
    rig.slskd()
        .script_responses(vec![soulseek_peer(0), soulseek_peer(1)]);
    rig.slskd().queue_enqueued(true);
    let release = serde_json::json!({
        "kind": "release", "identity": usenet_identity(RIG_RELEASE, RIG_RELEASE_SIZE),
    });
    rig.pick("usenet", None, release).await;
    rig.worker.run_once(1).await;
    assert_eq!(
        rig.task().await.source,
        "usenet",
        "the pick is fetched first"
    );
    rig.sab.history_job(
        "nzo-test-1",
        "droppedneedle-t-1-0",
        "Failed",
        "",
        0,
        "Out of retention",
    );
    rig.worker.run_once(2).await;
    rig.worker.run_once(3).await;
    let task = rig.task().await;
    assert_eq!(
        (task.source.as_str(), task.source_username.as_deref()),
        ("soulseek", Some("peer-0")),
        "the task follows the failover and names its peer"
    );
    rig.clock.advance(16 * 60 * 1000);
    rig.worker.run_once(4).await;
    rig.clock.advance(60 * 1000);
    rig.worker.run_once(5).await;
    let attempts = rig.attempts().await;
    let soulseek: Vec<_> = attempts
        .iter()
        .filter(|attempt| attempt.0 == "soulseek")
        .map(|(_, index, state)| (*index, state.as_str()))
        .collect();
    assert_eq!(
        soulseek,
        [(0, "complete"), (1, "acquiring")],
        "the automatic copy gives way: {attempts:?}"
    );
    assert_eq!(
        rig.task().await.source_username.as_deref(),
        Some("peer-1"),
        "the task names the peer it gave way to"
    );
}

#[tokio::test]
async fn newznab_cache_key_post_caps_avoids_duplicate_t_search_calls_and_falls_back_cleanly() {
    use axum::Router;
    use axum::extract::Query;
    use axum::http::header;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const EMPTY_RSS: &str = r#"<?xml version="1.0"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel></channel></rss>"#;
    const ONE_HIT_RSS: &str = r#"<?xml version="1.0"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel><item><title>Portishead - Dummy (1994) [FLAC]</title><guid>dummy-1</guid><enclosure url="http://idx.invalid/nzb/1" length="300000000" type="application/x-nzb"/><newznab:attr name="category" value="3040"/><newznab:attr name="size" value="300000000"/></item></channel></rss>"#;
    const MUSIC_YEAR_CAPS: &str = r#"<?xml version="1.0"?><caps><limits max="100" default="100"/><searching><search available="yes" supportedParams="q"/><audio-search available="yes" supportedParams="q,artist,album,year"/></searching><categories/></caps>"#;
    const SEARCH_ONLY_CAPS: &str = r#"<?xml version="1.0"?><caps><limits max="100" default="100"/><searching><search available="yes" supportedParams="q"/><audio-search available="no" supportedParams=""/></searching><categories/></caps>"#;
    const ERR_202: &str =
        r#"<?xml version="1.0"?><error code="202" description="No such function (music)"/>"#;

    let xml = |body: &'static str| ([(header::CONTENT_TYPE, "application/rss+xml")], body);

    // Indexer A supports t=music with year, returns empty on Rung 0 & Rung 1, hits on Rung 2 (t=search).
    let a_calls: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let a_log = Arc::clone(&a_calls);
    let (a_base, _a_srv) = serve_loopback(Router::new().route(
        "/api",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let a_log = Arc::clone(&a_log);
            async move {
                let kind = params.get("t").cloned().unwrap_or_default();
                if kind == "caps" {
                    return xml(MUSIC_YEAR_CAPS).into_response();
                }
                let q = params.get("q").cloned().unwrap_or_default();
                let year = params.get("year").cloned().unwrap_or_default();
                a_log.lock().expect("lock").push((kind.clone(), q, year));
                if kind == "search" {
                    xml(ONE_HIT_RSS).into_response()
                } else {
                    xml(EMPTY_RSS).into_response()
                }
            }
        }),
    ))
    .await
    .expect("serve A");

    // Indexer B only supports t=search and returns empty.
    let b_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let b_log = Arc::clone(&b_calls);
    let (b_base, _b_srv) = serve_loopback(Router::new().route(
        "/api",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let b_log = Arc::clone(&b_log);
            async move {
                let kind = params.get("t").cloned().unwrap_or_default();
                if kind == "caps" {
                    return xml(SEARCH_ONLY_CAPS).into_response();
                }
                let q = params.get("q").cloned().unwrap_or_default();
                b_log.lock().expect("lock").push((kind, q));
                xml(EMPTY_RSS).into_response()
            }
        }),
    ))
    .await
    .expect("serve B");

    let indexer = newznab_indexer(vec![
        entry_for(newznab_client(&a_base, "a", "A"), "a", "A", 1),
        entry_for(newznab_client(&b_base, "b", "B"), "b", "B", 2),
    ]);

    let hits = indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(
        *a_calls.lock().expect("lock"),
        vec![
            ("music".to_owned(), String::new(), "1994".to_owned()),
            ("music".to_owned(), String::new(), String::new()),
            (
                "search".to_owned(),
                "Portishead Dummy".to_owned(),
                String::new()
            ),
        ]
    );
    assert_eq!(
        *b_calls.lock().expect("lock"),
        vec![("search".to_owned(), "Portishead Dummy".to_owned())],
        "t=search-only indexer hits its own post-caps cache on Rung 1 and Rung 2"
    );

    // Repeat search hits cached empty Rung 0 on both indexers and preserves
    // FanOutMeta so it still escalates to Rung 1 & Rung 2 with 0 new HTTP calls.
    let repeat = indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await
        .hits;
    assert_eq!(repeat.len(), 1);
    assert_eq!(a_calls.lock().expect("lock").len(), 3);
    assert_eq!(b_calls.lock().expect("lock").len(), 1);

    // Cached empty Rung 0 still escalates to Rung 1 when Rung 1 was previously uncached
    // (e.g., Rung 1 failed on first call, succeeded on second call).
    const ERR_100: &str =
        r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#;
    let d_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let d_log = Arc::clone(&d_calls);
    let d_fail_rung1 = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let d_flag = Arc::clone(&d_fail_rung1);
    let (d_base, _d_srv) = serve_loopback(Router::new().route(
        "/api",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let d_log = Arc::clone(&d_log);
            let d_flag = Arc::clone(&d_flag);
            async move {
                let kind = params.get("t").cloned().unwrap_or_default();
                if kind == "caps" {
                    return xml(MUSIC_YEAR_CAPS).into_response();
                }
                let year = params.get("year").cloned().unwrap_or_default();
                d_log
                    .lock()
                    .expect("lock")
                    .push((kind.clone(), year.clone()));
                if kind == "music" && !year.is_empty() {
                    return xml(EMPTY_RSS).into_response();
                }
                if d_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return xml(ERR_100).into_response();
                }
                xml(ONE_HIT_RSS).into_response()
            }
        }),
    ))
    .await
    .expect("serve D");
    let d_indexer = newznab_indexer(vec![entry_for(
        newznab_client(&d_base, "d", "D"),
        "d",
        "D",
        1,
    )]);
    let first = d_indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await;
    assert!(first.hits.is_empty() && !first.complete);
    d_fail_rung1.store(false, std::sync::atomic::Ordering::SeqCst);
    let second = d_indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await;
    assert!(second.complete);
    assert_eq!(
        second.hits.len(),
        1,
        "cached empty Rung 0 must preserve FanOutMeta and escalate to Rung 1"
    );
    let d_recorded = d_calls.lock().expect("lock").clone();
    assert_eq!(
        d_recorded
            .iter()
            .filter(|(kind, year)| kind == "music" && year == "1994")
            .count(),
        1,
        "Rung 0 served from cache on second call: {d_recorded:?}"
    );

    // Indexer C returning 202 UNKNOWN_FUNCTION caches under (id, query, None, false),
    // sets used_music = false, and does not re-run t=search on Rung 2.
    let c_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let c_log = Arc::clone(&c_calls);
    let (c_base, _c_srv) = serve_loopback(Router::new().route(
        "/api",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let c_log = Arc::clone(&c_log);
            async move {
                let kind = params.get("t").cloned().unwrap_or_default();
                if kind == "caps" {
                    return xml(MUSIC_YEAR_CAPS).into_response();
                }
                let q = params.get("q").cloned().unwrap_or_default();
                c_log.lock().expect("lock").push((kind.clone(), q));
                if kind == "music" {
                    xml(ERR_202).into_response()
                } else {
                    xml(EMPTY_RSS).into_response()
                }
            }
        }),
    ))
    .await
    .expect("serve C");

    let ac_indexer = newznab_indexer(vec![
        entry_for(newznab_client(&a_base, "a2", "A2"), "a2", "A2", 1),
        entry_for(newznab_client(&c_base, "c", "C"), "c", "C", 2),
    ]);
    let hits = ac_indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(
        *c_calls.lock().expect("lock"),
        vec![
            ("music".to_owned(), String::new()),
            ("search".to_owned(), "Portishead Dummy".to_owned()),
        ],
        "202 fallback disables audio-search in caps_cache and caches under (id, query, None, false) so Rung 1 and Rung 2 make 0 extra calls"
    );

    // Repeat search hits the cached t=search entry on indexer C with 0 extra HTTP calls.
    let repeat_hits = ac_indexer
        .search_album("Portishead", "Dummy", Some(1994), USER)
        .await
        .hits;
    assert_eq!(repeat_hits.len(), 1);
    assert_eq!(
        c_calls.lock().expect("lock").len(),
        2,
        "repeat search must hit indexer C's cached t=search result with 0 extra HTTP calls"
    );
}

#[tokio::test]
async fn newznab_and_prowlarr_use_primary_artist_diacritics_and_stripped_album_fallbacks() {
    let log = NewznabMock::new();
    let (base, _server) = serve_loopback(log.router(NewznabScenario::DrunkenSlug))
        .await
        .expect("mock serves");
    let indexer = newznab_indexer(vec![entry_for(
        newznab_client(&base, "ds", "DS"),
        "ds",
        "DS",
        1,
    )]);

    // Primary artist strips featured guests, then escalates through ASCII
    // diacritic fold and edition-stripped album title.
    let hits = indexer
        .search_album(
            "Sigur Rós feat. Guest",
            "Ágætis byrjun xyzzynomatch (Deluxe Edition)",
            None,
            USER,
        )
        .await
        .hits;
    assert!(hits.is_empty());
    let queries: Vec<String> = log.calls().iter().map(|call| call.q.clone()).collect();
    assert_eq!(
        queries,
        vec![
            "Sigur Rós Ágætis byrjun xyzzynomatch (Deluxe Edition)",
            "Sigur Ros Agaetis byrjun xyzzynomatch (Deluxe Edition)",
            "Sigur Rós Ágætis byrjun xyzzynomatch",
            "Sigur Ros Agaetis byrjun xyzzynomatch",
        ]
    );

    // Track search also uses primary_artist.
    let before = log.calls().len();
    let hits = indexer
        .search_track("Artist feat. Guest", "xyzzynomatch", USER)
        .await
        .hits;
    assert!(hits.is_empty());
    let track_queries: Vec<String> = log.calls()[before..]
        .iter()
        .map(|call| call.q.clone())
        .collect();
    assert_eq!(track_queries, vec!["Artist xyzzynomatch"]);

    // Prowlarr follows the same primary_artist + diacritic + stripped album ladder.
    let prowlarr_log = ProwlarrMock::new();
    let (p_base, _p_server) = serve_loopback(prowlarr_log.router(ProwlarrScenario {
        torrents_only: true,
        ..ProwlarrScenario::default()
    }))
    .await
    .expect("mock serves");
    let prowlarr = usenet::prowlarr::ProwlarrIndexer::new(
        Some(prowlarr_client(&p_base)),
        vec![3000],
        true,
        Duration::from_secs(300),
        Duration::from_secs(300),
        TIMEOUT,
    );
    let hits = prowlarr
        .search_album(
            "Sigur Rós feat. Guest",
            "Ágætis byrjun (Deluxe Edition)",
            TIMEOUT,
        )
        .await
        .hits;
    assert!(hits.is_empty());
    let p_queries: Vec<String> = prowlarr_log
        .calls()
        .iter()
        .map(|call| call.query.clone())
        .collect();
    assert_eq!(
        p_queries,
        vec![
            "Sigur Rós Ágætis byrjun (Deluxe Edition)",
            "Sigur Ros Agaetis byrjun (Deluxe Edition)",
            "Sigur Rós Ágætis byrjun",
            "Sigur Ros Agaetis byrjun",
        ]
    );

    let before = prowlarr_log.calls().len();
    let hits = prowlarr
        .search_track("Artist feat. Guest", "Song Name", TIMEOUT)
        .await
        .hits;
    assert!(hits.is_empty());
    let p_track_queries: Vec<String> = prowlarr_log.calls()[before..]
        .iter()
        .map(|call| call.query.clone())
        .collect();
    assert_eq!(p_track_queries, vec!["Artist Song Name"]);

    // A slash in the artist (#634) is dropped on the retry, as scene names do.
    let before = prowlarr_log.calls().len();
    let hits = prowlarr
        .search_album("AC/DC", "Back in Black", TIMEOUT)
        .await
        .hits;
    assert!(hits.is_empty());
    let p_slash_queries: Vec<String> = prowlarr_log.calls()[before..]
        .iter()
        .map(|call| call.query.clone())
        .collect();
    assert_eq!(
        p_slash_queries,
        vec!["AC/DC Back in Black", "ACDC Back in Black"]
    );
}

/// SABnzbd and NZBGet exact local storage handle category-subfolder mounts via
/// bounded suffix matching (rejecting `..` traversal), NZBGet maps category
/// `DestDir` outside global `DestDir`, and Usenet mounts are trimmed and
/// enforced by overlap checks including symlinked ancestors.
#[tokio::test]
async fn sabnzbd_exact_local_storage_suffix_and_overlap() {
    use droppedneedle_acquire::folder_overlap::folder_clear;
    use droppedneedle_acquire::usenet::nzbget::{NzbgetClient, NzbgetQueue};
    use droppedneedle_acquire::wiring::recycle_guard;
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, NzbgetConnection, SabnzbdConnection,
    };
    use droppedneedle_testkit::nzbget::NzbgetMock;

    // 1. SABnzbd category-subfolder mount: mount points at complete_dir/music,
    //    while SAB reports /downloads/complete/music/droppedneedle-sub-0.
    let sab_mount = temp_dir("sab-suffix-mount");
    write_file(&sab_mount.join("droppedneedle-sub-0/01.flac"), b"FLAC");
    let sab_mock = SabnzbdMock::new();
    sab_mock.state().complete_dir = "/downloads/complete".to_owned();
    sab_mock.history_job(
        "nzo-sub",
        "droppedneedle-sub-0",
        "Completed",
        "/downloads/complete/music/droppedneedle-sub-0",
        4,
        "",
    );
    sab_mock.history_job(
        "nzo-escape",
        "droppedneedle-escape-0",
        "Completed",
        "/downloads/complete/music/../../etc/evil",
        4,
        "",
    );
    let (sab_base, _sab_server) = serve_loopback(sab_mock.router()).await.expect("sab serves");
    let sab_queue = queue_for(&sab_mock, &sab_base, sab_mount.to_path_buf());

    let sub = sab_queue
        .inspect_materialization(&handle("droppedneedle-sub-0", "nzo-sub"))
        .await
        .expect("materializes");
    assert_eq!(
        std::path::PathBuf::from(&sub.workspace_path)
            .canonicalize()
            .expect("exists on disk"),
        sab_mount
            .join("droppedneedle-sub-0")
            .canonicalize()
            .expect("canonical target"),
        "bounded suffix match must resolve category-subfolder mount"
    );

    let escape = sab_queue
        .inspect_materialization(&handle("droppedneedle-escape-0", "nzo-escape"))
        .await
        .expect("materializes");
    assert_eq!(
        escape.workspace_path, "",
        ".. traversal in storage path must never map"
    );

    // 2. NZBGet category DestDir outside global DestDir.
    let nzb_mount = temp_dir("nzbget-cat-dest");
    write_file(&nzb_mount.join("droppedneedle-nzb-0/01.flac"), b"FLAC");
    let nzb_mock = NzbgetMock::new();
    {
        let mut st = nzb_mock.state();
        st.config
            .push(("Category9.Name".to_owned(), "music".to_owned()));
        st.config.push((
            "Category9.DestDir".to_owned(),
            "/media/music/complete".to_owned(),
        ));
    }
    nzb_mock.history_job(
        42,
        "droppedneedle-nzb-0",
        "SUCCESS/ALL",
        "/media/music/complete/droppedneedle-nzb-0",
        4,
    );
    nzb_mock.state().history[0]["Category"] = serde_json::json!("music");
    let (nzb_base, _nzb_server) = serve_loopback(nzb_mock.router()).await.expect("nzb serves");
    let nzb_factory =
        droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http factory");
    let nzb_queue = NzbgetQueue::new(
        NzbgetClient::new(
            nzb_factory.same_host_redirects().clone(),
            nzb_factory.no_redirect().clone(),
            nzb_factory.public_no_redirect().clone(),
            &nzb_base,
            "",
            "",
            3,
            Duration::from_millis(1),
        ),
        &nzb_base,
        nzb_mount.to_path_buf(),
        test_policy(),
    );
    let nzb_mat = nzb_queue
        .inspect_materialization(&handle("droppedneedle-nzb-0", "42"))
        .await
        .expect("nzb materializes");
    assert_eq!(
        nzb_mat.workspace_path,
        nzb_mount.join("droppedneedle-nzb-0").display().to_string(),
        "NZBGet category DestDir outside global DestDir must map to local mount"
    );

    // 3. Usenet overlap guard: trimmed mounts for SABnzbd + NZBGet, including
    //    detection through a symlinked ancestor directory.
    let overlap_root = temp_dir("usenet-overlap");
    let real_parent = overlap_root.join("real");
    let sab_dir = real_parent.join("sab-downloads");
    let nzb_dir = real_parent.join("nzb-downloads");
    std::fs::create_dir_all(&sab_dir).expect("sab dir");
    std::fs::create_dir_all(&nzb_dir).expect("nzb dir");
    let settings =
        droppedneedle_acquire::test_support::scratch_settings(&overlap_root.join("settings"))
            .expect("settings");
    settings
        .save_secret_blocking(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: "  http://sab.local:8080  ".to_owned(),
                downloads_mount: format!("  {}  ", sab_dir.display()),
                ..SabnzbdConnection::default()
            },
            nzbget: NzbgetConnection {
                enabled: true,
                url: "  http://nzbget.local:6789  ".to_owned(),
                downloads_mount: format!("  {}  ", nzb_dir.display()),
                ..NzbgetConnection::default()
            },
        })
        .expect("download clients save");

    let guard = recycle_guard(
        &settings,
        overlap_root.join("staging"),
        overlap_root.join("slskd"),
        overlap_root.join("plugins"),
    );
    let trees = guard().expect("guard reads");
    assert!(
        trees.contains(&sab_dir),
        "trimmed SABnzbd mount must be in download trees: {trees:?}"
    );
    assert!(
        trees.contains(&nzb_dir),
        "trimmed NZBGet mount must be in download trees: {trees:?}"
    );
    assert!(
        folder_clear(
            &sab_dir.canonicalize().unwrap(),
            [("downloads", trees.clone())]
        )
        .is_err(),
        "folder_clear must reject overlap with SABnzbd mount"
    );
    assert!(
        folder_clear(
            &nzb_dir.canonicalize().unwrap(),
            [("downloads", trees.clone())]
        )
        .is_err(),
        "folder_clear must reject overlap with NZBGet mount"
    );
    #[cfg(unix)]
    {
        let alias = overlap_root.join("alias");
        std::os::unix::fs::symlink(&real_parent, &alias).expect("symlink");
        let aliased_sub = alias.join("nzb-downloads").join("sub");
        std::fs::create_dir_all(&aliased_sub).expect("sub dir");
        assert!(
            folder_clear(&aliased_sub.canonicalize().unwrap(), [("downloads", trees)]).is_err(),
            "folder_clear must reject overlap through a symlinked ancestor"
        );
    }
}
