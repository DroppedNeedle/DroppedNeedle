//! Gateway-engine tests: the stream gates, confinement, and the engine seam.
//!
//! The engine (`Gateway`) is tested directly with a scripted remote reader
//! and a scripted ffmpeg service. No live servers, no real ffmpeg, no
//! network. Local reads are catalog tracks over a per-test library folder
//! under the system temp dir, removed afterwards. The last test puts the
//! real engine behind the stream routes: the per-user cap on concurrent
//! direct streams.

use droppedneedle_media::stream;

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_media::test_support::stream_routes;
use futures_util::StreamExt as _;
use serde_json::Value;
use stream::engine::{
    AudioSource, ChunkStream, Conversion, MediaBody, StreamEngine, StreamFault, StreamMedia,
    StreamOpen, StreamParams,
};
use stream::framing::open_file_range;
use stream::gateway::{Gateway, OUTSIDE_MESSAGE, RemoteMedia, RemoteReader};
use stream::leases::{
    CapacityExhausted, DIRECT_PRINCIPAL_LIMIT, DirectGate, GateLimits, OwnedDirectLease,
    TranscodeGate, WAIT_TIMEOUT,
};
use stream::routes::StreamState;
use stream::transcode::{FfmpegTranscoder, ProcessSpawner, StreamPlan, TranscodeError, Transcoder};
use tower::ServiceExt as _;

use crate::common::ScratchDir;
use crate::common::auth::{test_principal, with_test_principal};
use crate::common::bundles::StreamFolder;

/// Scripted remote reader: canned objects plus canned faults by key.
#[derive(Clone, Default)]
struct FakeRemote {
    objects: HashMap<String, RemoteMedia>,
    faults: HashMap<String, StreamFault>,
}

impl RemoteReader for FakeRemote {
    async fn open_stream(
        &self,
        _source: AudioSource,
        key: &str,
        _user_id: &str,
        _range_hint: Option<&str>,
        _head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        let canned: Result<RemoteMedia, StreamFault> = async {
            if let Some(fault) = self.faults.get(key) {
                return Err(fault.clone());
            }
            self.objects.get(key).cloned().ok_or(StreamFault::NotFound)
        }
        .await;
        canned.map(Into::into)
    }
}

/// Scripted ffmpeg service: canned output per call, or a canned fault.
#[derive(Clone)]
struct FakeTranscoder {
    chunks: Vec<Vec<u8>>,
    stall: bool,
    fault: Option<TranscodeError>,
    calls: Arc<std::sync::Mutex<Vec<StreamPlan>>>,
}

impl FakeTranscoder {
    fn succeeding(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks,
            stall: false,
            fault: None,
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn failing(fault: TranscodeError) -> Self {
        Self {
            chunks: Vec::new(),
            stall: false,
            fault: Some(fault),
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

impl Transcoder for FakeTranscoder {
    async fn stream(
        &self,
        _source: std::fs::File,
        plan: &StreamPlan,
        _principal: &str,
        _direct: Option<OwnedDirectLease>,
    ) -> Result<ChunkStream, TranscodeError> {
        self.calls.lock().unwrap().push(plan.clone());
        if let Some(fault) = &self.fault {
            return Err(fault.clone());
        }
        let chunks = futures_util::stream::iter(self.chunks.clone().into_iter().map(Ok));
        // A stalling body never ends after its chunks, like a transcode
        // still running.
        Ok(if self.stall {
            chunks.chain(futures_util::stream::pending()).boxed()
        } else {
            chunks.boxed()
        })
    }
}

/// One engine over a library folder, a fake remote, and a fake ffmpeg.
fn engine(
    root: &StreamFolder,
    remote: FakeRemote,
    transcoder: FakeTranscoder,
    ffmpeg_present: bool,
) -> Gateway<FakeRemote, FakeTranscoder> {
    root.gateway(remote, transcoder, ffmpeg_present)
}

/// Whole bytes of a local direct open, read through its open file handle.
async fn file_bytes(media: StreamMedia) -> Vec<u8> {
    let chunks = match media.body {
        MediaBody::OpenFile(file) => open_file_range(file, 0, media.total_len),
        other => panic!("a local direct read streams from the file, got {other:?}"),
    };
    chunks.map(|chunk| chunk.unwrap()).concat().await
}

/// One open request with default (direct) params.
fn open(source: AudioSource, key: &str) -> StreamOpen {
    StreamOpen {
        source,
        key: key.to_owned(),
        user_id: "user-1".to_owned(),
        restricted: false,
        params: StreamParams::default(),
        head_checks_slots: false,
        range_hint: None,
    }
}

/// One open request with transcode hints.
fn open_transcode(key: &str, format: &str) -> StreamOpen {
    StreamOpen {
        source: AudioSource::Local,
        key: key.to_owned(),
        user_id: "user-1".to_owned(),
        restricted: false,
        params: StreamParams {
            format: Some(format.to_owned()),
            max_bitrate_kbps: None,
            estimate_content_length: false,
            start_seconds: 0.0,
        },
        head_checks_slots: false,
        range_hint: None,
    }
}

/// A key is a track id, never a path, and a track whose file leads out
/// of the library folder through a link is refused.
#[tokio::test]
#[cfg(unix)]
async fn keys_are_tracks_and_links_out_are_forbidden() {
    let root = StreamFolder::new("confined").await;
    root.put("song.mp3", b"MP3");
    let outside = ScratchDir::new("confined-outside");
    std::fs::write(outside.join("secret.mp3"), b"SECRET").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.mp3"), root.path().join("link.mp3")).unwrap();
    root.index("link.mp3");
    let app = engine(
        &root,
        FakeRemote::default(),
        FakeTranscoder::succeeding(vec![]),
        true,
    );

    // An id that is no local track is not found for everyone, so the apps
    // still try a plugin; only a local track the caller may not play is
    // refused.
    let restricted = |key: &str| StreamOpen {
        restricted: true,
        ..open(AudioSource::Local, key)
    };
    for key in ["../song.mp3", "/etc/hostname", "", "sub/../../song.mp3"] {
        for request in [open(AudioSource::Local, key), restricted(key)] {
            let fault = app.open_stream(request, false).await.unwrap_err();
            assert_eq!(fault, StreamFault::NotFound, "key: {key}");
        }
    }
    let fault = app
        .open_stream(restricted("song.mp3"), false)
        .await
        .unwrap_err();
    assert_eq!(fault, StreamFault::Refused);

    let fault = app
        .open_stream(open(AudioSource::Local, "link.mp3"), false)
        .await
        .unwrap_err();
    assert_eq!(
        fault,
        StreamFault::Forbidden {
            message: OUTSIDE_MESSAGE.to_owned()
        }
    );

    let media = app
        .open_stream(open(AudioSource::Local, "song.mp3"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, b"MP3");
}

#[tokio::test]
async fn wma_never_streams() {
    let root = StreamFolder::new("wma").await;
    root.put("song.wma", b"WMA");
    let app = engine(
        &root,
        FakeRemote::default(),
        FakeTranscoder::succeeding(vec![]),
        true,
    );

    let fault = app
        .open_stream(open(AudioSource::Local, "song.wma"), false)
        .await
        .unwrap_err();
    assert_eq!(
        fault,
        StreamFault::InvalidInput {
            message: "Unsupported audio format".to_owned()
        }
    );
}

/// `format=raw` serves the file's own bytes, and a gateway built without
/// ffmpeg serves a transcode ask direct; neither runs the transcoder.
#[tokio::test]
async fn direct_when_raw_or_ffmpeg_absent() {
    let root = StreamFolder::new("direct-fallback").await;
    root.put("song.flac", b"FLAC-BYTES");
    for (case, format, ffmpeg_present) in [("raw", "raw", true), ("ffmpeg absent", "mp3", false)] {
        let transcoder = FakeTranscoder::succeeding(vec![b"SHOULD-NOT-RUN".to_vec()]);
        let calls = Arc::clone(&transcoder.calls);
        let app = engine(&root, FakeRemote::default(), transcoder, ffmpeg_present);

        let media = app
            .open_stream(open_transcode("song.flac", format), false)
            .await
            .unwrap();
        assert!(!media.transcoded, "{case}");
        assert_eq!(file_bytes(media).await, b"FLAC-BYTES", "{case}");
        assert!(calls.lock().unwrap().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn transcode_capacity_maps_to_fault() {
    let root = StreamFolder::new("transcode-cap").await;
    root.put("song.flac", b"FLAC-BYTES");
    let app = engine(
        &root,
        FakeRemote::default(),
        FakeTranscoder::failing(TranscodeError::Capacity),
        true,
    );

    let fault = app
        .open_stream(open_transcode("song.flac", "mp3"), false)
        .await
        .unwrap_err();
    assert_eq!(fault, StreamFault::Capacity);

    // The web player asks with a HEAD why its GET failed, so while every
    // slot is taken that HEAD refuses as the GET does. A music app's does
    // not: the GET it sends next waits for the slot.
    let gate = Arc::new(TranscodeGate::with_limits(GateLimits {
        global: 1,
        per_key: 1,
        max_waiters: 4,
        wait: std::time::Duration::from_millis(20),
    }));
    let held = gate.acquire_owned("someone-else").await.unwrap();
    let transcoder = FfmpegTranscoder::new(
        ProcessSpawner::with_path("/no/ffmpeg/runs/here".into()),
        Arc::clone(&gate),
    );
    let engine = root.gateway(FakeRemote::default(), transcoder, true);
    let from_an_app = engine
        .open_stream(open_transcode("song.flac", "mp3"), true)
        .await
        .expect("an app's HEAD answers while the slots are taken");
    assert!(from_an_app.transcoded);
    let app = stream_app(engine);
    let uri = "/stream/local/song.flac?format=mp3";
    for method in ["GET", "HEAD"] {
        let (status, headers, _) = call_raw(app.clone(), method, uri, &[]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{method}");
        assert_eq!(
            stream_header(&headers, "retry-after"),
            Some("1".to_owned()),
            "{method}"
        );
    }
    drop(held);
    let (status, _, _) = call_raw(app, "HEAD", uri, &[]).await;
    assert_eq!(status, StatusCode::OK, "a slot is free again");
}

#[tokio::test]
async fn seek_then_transcode_starts_at_offset() {
    // The seek offset rides the params into decide(), so the ffmpeg
    // plan starts at T instead of 0.
    let root = StreamFolder::new("seek-transcode").await;
    root.put("song.flac", b"FLAC-BYTES");
    let transcoder = FakeTranscoder::succeeding(vec![b"OUT".to_vec()]);
    let calls = Arc::clone(&transcoder.calls);
    let app = engine(&root, FakeRemote::default(), transcoder, true);

    let mut request = open_transcode("song.flac", "mp3");
    request.params.start_seconds = 42.5;
    let media = app.open_stream(request, false).await.unwrap();
    assert!(media.transcoded);
    let plans = calls.lock().unwrap();
    assert_eq!(plans.len(), 1);
    match &plans[0] {
        StreamPlan::Transcode { start_seconds, .. } => {
            assert_eq!(*start_seconds, 42.5);
        }
        StreamPlan::Direct { .. } => panic!("seek-transcode must not land direct"),
    }
}

/// Both pools are one gate type: a global cap, a per-key cap, a bounded
/// wait that ends in `CapacityExhausted` (the routers' 429), and a slot
/// that comes back when its lease drops.
#[tokio::test]
async fn gate_bounds_globally_and_per_key_then_frees() {
    let gate = Arc::new(TranscodeGate::with_limits(GateLimits {
        global: 2,
        per_key: 1,
        max_waiters: 4,
        wait: std::time::Duration::from_millis(50),
    }));
    let alice = gate.acquire_owned("alice").await.unwrap();
    let _bob = gate.acquire_owned("bob").await.unwrap();
    assert_eq!(gate.active(), 2);
    assert_eq!(
        gate.acquire_owned("carol").await.unwrap_err(),
        CapacityExhausted,
        "global cap"
    );
    drop(alice);
    assert_eq!(
        gate.acquire_owned("bob").await.unwrap_err(),
        CapacityExhausted,
        "per-key cap with a global slot free"
    );
    assert_eq!(gate.waiter_count(), 0, "timed-out waiters leave no trace");
    let _alice = gate.acquire_owned("alice").await.unwrap();
    assert_eq!(gate.active(), 2);
}

#[tokio::test]
async fn cancelled_acquire_leaves_no_waiter() {
    let gate = Arc::new(DirectGate::with_limits(GateLimits {
        global: 1,
        per_key: 8,
        max_waiters: 4,
        wait: std::time::Duration::from_secs(5),
    }));
    let _held = gate.acquire_owned("user-1").await.unwrap();

    // Poll once so the waiter registers, then drop the future: the cancel
    // guard must remove the waiter instead of blocking the queue forever.
    let waker = futures_util::task::noop_waker();
    let mut context = std::task::Context::from_waker(&waker);
    let mut waiter = Box::pin(gate.acquire_owned("user-2"));
    assert!(matches!(
        waiter.as_mut().poll(&mut context),
        std::task::Poll::Pending
    ));
    assert_eq!(gate.waiter_count(), 1);
    drop(waiter);
    assert_eq!(gate.waiter_count(), 0);
}

// The open reads lazily: a direct file comes back as the file and its
// size, HEAD of a transcode never starts ffmpeg, and transcode output
// arrives before the transcode ends.
#[tokio::test]
async fn streaming_open_reads_lazily() {
    let root = StreamFolder::new("lazy").await;
    root.put("song.flac", b"FLAC-BYTES");
    let mut transcoder = FakeTranscoder::succeeding(vec![b"FIRST".to_vec()]);
    transcoder.stall = true;
    let calls = Arc::clone(&transcoder.calls);
    let app = engine(&root, FakeRemote::default(), transcoder, true);

    let direct = app
        .open_stream(open(AudioSource::Local, "song.flac"), false)
        .await
        .unwrap();
    assert_eq!(direct.total_len, 10);
    assert!(
        direct.etag.is_some(),
        "direct local reads carry a strong ETag"
    );
    let MediaBody::OpenFile(file) = direct.body else {
        panic!("direct reads stream from the open file handle");
    };
    let slice: Vec<u8> = open_file_range(file, 2, 3)
        .map(|chunk| chunk.unwrap())
        .concat()
        .await;
    assert_eq!(slice, b"AC-");

    let head = app
        .open_stream(open_transcode("song.flac", "mp3"), true)
        .await
        .unwrap();
    assert!(head.transcoded);
    assert!(matches!(head.body, MediaBody::Empty));
    assert!(calls.lock().unwrap().is_empty(), "HEAD runs no ffmpeg");

    let live = app
        .open_stream(open_transcode("song.flac", "mp3"), false)
        .await
        .unwrap();
    assert_eq!(live.content_type, "audio/mpeg");
    let MediaBody::Chunks(mut chunks) = live.body else {
        panic!("transcodes stream chunk by chunk");
    };
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), chunks.next())
        .await
        .expect("the first chunk arrives while the transcode runs");
    assert_eq!(first.unwrap().unwrap(), b"FIRST");
}

// ---------------------------------------------------------------------------
// Through the stream routes: the per-user caps
// ---------------------------------------------------------------------------

/// One request returning raw bytes (stream bodies are not JSON).
async fn call_raw(
    app: Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request builds"))
        .await
        .expect("router responds");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .expect("body reads")
        .to_vec();
    (status, headers, bytes)
}

/// Stream routes signed in as `user-1`.
fn stream_app<E: StreamEngine + Send + Sync + 'static>(engine: E) -> Router {
    let state = StreamState {
        engine: Arc::new(engine),
    };
    with_test_principal(
        stream_routes(state),
        test_principal("user-1", Role::User, "sess-1", SessionKind::Standard),
    )
}

fn stream_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Transcoder that never runs: the caps test only opens remote keys.
struct NeverTranscoder;

impl Transcoder for NeverTranscoder {
    async fn stream(
        &self,
        _source: std::fs::File,
        _plan: &StreamPlan,
        _principal: &str,
        _direct: Option<OwnedDirectLease>,
    ) -> Result<ChunkStream, TranscodeError> {
        Err(TranscodeError::Capacity)
    }
}

/// Remote reader serving one canned object.
struct CannedRemote {
    media: RemoteMedia,
}

impl RemoteReader for CannedRemote {
    async fn open_stream(
        &self,
        _source: AudioSource,
        _key: &str,
        _user_id: &str,
        _range_hint: Option<&str>,
        _head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        let canned: Result<RemoteMedia, StreamFault> = async { Ok(self.media.clone()) }.await;
        canned.map(Into::into)
    }
}

/// Remote reader that holds every fetch until released, so the direct-gate
/// slots stay occupied while the N+1th request arrives. Clones share one
/// gate, so the test holds a control handle beside the engine's copy.
#[derive(Clone)]
struct BlockingRemote {
    inner: Arc<BlockingRemoteInner>,
}

struct BlockingRemoteInner {
    media: RemoteMedia,
    entries: tokio::sync::watch::Sender<usize>,
    release: tokio::sync::Notify,
}

impl BlockingRemote {
    fn new(media: RemoteMedia) -> Self {
        Self {
            inner: Arc::new(BlockingRemoteInner {
                media,
                entries: tokio::sync::watch::Sender::new(0),
                release: tokio::sync::Notify::new(),
            }),
        }
    }

    async fn wait_for_entries(&self, want: usize) {
        let mut entries = self.inner.entries.subscribe();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            entries.wait_for(|entered| *entered >= want),
        )
        .await
        .expect("holders reach the remote")
        .expect("the remote is alive");
    }
}

impl RemoteReader for BlockingRemote {
    async fn open_stream(
        &self,
        _source: AudioSource,
        _key: &str,
        _user_id: &str,
        _range_hint: Option<&str>,
        _head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        let canned: Result<RemoteMedia, StreamFault> = async {
            self.inner.entries.send_modify(|entered| *entered += 1);
            self.inner.release.notified().await;
            Ok(self.inner.media.clone())
        }
        .await;
        canned.map(Into::into)
    }
}

/// Each plan a transcode ran with and the bytes it read.
type SeenReads = Arc<std::sync::Mutex<Vec<(StreamPlan, Vec<u8>)>>>;

/// Transcoder that reads the whole source it is handed, so a test sees
/// what ffmpeg would have read, and answers canned output.
#[derive(Clone, Default)]
struct ReadingTranscoder {
    seen: SeenReads,
}

impl Transcoder for ReadingTranscoder {
    async fn stream(
        &self,
        mut source: std::fs::File,
        plan: &StreamPlan,
        _principal: &str,
        _direct: Option<OwnedDirectLease>,
    ) -> Result<ChunkStream, TranscodeError> {
        let mut read = Vec::new();
        std::io::Read::read_to_end(&mut source, &mut read).expect("the spool reads");
        self.seen.lock().unwrap().push((plan.clone(), read));
        Ok(futures_util::stream::iter([Ok(b"FLAC-OUT".to_vec())]).boxed())
    }
}

/// A media server's ALAC file asked for as FLAC is copied to a temp file
/// that ffmpeg reads, from the seek offset; with converting off, or no
/// ffmpeg, the web player's route refuses with a code rather than sending
/// the original, for a media server track and a library file alike.
#[tokio::test]
async fn remote_alac_converts_and_refuses_when_converting_is_off() {
    let alac = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/library/alac_short.m4a"),
    )
    .expect("the ALAC fixture reads");
    let remote = || CannedRemote {
        media: RemoteMedia {
            content_type: "audio/mp4".to_owned(),
            bytes: alac.clone(),
        },
    };
    let root = StreamFolder::new("remote-alac").await;
    root.put("song.m4a", &alac);

    let transcoder = ReadingTranscoder::default();
    let app = stream_app(root.gateway(remote(), transcoder.clone(), true));
    let (status, headers, body) = call_raw(
        app,
        "GET",
        "/stream/jellyfin/item-1?format=flac&start_seconds=42",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stream_header(&headers, "content-type"),
        Some("audio/flac".to_owned())
    );
    assert_eq!(body, b"FLAC-OUT");
    let seen = transcoder.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    match &seen[0].0 {
        StreamPlan::Transcode {
            out_format,
            start_seconds,
            ..
        } => {
            assert_eq!(out_format.name(), "flac");
            assert_eq!(*start_seconds, 42.0);
        }
        StreamPlan::Direct { .. } => panic!("an ALAC file asked for as FLAC converts"),
    }
    assert_eq!(seen[0].1, alac, "ffmpeg reads the media server's bytes");

    let conversion = |ffmpeg| root.gateway(remote(), NeverTranscoder, ffmpeg).conversion();
    assert_eq!(conversion(true), Some(Conversion::On));
    assert_eq!(conversion(false), Some(Conversion::Unavailable));
    root.set_transcoding(false).await;
    assert_eq!(conversion(true), Some(Conversion::Off));

    for (case, ffmpeg, uri) in [
        (
            "converting off",
            true,
            "/stream/jellyfin/item-1?format=flac",
        ),
        (
            "converting off, library file",
            true,
            "/stream/local/song.m4a?format=flac",
        ),
        ("no ffmpeg", false, "/stream/navidrome/item-1?format=flac"),
    ] {
        if !ffmpeg {
            root.set_transcoding(true).await;
        }
        let app = stream_app(root.gateway(remote(), NeverTranscoder, ffmpeg));
        let (status, _, body) = call_raw(app, "GET", uri, &[]).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}");
        let envelope: Value = serde_json::from_slice(&body).expect("409 envelope is json");
        assert_eq!(envelope["error"]["code"], "TRANSCODE_UNAVAILABLE", "{case}");
    }

    // Without a format the original still plays, and `raw` asks for it.
    let app = stream_app(root.gateway(remote(), NeverTranscoder, false));
    for uri in [
        "/stream/jellyfin/item-1",
        "/stream/jellyfin/item-1?format=raw",
    ] {
        let (status, _, body) = call_raw(app.clone(), "GET", uri, &[]).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body, alac, "{uri}");
    }
}

/// The clock is paused, so the N+1th request's wait at the gate passes in
/// virtual time once every holder is parked at the remote.
#[tokio::test(start_paused = true)]
async fn media_concurrent_streams_under_caps() {
    assert_eq!(
        DIRECT_PRINCIPAL_LIMIT, 8,
        "the eight join arms below track the per-principal cap"
    );
    let bytes: Vec<u8> = (0..1024).map(|index| (index % 251) as u8).collect();
    let media = RemoteMedia {
        content_type: "audio/mpeg".to_owned(),
        bytes: bytes.clone(),
    };
    let root = StreamFolder::new("media-caps").await;

    // Under the caps, N concurrent reads all succeed.
    let engine = root.gateway(
        CannedRemote {
            media: media.clone(),
        },
        NeverTranscoder,
        false,
    );
    let app = stream_app(engine);
    let (r0, r1, r2, r3, r4, r5, r6, r7) = tokio::join!(
        call_raw(app.clone(), "GET", "/stream/plex/part-1", &[]),
        call_raw(
            app.clone(),
            "GET",
            "/stream/plex/part-1",
            &[("range", "bytes=0-9")]
        ),
        call_raw(app.clone(), "GET", "/stream/plex/part-1", &[]),
        call_raw(
            app.clone(),
            "GET",
            "/stream/plex/part-1",
            &[("range", "bytes=0-9")]
        ),
        call_raw(app.clone(), "GET", "/stream/plex/part-1", &[]),
        call_raw(
            app.clone(),
            "GET",
            "/stream/plex/part-1",
            &[("range", "bytes=0-9")]
        ),
        call_raw(app.clone(), "GET", "/stream/plex/part-1", &[]),
        call_raw(
            app.clone(),
            "GET",
            "/stream/plex/part-1",
            &[("range", "bytes=0-9")]
        ),
    );
    for (index, (status, headers, body)) in [r0, r1, r2, r3, r4, r5, r6, r7].into_iter().enumerate()
    {
        if index % 2 == 0 {
            assert_eq!(status, StatusCode::OK, "reader {index}");
            assert_eq!(body, bytes, "reader {index}");
        } else {
            assert_eq!(status, StatusCode::PARTIAL_CONTENT, "reader {index}");
            assert_eq!(body, bytes[0..10], "reader {index}");
            assert_eq!(
                stream_header(&headers, "content-range"),
                Some("bytes 0-9/1024".to_owned()),
                "reader {index}"
            );
        }
    }

    // With all N slots held, the N+1th request waits out the gate and 429s.
    // The leases release before the responses send, so the 429 only shows
    // while the N holders are still inside their opens.
    let blocking = BlockingRemote::new(media.clone());
    let engine = root.gateway(blocking.clone(), NeverTranscoder, false);
    let app = stream_app(engine);
    let mut holders = Vec::new();
    for _ in 0..DIRECT_PRINCIPAL_LIMIT {
        let app = app.clone();
        holders.push(tokio::spawn(async move {
            call_raw(app, "GET", "/stream/plex/part-1", &[]).await
        }));
    }
    blocking.wait_for_entries(DIRECT_PRINCIPAL_LIMIT).await;
    let (status, headers, body) = tokio::time::timeout(
        WAIT_TIMEOUT + std::time::Duration::from_secs(10),
        call_raw(app.clone(), "GET", "/stream/plex/part-1", &[]),
    )
    .await
    .expect("the N+1th request answers");
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(stream_header(&headers, "retry-after"), Some("1".to_owned()));
    let envelope: Value = serde_json::from_slice(&body).expect("429 envelope is json");
    assert_eq!(envelope["error"]["code"], "STREAM_CAPACITY_EXHAUSTED");

    blocking.inner.release.notify_waiters();
    let [h0, h1, h2, h3, h4, h5, h6, h7]: [_; 8] = holders.try_into().expect("eight holders");
    let (r0, r1, r2, r3, r4, r5, r6, r7) = tokio::join!(h0, h1, h2, h3, h4, h5, h6, h7);
    for result in [r0, r1, r2, r3, r4, r5, r6, r7] {
        let (status, _, body) = result.expect("holder completes");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, bytes);
    }
}

#[tokio::test]
async fn direct_play_etag_if_match_if_range_and_open_fd_survival() {
    let root = StreamFolder::new("etag-conditionals").await;
    let payload: Vec<u8> = (0..64u8).collect();
    root.put("song.flac", &payload);
    let app = stream_app(engine(
        &root,
        FakeRemote::default(),
        FakeTranscoder::succeeding(vec![]),
        false,
    ));

    // 1) GET and HEAD return the same strong quoted ETag.
    let (status, headers, body) =
        call_raw(app.clone(), "GET", "/stream/local/song.flac", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, payload);
    let etag = stream_header(&headers, "etag").expect("direct GET carries ETag");
    assert!(
        etag.starts_with('"') && etag.ends_with('"') && !etag.starts_with("W/"),
        "ETag must be a strong quoted tag, got {etag}"
    );
    let (head_status, head_headers, head_body) =
        call_raw(app.clone(), "HEAD", "/stream/local/song.flac", &[]).await;
    assert_eq!(head_status, StatusCode::OK);
    assert!(head_body.is_empty());
    assert_eq!(stream_header(&head_headers, "etag"), Some(etag.clone()));

    // 2) If-Match: exact match, comma list, and wildcard succeed.
    for value in [etag.as_str(), "*", &format!("\"other-tag\", {etag}")] {
        let (status, _, got) = call_raw(
            app.clone(),
            "GET",
            "/stream/local/song.flac",
            &[("if-match", value)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "If-Match={value}");
        assert_eq!(got, payload, "If-Match={value}");
    }

    // 3) If-Match mismatch and weak ETag return 412 BEFORE Range evaluation
    // (even when Range is out-of-bounds).
    let weak = format!("W/{etag}");
    for bad in ["\"stale-etag\"", weak.as_str()] {
        let (status, _, _) = call_raw(
            app.clone(),
            "GET",
            "/stream/local/song.flac",
            &[("if-match", bad), ("range", "bytes=9999-")],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::PRECONDITION_FAILED,
            "If-Match={bad} must 412 before Range 416"
        );
    }

    // 4) If-Range exact match honours Range (206 for valid, 416 for OOB).
    let (status, headers, slice) = call_raw(
        app.clone(),
        "GET",
        "/stream/local/song.flac",
        &[("if-range", etag.as_str()), ("range", "bytes=4-11")],
    )
    .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(slice, &payload[4..12]);
    assert_eq!(stream_header(&headers, "etag"), Some(etag.clone()));
    assert_eq!(
        stream_header(&headers, "content-range"),
        Some("bytes 4-11/64".to_owned())
    );
    let (status, _, _) = call_raw(
        app.clone(),
        "GET",
        "/stream/local/song.flac",
        &[("if-range", etag.as_str()), ("range", "bytes=9999-")],
    )
    .await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);

    // 5) If-Range mismatch, weak ETag, or HTTP-date ignores Range (even stale
    // OOB Range) and falls back to 200 OK full file with ETag.
    for fallback in [
        "\"stale-etag\"",
        weak.as_str(),
        "Wed, 21 Oct 2015 07:28:00 GMT",
    ] {
        let (status, headers, got) = call_raw(
            app.clone(),
            "GET",
            "/stream/local/song.flac",
            &[("if-range", fallback), ("range", "bytes=9999-")],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "If-Range={fallback} must fall back to 200 full file"
        );
        assert_eq!(got, payload);
        assert_eq!(stream_header(&headers, "etag"), Some(etag.clone()));
    }

    // 6) Open-fd survival: unlinking and replacing the file at its path after
    // open_stream still streams the exact original bytes from the pinned inode.
    let gw = engine(
        &root,
        FakeRemote::default(),
        FakeTranscoder::succeeding(vec![]),
        false,
    );
    let media = gw
        .open_stream(open(AudioSource::Local, "song.flac"), false)
        .await
        .expect("opens direct stream");
    let path = root.path().join("song.flac");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"REPLACED-NEW-INODE-BYTES").unwrap();
    assert_eq!(
        file_bytes(media).await,
        payload,
        "pinned OpenFile fd must survive concurrent unlink+replace"
    );
}

fn stream_app_as<E: StreamEngine + Send + Sync + 'static>(
    engine: E,
    user_id: &str,
    restricted: bool,
) -> Router {
    let state = StreamState {
        engine: Arc::new(engine),
    };
    let library = if restricted {
        droppedneedle_auth::users::models::LibrarySetting::from_stored(
            droppedneedle_auth::users::models::LibraryMode::Own,
            true,
        )
    } else {
        droppedneedle_auth::users::models::LibrarySetting::WHOLE
    };
    let principal =
        test_principal(user_id, Role::User, "sess-1", SessionKind::Standard).with_library(library);
    assert_eq!(principal.restricted(), restricted);
    with_test_principal(stream_routes(state), principal)
}

#[tokio::test]
async fn plugin_file_streams_enforce_may_play_scope_precedence_and_pinned_fd() {
    use crate::common::plugin_fakes::FakeLauncher;
    use crate::common::probe::Probe as _;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_library::scan::coordinator::SharedResolver;
    use droppedneedle_library::scan::models::EffectivePolicy;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_media::stream::gateway::PluginStreams;
    use droppedneedle_media::stream::local_files::LibraryFiles;
    use droppedneedle_plugins::host::PluginHost;
    use droppedneedle_plugins::protocol::methods;

    let root = StreamFolder::new("plugin-may-play").await;
    let music = root.path().to_path_buf();
    let nested = music.join("nested");
    std::fs::create_dir_all(&nested).unwrap();

    // Admin-symlinked root alias pointing to the real music root.
    let alias_scratch = ScratchDir::new("plugin-may-play-alias");
    let alias_music = alias_scratch.join("music-link");
    std::os::unix::fs::symlink(&music, &alias_music).unwrap();

    let unapproved_bytes = b"UNAPPROVED-FLAC-BYTES";
    let approved_bytes = b"APPROVED-FLAC-BYTES-0123456789";
    let jam_bytes = b"JAM-FLAC-BYTES";
    let playlist_bytes = b"PLAYLIST-FLAC-BYTES";
    let nfd_bytes = b"NFD-NFC-OVERLAP-BYTES";
    root.put("unapproved.flac", unapproved_bytes);
    root.put("unapproved.wma", b"WMA-SECRET");
    root.put("approved.flac", approved_bytes);
    root.put("jam.flac", jam_bytes);
    root.put("playlist.flac", playlist_bytes);
    root.put("excluded.flac", b"EXCLUDED");
    root.put("missing.flac", b"MISSING");
    std::fs::write(music.join("unindexed.flac"), b"UNINDEXED").unwrap();

    // NFD filename on disk under nested root, indexed as NFC under root-inner.
    let nfd_name = "Cafe\u{0301}.flac";
    let nfc_name = "Caf\u{00e9}.flac";
    std::fs::write(nested.join(nfd_name), nfd_bytes).unwrap();

    let platform = root.platform();
    let now_ms = platform.clock.now_ms();
    // Seed users, albums, holdings (Arm 1), live Jam (Arm 2), and readable playlist (Arm 3).
    platform.db.exec(
        "INSERT INTO auth_users (id, display_name, role, library_mode, created_at) \
         VALUES ('user-1', 'User One', 'user', 'own', 0), \
                ('owner-unrestricted', 'Owner', 'user', 'whole', 0)",
        [],
    );
    for album_id in [
        "album-approved",
        "album-jam",
        "album-playlist",
        "album-overlap",
    ] {
        platform.db.exec(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES (?1, 'root-stream', ?1, ?1, ?1, 'artist-stream', 'manual', 0, 0)",
            rusqlite::params![album_id],
        );
    }
    for (track_id, album_id, availability) in [
        ("approved.flac", "album-approved", "indexed"),
        ("jam.flac", "album-jam", "indexed"),
        ("playlist.flac", "album-playlist", "indexed"),
        ("excluded.flac", "album-approved", "excluded"),
        ("missing.flac", "album-approved", "missing"),
    ] {
        platform.db.exec(
            "UPDATE local_tracks SET local_album_id = ?2, availability = ?3 WHERE id = ?1",
            rusqlite::params![track_id, album_id, availability],
        );
    }
    platform.db.exec(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, \
         file_format, availability, ingest_source, imported_at, membership_source) \
         VALUES ('overlap-nfd', 'album-overlap', 'root-inner', ?1, ?2, 'overlap-nfd', 0, 0, 's', \
         'Cafe', 'cafe', 'Artist', 'artist', 'Overlap', 'overlap', 'flac', 'indexed', 'scan', 0, 'manual')",
        rusqlite::params![
            nested.join(nfd_name).to_string_lossy().into_owned(),
            nfc_name
        ],
    );
    // Arm 1: user-1 owns album-approved and album-overlap.
    platform.db.exec(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('user-1', 'album-approved', 'added', 0), \
                ('user-1', 'album-overlap', 'added', 0)",
        [],
    );
    // Arm 2: user-1 is joined to a live Jam with jam.flac queued.
    platform.db.exec(
        "INSERT INTO catalog_jams (id, host_user_id, name, songs_wait, playing_json, revision, created_at, expires_at) \
         VALUES ('jam-1', 'owner-unrestricted', 'Live Jam', 0, '{}', 1, 0, ?1)",
        rusqlite::params![now_ms + 3_600_000],
    );
    platform.db.exec(
        "INSERT INTO catalog_jam_people (jam_id, user_id, state) \
         VALUES ('jam-1', 'user-1', 'joined')",
        [],
    );
    platform.db.exec(
        "INSERT INTO catalog_jam_songs (jam_id, track_id, place, played) \
         VALUES ('jam-1', 'jam.flac', 1, 0)",
        [],
    );
    // Arm 3: public playlist owned by unrestricted user containing playlist.flac.
    platform.db.exec(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-1', 'Public Mix', 0, 0, 'owner-unrestricted', 1)",
        [],
    );
    platform.db.exec(
        "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, source_type, created_at, library_file_id) \
         VALUES ('plt-1', 'pl-1', 0, 'Playlist Song', 'Artist', 'Album', 'local', 0, 'playlist.flac')",
        [],
    );

    let downloads = ScratchDir::new("plugin-may-play-dl");
    let dl_file = downloads.join("staged.flac");
    std::fs::write(&dl_file, b"STAGED-DOWNLOAD").unwrap();

    let plugins_dir = ScratchDir::new("plugin-may-play-plugins");
    let plugin_folder = plugins_dir.join("p1");
    std::fs::create_dir_all(&plugin_folder).unwrap();
    std::fs::write(plugin_folder.join("own.flac"), b"PLUGIN-OWN-FILE").unwrap();
    std::fs::write(
        plugin_folder.join("plugin.toml"),
        "[plugin]\n\
         name = \"p1\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:P1\"\n\
         capabilities = [\"streaming_source\"]\n\
         [[settings]]\n\
         key = \"downloads_dir\"\n\
         label = \"Downloads\"\n",
    )
    .unwrap();

    let launcher = Arc::new(FakeLauncher::new());
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    let host = PluginHost::new(
        plugins_dir.to_path_buf(),
        Arc::clone(&platform.settings),
        launcher.clone(),
        droppedneedle_plugins::wiring::tick_store(platform),
        crate::common::library::library_core(platform, queue),
    );
    host.load_all();
    let data_dir = host.data_dir("p1");
    std::fs::create_dir_all(&data_dir).unwrap();
    let data_file = data_dir.join("cached.flac");
    std::fs::write(&data_file, b"PLUGIN-DATA-FILE").unwrap();
    host.update_settings(
        "p1",
        true,
        HashMap::from([(
            "downloads_dir".to_owned(),
            downloads.to_string_lossy().into_owned(),
        )]),
    )
    .unwrap();

    let roots = SharedResolver::new(RootRegistry::new(
        vec![
            LibraryRoot::new(
                "root-stream",
                alias_music.clone(),
                EffectivePolicy::Automatic,
            ),
            LibraryRoot::new("root-inner", nested.clone(), EffectivePolicy::Automatic),
        ],
        true,
        "rev-overlap",
    ));
    let transcoder = FakeTranscoder::succeeding(vec![b"TRANSCODED-MP3".to_vec()]);
    let transcode_calls = Arc::clone(&transcoder.calls);
    let make_gateway = || {
        Gateway::new(
            LibraryFiles::new(platform.db.clone(), platform.clock.clone(), roots.clone()),
            PluginStreams {
                host: Arc::clone(&host),
                no_redirect: platform.http.public_direct_no_redirect().clone(),
                spool_dir: platform.config.temp_dir.clone(),
            },
            FakeRemote::default(),
            transcoder.clone(),
            platform.settings.live(),
            true,
        )
    };
    let gw = make_gateway();
    let restricted_app = stream_app_as(make_gateway(), "user-1", true);

    let set_answer = |path: &std::path::Path| {
        launcher.runtime("p1").answer(
            methods::RESOLVE_STREAM,
            Ok(serde_json::json!({ "path": path.to_string_lossy() })),
        );
    };
    let restricted_open = |key: &str| StreamOpen {
        restricted: true,
        ..open(AudioSource::Plugin, key)
    };

    // 1) Restricted user + unapproved library file: Refused (wire 404, no HEAD/Range/416/400 leak).
    set_answer(&music.join("unapproved.flac"));
    assert_eq!(
        gw.open_stream(restricted_open("rec-1"), false)
            .await
            .unwrap_err(),
        StreamFault::Refused
    );
    assert_eq!(
        gw.open_stream(restricted_open("rec-1"), true)
            .await
            .unwrap_err(),
        StreamFault::Refused
    );
    for (method, hdrs) in [
        ("GET", &[][..]),
        ("HEAD", &[][..]),
        ("GET", &[("range", "bytes=0-1")][..]),
        ("GET", &[("range", "bytes=9999-")][..]),
    ] {
        let (status, _, _) =
            call_raw(restricted_app.clone(), method, "/stream/plugin/rec-1", hdrs).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {hdrs:?}");
    }
    set_answer(&music.join("unapproved.wma"));
    let (status, _, _) =
        call_raw(restricted_app.clone(), "GET", "/stream/plugin/rec-wma", &[]).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "unapproved .wma must 404 before format validation (no 400 leak)"
    );

    // 2) Restricted user + approved library files (Arm 1 own album, Arm 2 live Jam, Arm 3 playlist).
    set_answer(&music.join("approved.flac"));
    let (status, _, body) =
        call_raw(restricted_app.clone(), "GET", "/stream/plugin/rec-ok", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, approved_bytes);
    let (status, headers, body) =
        call_raw(restricted_app.clone(), "HEAD", "/stream/plugin/rec-ok", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    assert!(stream_header(&headers, "etag").is_some());
    let (status, _, slice) = call_raw(
        restricted_app.clone(),
        "GET",
        "/stream/plugin/rec-ok",
        &[("range", "bytes=2-5")],
    )
    .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(slice, &approved_bytes[2..6]);
    let (status, _, mp3) = call_raw(
        restricted_app.clone(),
        "GET",
        "/stream/plugin/rec-ok?format=mp3",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mp3, b"TRANSCODED-MP3");
    assert_eq!(transcode_calls.lock().unwrap().len(), 1);

    set_answer(&music.join("jam.flac"));
    let media = gw
        .open_stream(restricted_open("rec-jam"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, jam_bytes);

    set_answer(&music.join("playlist.flac"));
    let media = gw
        .open_stream(restricted_open("rec-pl"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, playlist_bytes);

    // 3) Unindexed, excluded, and missing library files fail closed for restricted callers.
    for file_name in ["unindexed.flac", "excluded.flac", "missing.flac"] {
        set_answer(&music.join(file_name));
        assert_eq!(
            gw.open_stream(restricted_open("rec-closed"), false)
                .await
                .unwrap_err(),
            StreamFault::Refused,
            "{file_name} must fail closed"
        );
    }

    // 4) downloads_dir: refused for restricted user, allowed for unrestricted user.
    set_answer(&dl_file);
    assert_eq!(
        gw.open_stream(restricted_open("rec-dl"), false)
            .await
            .unwrap_err(),
        StreamFault::Refused
    );
    let media = gw
        .open_stream(open(AudioSource::Plugin, "rec-dl"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, b"STAGED-DOWNLOAD");

    // 5) plugin_dir (relative path) and data_dir: allowed for restricted users.
    launcher.runtime("p1").answer(
        methods::RESOLVE_STREAM,
        Ok(serde_json::json!({ "path": "own.flac" })),
    );
    let media = gw
        .open_stream(restricted_open("rec-own"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, b"PLUGIN-OWN-FILE");

    set_answer(&data_file);
    let media = gw
        .open_stream(restricted_open("rec-data"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, b"PLUGIN-DATA-FILE");

    // 6) Overlapping library roots + admin-symlinked root + NFD/NFC normalization.
    set_answer(&alias_music.join("nested").join(nfd_name));
    let media = gw
        .open_stream(restricted_open("rec-nfd"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, nfd_bytes);

    // 7) Unrestricted user streaming unapproved library file succeeds.
    set_answer(&music.join("unapproved.flac"));
    let media = gw
        .open_stream(open(AudioSource::Plugin, "rec-unrestricted"), false)
        .await
        .unwrap();
    assert_eq!(file_bytes(media).await, unapproved_bytes);

    // 8) Pinned fd survival: replacing the file after open_stream still serves original bytes.
    set_answer(&data_file);
    let media = gw
        .open_stream(restricted_open("rec-pin"), false)
        .await
        .unwrap();
    std::fs::remove_file(&data_file).unwrap();
    std::fs::write(&data_file, b"SWAPPED-AFTER-OPEN").unwrap();
    assert_eq!(file_bytes(media).await, b"PLUGIN-DATA-FILE");

    // 9) Remote plugin URL to loopback is refused with 0 TCP hits on both GET and HEAD.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        while let Ok((_sock, _)) = listener.accept().await {
            hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    for bad_url in [
        format!("http://{addr}/a.flac"),
        format!("http://localhost:{}/a.flac", addr.port()),
    ] {
        launcher.runtime("p1").answer(
            methods::RESOLVE_STREAM,
            Ok(serde_json::json!({ "url": bad_url })),
        );
        for head_only in [false, true] {
            let err = gw
                .open_stream(open(AudioSource::Plugin, "rec-ssrf"), head_only)
                .await
                .unwrap_err();
            assert_eq!(err, StreamFault::NotFound);
        }
    }
    server.abort();
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 10) Gateway::stream_plugin on PluginStream::Remote with a public-looking
    // hostname that resolves to 127.0.0.1 (simulated DNS rebind) fails closed
    // at `remote_addr()` on HEAD and NEVER retries GET.
    struct FixedAddr(std::net::SocketAddr);
    impl reqwest::dns::Resolve for FixedAddr {
        fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            let addr = self.0;
            Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs) })
        }
    }

    let rebind_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rebind_addr = rebind_listener.local_addr().unwrap();
    let seen_methods = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_methods_bg = Arc::clone(&seen_methods);
    let rebind_server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        while let Ok((mut sock, _)) = rebind_listener.accept().await {
            let seen_methods_bg = Arc::clone(&seen_methods_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let first = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                seen_methods_bg.lock().unwrap().push(first);
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 4\r\n\r\n",
                    )
                    .await;
            });
        }
    });
    let rebind_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(FixedAddr(rebind_addr)))
        .build()
        .unwrap();
    let rebind_gw = Gateway::new(
        LibraryFiles::new(platform.db.clone(), platform.clock.clone(), roots.clone()),
        PluginStreams {
            host: Arc::clone(&host),
            no_redirect: rebind_client,
            spool_dir: platform.config.temp_dir.clone(),
        },
        FakeRemote::default(),
        transcoder.clone(),
        platform.settings.live(),
        true,
    );
    launcher.runtime("p1").answer(
        methods::RESOLVE_STREAM,
        Ok(serde_json::json!({
            "url": format!("http://cdn.example.test:{}/a.flac", rebind_addr.port())
        })),
    );
    let err = rebind_gw
        .open_stream(open(AudioSource::Plugin, "rec-rebind-head"), true)
        .await
        .unwrap_err();
    rebind_server.abort();
    assert_eq!(err, StreamFault::NotFound);
    let recorded = seen_methods.lock().unwrap().clone();
    assert_eq!(
        recorded.len(),
        1,
        "plugin_url_head_or_get must stop after 1 HEAD refusal with 0 GET retries; got {recorded:?}"
    );
    assert!(recorded[0].starts_with("HEAD /a.flac "));
}
