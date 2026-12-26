//! Gateway tests: range matrix, HEAD, content types, no Content-Encoding,
//! and lease exhaustion over a scripted fake engine.
//!
//! No live servers: local fixtures are deterministic byte vectors and remote
//! bodies are scripted per key. The fake resolves local content types through
//! the real [`content_type_for_extension`] helper, so the table is
//! exercised on the request path, not copied.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_media::stream::engine::{
    AudioSource, MediaBody, StreamEngine, StreamFault, StreamMedia, StreamOpen,
    content_type_for_extension,
};
use droppedneedle_media::stream::routes::StreamState;
use droppedneedle_media::test_support::stream_routes;
use serde_json::Value;
use tower::ServiceExt as _;

use crate::common::auth::{test_principal, with_test_principal};

/// What the fake engine observed on one open (principal + hints).
#[derive(Debug, Clone)]
struct Seen {
    user_id: String,
    source: AudioSource,
    key: String,
    format: Option<String>,
    max_bitrate_kbps: Option<i64>,
    estimate_content_length: bool,
}

/// One scripted object, served from memory.
#[derive(Debug, Clone)]
struct Canned {
    content_type: String,
    transcoded: bool,
    estimated_len: Option<u64>,
    bytes: Vec<u8>,
}

impl Canned {
    fn direct(content_type: &str, bytes: Vec<u8>) -> Self {
        Self {
            content_type: content_type.to_owned(),
            transcoded: false,
            estimated_len: None,
            bytes,
        }
    }

    fn media(self) -> StreamMedia {
        StreamMedia {
            content_type: self.content_type,
            total_len: self.bytes.len() as u64,
            transcoded: self.transcoded,
            estimated_len: self.estimated_len,
            etag: None,
            body: MediaBody::Bytes(self.bytes),
            lease: None,
        }
    }
}

/// Scripted per-key behavior. `LocalFile` resolves its content type through
/// the real gateway helper, returning InvalidInput for unstreamable formats.
#[derive(Debug, Clone)]
enum Script {
    LocalFile { ext: String, len: usize },
    Media(Canned),
    Fault(StreamFault),
}

/// Scripted engine: no disk, no network, no ffmpeg.
struct FakeEngine {
    scripts: HashMap<String, Script>,
    seen: Mutex<Vec<Seen>>,
}

impl FakeEngine {
    fn with(scripts: Vec<(&str, Script)>) -> Arc<Self> {
        Arc::new(Self {
            scripts: scripts
                .into_iter()
                .map(|(key, script)| (key.to_owned(), script))
                .collect(),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn observed(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen unlocks").clone()
    }
}

impl StreamEngine for FakeEngine {
    async fn open_stream(
        &self,
        request: StreamOpen,
        _head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        self.seen.lock().expect("seen unlocks").push(Seen {
            user_id: request.user_id.clone(),
            source: request.source,
            key: request.key.clone(),
            format: request.params.format.clone(),
            max_bitrate_kbps: request.params.max_bitrate_kbps,
            estimate_content_length: request.params.estimate_content_length,
        });
        let lookup = format!("{}/{}", request.source.as_str(), request.key);
        match self.scripts.get(&lookup) {
            None => Err(StreamFault::NotFound),
            Some(Script::Media(media)) => Ok(media.clone().media()),
            Some(Script::Fault(fault)) => Err(fault.clone()),
            Some(Script::LocalFile { ext, len }) => match content_type_for_extension(ext) {
                Some(content_type) => Ok(Canned::direct(content_type, fixture_bytes(*len)).media()),
                None => Err(StreamFault::InvalidInput {
                    message: format!("Unsupported audio format: {ext}"),
                }),
            },
        }
    }
}

/// Deterministic fixture bytes (prime stride avoids alignment illusions).
fn fixture_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

/// Router signed in as `user-1`, or anonymous when false.
fn app(engine: Arc<FakeEngine>, authed: bool) -> Router {
    let state = StreamState { engine };
    let router = stream_routes(state);
    if !authed {
        return router;
    }
    with_test_principal(
        router,
        test_principal("user-1", Role::User, "sess-1", SessionKind::Standard),
    )
}

async fn call(
    router: Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .oneshot(builder.body(Body::empty()).expect("request builds"))
        .await
        .expect("router answers");
    let status = response.status();
    let header_map = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads")
        .to_vec();
    (status, header_map, body)
}

async fn get(
    router: Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    call(router, Method::GET, uri, headers).await
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn envelope(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("error body is json")
}

fn local_app(ext: &str, len: usize) -> (Arc<FakeEngine>, Router) {
    let engine = FakeEngine::with(vec![(
        "local/song",
        Script::LocalFile {
            ext: ext.to_owned(),
            len,
        },
    )]);
    let router = app(Arc::clone(&engine), true);
    (engine, router)
}

// ---------------------------------------------------------------------------
// Full reads are never encoded
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_get_returns_exact_bytes_unencoded() {
    let (_engine, router) = local_app(".flac", 256);
    let (status, headers, body) = get(router, "/stream/local/song", &[]).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, fixture_bytes(256));
    assert_eq!(
        header(&headers, "content-type"),
        Some("audio/flac".to_owned())
    );
    assert_eq!(header(&headers, "content-length"), Some("256".to_owned()));
    assert_eq!(header(&headers, "accept-ranges"), Some("bytes".to_owned()));
    assert_eq!(header(&headers, "content-encoding"), None);
    assert_eq!(header(&headers, "content-range"), None);
}

// ---------------------------------------------------------------------------
// Range matrix: suffix/open/closed land 206; multi-range answers 416
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ranges_return_exact_slices() {
    for (range, from, to) in [
        ("bytes=0-9", 0, 10),
        ("bytes=0-0", 0, 1),
        ("bytes=200-", 200, 256),
        ("bytes=-16", 240, 256),
        ("bytes=-9999", 0, 256),
        ("bytes=250-9999", 250, 256),
    ] {
        let (_engine, router) = local_app(".mp3", 256);
        let (status, headers, body) = get(router, "/stream/local/song", &[("range", range)]).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(body, fixture_bytes(256)[from..to], "{range}");
        assert_eq!(
            header(&headers, "content-range"),
            Some(format!("bytes {from}-{}/256", to - 1)),
            "{range}"
        );
        assert_eq!(
            header(&headers, "content-length"),
            Some((to - from).to_string())
        );
    }
}

// ---------------------------------------------------------------------------
// Range matrix: the 416 set
// ---------------------------------------------------------------------------

/// Every range the file cannot meet, a multi-range ask included (as on
/// every stream route), is 416 with the sized `Content-Range`.
#[tokio::test]
async fn unsatisfiable_ranges_answer_416_with_sized_content_range() {
    for range in [
        "bytes=0-1,5-6",
        "bytes=256-",
        "bytes=999-",
        "bytes=50-40",
        "bytes=-0",
        "bytes=-",
        "bytes=",
        "bytes=abc",
        "items=0-9",
    ] {
        let (_engine, router) = local_app(".flac", 256);
        let (status, headers, body) = get(router, "/stream/local/song", &[("range", range)]).await;

        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
        assert_eq!(
            header(&headers, "content-range"),
            Some("bytes */256".to_owned()),
            "{range}"
        );
        assert_eq!(
            envelope(&body)["error"]["code"],
            "RANGE_NOT_SATISFIABLE",
            "{range}"
        );
    }
}

// ---------------------------------------------------------------------------
// HEAD mirrors GET headers with no body
// ---------------------------------------------------------------------------

/// HEAD answers GET's headers with no body: the whole file, then a suffix
/// range.
#[tokio::test]
async fn head_mirrors_get_without_body() {
    let (_engine, router) = local_app(".aac", 256);
    let (status, headers, body) = call(router, Method::HEAD, "/stream/local/song", &[]).await;

    assert_eq!(status, StatusCode::OK, "full");
    assert!(body.is_empty(), "full");
    assert_eq!(
        header(&headers, "content-type"),
        Some("audio/aac".to_owned()),
        "full"
    );
    assert_eq!(
        header(&headers, "content-length"),
        Some("256".to_owned()),
        "full"
    );
    assert_eq!(
        header(&headers, "accept-ranges"),
        Some("bytes".to_owned()),
        "full"
    );
    assert_eq!(header(&headers, "content-encoding"), None, "full");

    let (_engine, router) = local_app(".flac", 256);
    let (status, headers, body) = call(
        router,
        Method::HEAD,
        "/stream/local/song",
        &[("range", "bytes=-16")],
    )
    .await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT, "suffix range");
    assert!(body.is_empty(), "suffix range");
    assert_eq!(
        header(&headers, "content-range"),
        Some("bytes 240-255/256".to_owned()),
        "suffix range"
    );
    assert_eq!(
        header(&headers, "content-length"),
        Some("16".to_owned()),
        "suffix range"
    );
}

/// An audiobook `.m4b` streams as `audio/mp4`, with ranges and HEAD like
/// any other file.
#[tokio::test]
async fn m4b_streams_as_mp4_with_ranges_and_head() {
    let (_engine, router) = local_app(".m4b", 256);
    let (status, headers, body) =
        get(router, "/stream/local/song", &[("range", "bytes=10-19")]).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, fixture_bytes(256)[10..20]);
    assert_eq!(
        header(&headers, "content-type"),
        Some("audio/mp4".to_owned())
    );
    assert_eq!(
        header(&headers, "content-range"),
        Some("bytes 10-19/256".to_owned())
    );

    let (_engine, router) = local_app(".m4b", 256);
    let (status, headers, body) = call(router, Method::HEAD, "/stream/local/song", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(
        header(&headers, "content-type"),
        Some("audio/mp4".to_owned())
    );
    assert_eq!(header(&headers, "content-length"), Some("256".to_owned()));
    assert_eq!(header(&headers, "accept-ranges"), Some("bytes".to_owned()));
}

// ---------------------------------------------------------------------------
// Remote content types
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scripted_remote_body_keeps_upstream_content_type() {
    let bytes = fixture_bytes(128);
    let engine = FakeEngine::with(vec![(
        "plex/part-7",
        Script::Media(Canned::direct("audio/x-flac", bytes.clone())),
    )]);
    let (status, headers, body) = get(app(engine, true), "/stream/plex/part-7", &[]).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(
        header(&headers, "content-type"),
        Some("audio/x-flac".to_owned())
    );
}

// ---------------------------------------------------------------------------
// Query parsing and engine hints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn malformed_query_renders_envelope_not_plaintext() {
    let (_engine, router) = local_app(".mp3", 64);
    let (status, headers, body) = get(router, "/stream/local/song?max_bitrate=abc", &[]).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        header(&headers, "content-type"),
        Some("application/json".to_owned())
    );
    assert_eq!(envelope(&body)["error"]["code"], "INVALID_INPUT");
}

#[tokio::test]
async fn query_hints_and_principal_reach_engine() {
    let (engine, router) = local_app(".mp3", 64);
    let (status, _, _) = get(
        router,
        "/stream/local/song?format=mp3&max_bitrate=128&estimate_content_length=true",
        &[],
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let seen = engine.observed();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].user_id, "user-1");
    assert_eq!(seen[0].source, AudioSource::Local);
    assert_eq!(seen[0].key, "song");
    assert_eq!(seen[0].format, Some("mp3".to_owned()));
    assert_eq!(seen[0].max_bitrate_kbps, Some(128));
    assert!(seen[0].estimate_content_length);
}

// ---------------------------------------------------------------------------
// Fault mapping: 404/403/429/502
// ---------------------------------------------------------------------------

/// Each engine fault maps to its status, code and safe message: a missing
/// id is 404 with its source's message, a refusal passes its message
/// through, a full lease is 429 with Retry-After, and a failed read is 502,
/// the closed-list `REMOTE_UNAVAILABLE` for a media server and a plain fault
/// for a local file or a plugin. The request boundary writes the 502 bodies
/// (see `media_journey`).
#[tokio::test]
async fn faults_map_to_status_and_code() {
    let upstream = |source| {
        Script::Fault(StreamFault::Upstream {
            source,
            cause: "scripted".to_owned(),
        })
    };
    let forbidden = |message: &str| {
        Script::Fault(StreamFault::Forbidden {
            message: message.to_owned(),
        })
    };
    let outside = "Access denied: path is outside the music directory";
    let engine = FakeEngine::with(vec![
        ("local/nope", forbidden("Playback not allowed")),
        ("local/escape", forbidden(outside)),
        ("navidrome/busy", Script::Fault(StreamFault::Capacity)),
        ("plex/part-9", upstream(AudioSource::Plex)),
        ("local/song", upstream(AudioSource::Local)),
        ("plugin/mbid", upstream(AudioSource::Plugin)),
    ]);
    // (uri, status, code, message where the row pins one)
    let rows = [
        (
            "/stream/local/gone",
            StatusCode::NOT_FOUND,
            "STREAM_NOT_FOUND",
            Some("Track file not found"),
        ),
        (
            "/stream/jellyfin/gone",
            StatusCode::NOT_FOUND,
            "STREAM_NOT_FOUND",
            Some("Audio item not found"),
        ),
        (
            "/stream/local/nope",
            StatusCode::FORBIDDEN,
            "STREAM_FORBIDDEN",
            Some("Playback not allowed"),
        ),
        (
            "/stream/local/escape",
            StatusCode::FORBIDDEN,
            "STREAM_FORBIDDEN",
            Some(outside),
        ),
        (
            "/stream/navidrome/busy",
            StatusCode::TOO_MANY_REQUESTS,
            "STREAM_CAPACITY_EXHAUSTED",
            None,
        ),
        (
            "/stream/plex/part-9",
            StatusCode::BAD_GATEWAY,
            "REMOTE_UNAVAILABLE",
            None,
        ),
        (
            "/stream/local/song",
            StatusCode::BAD_GATEWAY,
            "INTERNAL_ERROR",
            None,
        ),
        (
            "/stream/plugin/mbid",
            StatusCode::BAD_GATEWAY,
            "INTERNAL_ERROR",
            None,
        ),
    ];
    for (uri, status, code, message) in rows {
        let (answered, headers, body) = get(app(Arc::clone(&engine), true), uri, &[]).await;
        assert_eq!(answered, status, "{uri}");
        let json = envelope(&body);
        assert_eq!(json["error"]["code"], code, "{uri}");
        if let Some(message) = message {
            assert_eq!(json["error"]["message"], message, "{uri}");
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(
                header(&headers, "retry-after"),
                Some("1".to_owned()),
                "{uri}"
            );
            assert_eq!(json["error"]["details"]["retry_after"], 1, "{uri}");
        }
    }
}

// ---------------------------------------------------------------------------
// Transcode landing: no ranges, no cache, no encoding, optional estimate
// ---------------------------------------------------------------------------

fn transcode_engine() -> Arc<FakeEngine> {
    let bytes = b"fake-transcoded-mp3-bytes".to_vec();
    FakeEngine::with(vec![(
        "local/song",
        Script::Media(Canned {
            content_type: "audio/mpeg".to_owned(),
            transcoded: true,
            estimated_len: Some(48_000),
            bytes,
        }),
    )])
}

/// A transcode ignores a range, is never cached, and carries a length only
/// when the client asks for the estimate. Where none was asked, the "25" is
/// the router's automatic stamp for the buffered fake body (production
/// transcode streams have unknown size and stay lengthless).
#[tokio::test]
async fn transcode_answers_lengthless_unless_asked() {
    let (status, headers, body) = get(
        app(transcode_engine(), true),
        "/stream/local/song",
        &[("range", "bytes=0-4")],
    )
    .await;

    assert_eq!(status, StatusCode::OK, "ranged GET");
    assert_eq!(body, b"fake-transcoded-mp3-bytes", "ranged GET");
    assert_eq!(
        header(&headers, "accept-ranges"),
        Some("none".to_owned()),
        "ranged GET"
    );
    assert_eq!(
        header(&headers, "cache-control"),
        Some("no-store".to_owned()),
        "ranged GET"
    );
    assert_eq!(header(&headers, "content-encoding"), None, "ranged GET");
    assert_eq!(header(&headers, "content-range"), None, "ranged GET");
    assert_eq!(
        header(&headers, "content-length"),
        Some("25".to_owned()),
        "ranged GET"
    );

    let (status, headers, _) = get(
        app(transcode_engine(), true),
        "/stream/local/song?estimate_content_length=true",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "estimate asked");
    assert_eq!(
        header(&headers, "content-length"),
        Some("48000".to_owned()),
        "estimate asked"
    );

    let (status, headers, _) = get(app(transcode_engine(), true), "/stream/local/song", &[]).await;
    assert_eq!(status, StatusCode::OK, "plain GET");
    assert_eq!(
        header(&headers, "content-length"),
        Some("25".to_owned()),
        "plain GET"
    );

    let (status, headers, body) = call(
        app(transcode_engine(), true),
        Method::HEAD,
        "/stream/local/song",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "HEAD");
    assert!(body.is_empty(), "HEAD");
    assert_eq!(
        header(&headers, "content-length"),
        Some("25".to_owned()),
        "HEAD"
    );
    assert_eq!(
        header(&headers, "accept-ranges"),
        Some("none".to_owned()),
        "HEAD"
    );
}

// ---------------------------------------------------------------------------
// Auth and routing shape
// ---------------------------------------------------------------------------

#[tokio::test]
async fn anonymous_stream_is_401_with_challenge() {
    let engine = FakeEngine::with(vec![(
        "local/song",
        Script::LocalFile {
            ext: ".mp3".to_owned(),
            len: 64,
        },
    )]);
    let (status, headers, body) = get(app(engine, false), "/stream/local/song", &[]).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&headers, "www-authenticate"),
        Some("Bearer".to_owned())
    );
    assert_eq!(envelope(&body)["error"]["code"], "UNAUTHORIZED");
}

#[tokio::test]
async fn plex_part_key_with_slashes_routes_whole_key() {
    let bytes = fixture_bytes(48);
    let engine = FakeEngine::with(vec![(
        "plex/library/parts/7/file.mp3",
        Script::Media(Canned::direct("audio/mpeg", bytes.clone())),
    )]);
    let (status, _, body) = get(
        app(Arc::clone(&engine), true),
        "/stream/plex/library/parts/7/file.mp3",
        &[],
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    let seen = engine.observed();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].source, AudioSource::Plex);
    assert_eq!(seen[0].key, "library/parts/7/file.mp3");
}

/// Verifies streaming fault taxonomy on the real local gateway:
/// 1. Unreadable filesystem faults (EACCES) answer 500 without leaking paths,
///    never 404.
/// 2. Database busy/closed faults answer 503 + Retry-After: 1 for both
///    unrestricted and restricted callers.
#[tokio::test]
async fn db_busy_returns_503_and_fs_fault_not_404() {
    use droppedneedle_media::stream::leases::TranscodeGate;
    use droppedneedle_media::stream::transcode::{FfmpegTranscoder, ProcessSpawner};
    use std::path::PathBuf;

    use crate::common::bundles::{NoRemote, StreamFolder};

    let make_router = |engine: Arc<_>, role: Role| {
        with_test_principal(
            stream_routes(StreamState { engine }),
            test_principal("user-1", role, "sess-1", SessionKind::Standard),
        )
    };

    // Case 1: Unreadable track file (EACCES) must answer 500, never 404, and
    // must never leak the filesystem path, for both local streaming and album
    // archive downloads.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = StreamFolder::new("fs-fault").await;
        folder.put("locked.flac", b"FLAC-DATA");
        let path = folder.path().join("locked.flac");
        let dl_roots = droppedneedle_library::scan::coordinator::SharedResolver::new(
            droppedneedle_library::scan::roots::RootRegistry::new(
                vec![droppedneedle_library::scan::roots::LibraryRoot::new(
                    "root-stream",
                    folder.path().to_path_buf(),
                    droppedneedle_library::scan::models::EffectivePolicy::Automatic,
                )],
                true,
                "rev-stream",
            ),
        );
        let dl_state = droppedneedle_media::stream::download::DownloadState::new(
            droppedneedle_media::stream::local_files::LibraryFiles::new(
                folder.platform().db.clone(),
                folder.platform().clock.clone(),
                dl_roots,
            ),
            folder.platform().settings.live(),
        );
        let make_dl_router = || {
            with_test_principal(
                droppedneedle_media::stream::download::routes()
                    .with_state(dl_state.clone())
                    .into_router(),
                test_principal("user-1", Role::Admin, "sess-1", SessionKind::Standard),
            )
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
        let blocked = std::fs::File::open(&path).is_err();
        let gateway = Arc::new(folder.gateway(
            NoRemote,
            FfmpegTranscoder::new(
                ProcessSpawner::with_path(PathBuf::from("/nonexistent/ffmpeg")),
                Arc::new(TranscodeGate::new()),
            ),
            false,
        ));
        let (status, _, body) = get(
            make_router(Arc::clone(&gateway), Role::Admin),
            "/stream/local/locked.flac",
            &[],
        )
        .await;
        let (dl_status, _, dl_body) = get(
            make_dl_router(),
            "/api/v3/download/local/album/album-stream",
            &[],
        )
        .await;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("restore perms");
        if blocked {
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "EACCES on a local track must return 500, not 404: {}",
                String::from_utf8_lossy(&body)
            );
            let text = String::from_utf8_lossy(&body);
            assert!(
                !text.contains(&path.to_string_lossy().into_owned()),
                "500 body must never leak filesystem paths: {text}"
            );
            assert_eq!(
                dl_status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "album archive with only unreadable tracks must return 500, not 404: {}",
                String::from_utf8_lossy(&dl_body)
            );
            let dl_text = String::from_utf8_lossy(&dl_body);
            assert!(
                !dl_text.contains(&path.to_string_lossy().into_owned()),
                "album archive 500 body must never leak filesystem paths: {dl_text}"
            );
        }
        // When the file is truly missing on disk, album archive still returns 404.
        std::fs::remove_file(&path).expect("remove locked.flac");
        let (missing_status, _, missing_body) = get(
            make_dl_router(),
            "/api/v3/download/local/album/album-stream",
            &[],
        )
        .await;
        assert_eq!(
            missing_status,
            StatusCode::NOT_FOUND,
            "album archive with missing files must still return 404"
        );
        assert_eq!(
            envelope(&missing_body)["error"]["code"],
            "NOT_FOUND",
            "missing album archive must return the JSON NOT_FOUND envelope"
        );
    }

    // Case 2: Closed/busy database returns 503 + Retry-After: 1 for both
    // unrestricted (locate_track) and restricted (track_for_restricted) callers.
    let scratch = crate::common::ScratchDir::new("stream-db-busy");
    let runtime = crate::common::scratch_runtime(&scratch.join("app.db")).await;
    let platform = crate::common::TestPlatform::on(runtime.db(), &scratch)
        .build()
        .await;
    let roots = droppedneedle_library::scan::coordinator::SharedResolver::new(
        droppedneedle_library::scan::roots::RootRegistry::new(
            vec![droppedneedle_library::scan::roots::LibraryRoot::new(
                "root-stream",
                scratch.to_path_buf(),
                droppedneedle_library::scan::models::EffectivePolicy::Automatic,
            )],
            true,
            "rev-stream",
        ),
    );
    let queue = droppedneedle_kernel::jobs::queue::JobQueue::new(
        platform.db.clone(),
        platform.clock.clone(),
    );
    let gateway = Arc::new(droppedneedle_media::stream::gateway::Gateway::new(
        droppedneedle_media::stream::local_files::LibraryFiles::new(
            platform.db.clone(),
            platform.clock.clone(),
            roots,
        ),
        droppedneedle_media::stream::gateway::PluginStreams {
            host: crate::common::bundles::idle_host(
                &platform,
                crate::common::library::library_core(&platform, queue),
            ),
            no_redirect: platform.http.public_direct_no_redirect().clone(),
            spool_dir: platform.config.temp_dir.clone(),
        },
        NoRemote,
        FfmpegTranscoder::new(
            ProcessSpawner::with_path(PathBuf::from("/nonexistent/ffmpeg")),
            Arc::new(TranscodeGate::new()),
        ),
        platform.settings.live(),
        false,
    ));
    // Shut down the runtime so the read pool closes (DbError::LaneClosed -> 503).
    runtime.shutdown().await;

    for (label, role) in [("unrestricted", Role::Admin), ("restricted", Role::User)] {
        let (status, headers, body) = get(
            make_router(Arc::clone(&gateway), role),
            "/stream/local/song.flac",
            &[],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "case {label}: DB busy/closed must return 503, got {status}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            header(&headers, "retry-after").as_deref(),
            Some("1"),
            "case {label}: 503 must carry Retry-After: 1"
        );
    }
}
