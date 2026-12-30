//! In-repo mock slskd server (axum).
//!
//! The executable record of live-verified slskd 0.25.1 behavior. Shapes mirror the verified JSON
//! (camelCase keys, comma-joined `state` flags, plain-array enqueue
//! returning `{Enqueued, Failed}`, no batch GUID: correlation is by
//! `(username, filename)`). No test touches a live slskd instance; every
//! contract test runs against this on loopback.
//!
//! It also pins verified behaviors as scriptable modes so the tests can assert them:
//!
//! - 429 single-op: one-shot flags make the next search or enqueue answer
//!   429 (slskd permits only one concurrent operation).
//! - Specific-query silence: a search text carrying a 4-digit year answers
//!   with zero peers, the live-verified "a specific query sometimes returns
//!   nothing when a broader one returns thousands" that justifies the query
//!   ladder (v2 `search_album`).
//! - Offline peer: an enqueue for a peer in `set_offline_peers` answers 500
//!   "User <name> appears to be offline", as slskd does (issue #882). slskd
//!   0.26.2 looks the peer up in its controller before `EnqueueAsync`
//!   checks for the duplicate files below.
//! - Duplicate files: an enqueue that names a file twice answers 500, as
//!   slskd 0.25.1 does (issue #677).
//! - Partial rejection: enqueued filenames containing `REJECT-ME` land in
//!   `Failed`, so the accepted-filenames correlation test can fail.
//! - Search limits and delete: each search's `responseLimit` and
//!   `fileLimit` are recorded, and DELETE answers 204, then 404 once the
//!   search is gone, as slskd 0.25.1 and 0.26.2 do.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::scripted::ScriptedStatuses;
use crate::usenet::ServerGuard;

/// API key the mock accepts when strict mode is armed.
pub const MOCK_API_KEY: &str = "slskd-test-key";

/// Enqueued filenames containing this marker land in `Failed`.
pub const REJECT_MARKER: &str = "REJECT-ME";

#[derive(Debug, Clone)]
struct Transfer {
    id: String,
    username: String,
    filename: String,
    size: i64,
    bytes_transferred: i64,
    state: String,
    requested_at: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
}

impl Transfer {
    fn completed(id: String, username: &str, filename: &str, size: i64) -> Self {
        Self {
            id,
            username: username.to_owned(),
            filename: filename.to_owned(),
            size,
            bytes_transferred: size,
            state: "Completed, Succeeded".to_owned(),
            requested_at: None,
            started_at: None,
            ended_at: None,
        }
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "username": self.username,
            "filename": self.filename,
            "size": self.size,
            "bytesTransferred": self.bytes_transferred,
            "bytesRemaining": (self.size - self.bytes_transferred).max(0),
            "percentComplete": 100.0,
            "averageSpeed": 1_000_000.0,
            "state": self.state,
            "direction": "Download",
            "requestedAt": self.requested_at,
            "startedAt": self.started_at,
            "endedAt": self.ended_at,
        })
    }
}

/// Deterministic entry/release gate for holding a mock slskd handler
/// mid-flight. Auto-releases on drop so a failing assertion never deadlocks
/// the mock server task.
#[derive(Debug)]
pub struct SlskdGate {
    entered: Arc<Notify>,
    release: tokio::sync::watch::Sender<bool>,
}

impl SlskdGate {
    fn new() -> (Self, GatePair) {
        let entered = Arc::new(Notify::new());
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        (
            Self {
                entered: Arc::clone(&entered),
                release: release_tx,
            },
            GatePair {
                entered,
                release: release_rx,
            },
        )
    }

    /// Wait until the armed handler has entered the mock endpoint.
    pub async fn wait_entered(&self) {
        self.entered.notified().await;
    }

    /// Release the held mock endpoint to complete its response.
    pub fn release(&self) {
        let _ = self.release.send(true);
    }
}

impl Drop for SlskdGate {
    fn drop(&mut self) {
        let _ = self.release.send(true);
    }
}

#[derive(Debug)]
struct GatePair {
    entered: Arc<Notify>,
    release: tokio::sync::watch::Receiver<bool>,
}

#[derive(Debug, Default)]
struct MockState {
    /// search_id -> canned peer responses.
    searches: HashMap<String, Vec<Value>>,
    /// username -> transfers.
    transfers: HashMap<String, Vec<Transfer>>,
    /// Every search text received, in order.
    search_texts: Vec<String>,
    /// Every `searchTimeout` body value received, in order.
    search_timeouts: Vec<i64>,
    /// Every search's `responseLimit` and `fileLimit`, when it sent them.
    search_limits: Vec<Option<(i64, i64)>>,
    /// Ids of searches deleted, in order.
    deleted_searches: Vec<String>,
    /// `None` preserves the legacy behavior where any non-empty key passes
    /// (v2 mock); `Some` pins the exact key the mock accepts, and any other
    /// non-empty key 401s like a wrong key or a key-CIDR deny (v2 #193).
    expected_api_key: Option<String>,
    /// One-shot 429s for the rate-limit tests.
    fail_next_search: bool,
    fail_next_enqueue: bool,
    /// Concurrent in-flight searches+enqueues right now, and the observed max.
    in_flight: usize,
    max_in_flight: usize,
    /// Peer responses every search answers instead of the canned three.
    scripted_responses: Option<Vec<Value>>,
    responses_by_query: HashMap<String, Vec<Value>>,
    /// Artificial delay (ms) applied inside search/enqueue handlers so the
    /// semaphore test can observe overlap if serialization breaks.
    handler_delay_ms: u64,
    /// Enqueued files wait in the peer's queue instead of finishing.
    queue_enqueued: bool,
    /// Removing a transfer answers 500.
    fail_removals: bool,
    /// Logged out of the Soulseek network: every search finds nothing.
    logged_out: bool,
    /// The server connection's state while slskd refuses searches and
    /// enqueues with its 409, or `None` to take them.
    refusing: Option<String>,
    /// Peers an enqueue finds offline, answered with slskd's 500.
    offline_peers: Vec<String>,
    /// Optional one-shot entry/release gate for the next search handler.
    next_search_gate: Option<GatePair>,
    /// Optional one-shot entry/release gate for the next enqueue handler.
    next_enqueue_gate: Option<GatePair>,
}

#[derive(Debug, Clone)]
struct AppState {
    inner: Arc<Mutex<MockState>>,
}

fn require_api_key(headers: &HeaderMap, state: &AppState) -> Result<(), Box<Response>> {
    let key = headers
        .get("X-API-Key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if key.is_empty() {
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"detail": "X-API-Key header required"})),
            )
                .into_response(),
        ));
    }
    let guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(expected) = &guard.expected_api_key
        && key != *expected
    {
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"detail": "Invalid API key"})),
            )
                .into_response(),
        ));
    }
    Ok(())
}

fn file_entry(
    filename: &str,
    size: i64,
    ext: &str,
    bitrate: Option<i64>,
    bit_depth: Option<i64>,
    sample_rate: Option<i64>,
) -> Value {
    let mut entry = json!({
        "filename": filename,
        "size": size,
        "extension": ext,
        "length": 240.0,
        "code": 1,
        "isLocked": false,
    });
    if let Some(bitrate) = bitrate {
        entry["bitRate"] = json!(bitrate);
    }
    if let Some(depth) = bit_depth {
        entry["bitDepth"] = json!(depth);
    }
    if let Some(rate) = sample_rate {
        entry["sampleRate"] = json!(rate);
    }
    entry
}

/// Three peers: a complete FLAC album, a partial MP3 folder, and a junk
/// folder (v2 mock `_canned_responses`).
fn canned_responses() -> Vec<Value> {
    let alice_files: Vec<Value> = (1..=12)
        .map(|n: u32| {
            file_entry(
                &format!("@@music\\Radiohead - OK Computer (1997)\\{n:02} Track {n}.flac"),
                30_000_000,
                "",   // slskd omits extension for some files
                None, // lossless: bitRate absent
                Some(16),
                Some(44100),
            )
        })
        .collect();
    let bob_files: Vec<Value> = (1..=5)
        .map(|n: u32| {
            file_entry(
                &format!("/home/bob/Random Rips/{n:02} song.mp3"),
                8_000_000,
                "mp3",
                Some(320),
                None,
                None,
            )
        })
        .collect();
    let charlie_files = vec![file_entry(
        "/downloads/Various Artists - Unknown Album/track.mp3",
        7_000_000,
        "mp3",
        Some(128),
        None,
        None,
    )];
    vec![
        json!({
            "username": "alice",
            "hasFreeUploadSlot": true,
            "uploadSpeed": 2_000_000,
            "queueLength": 0,
            "fileCount": alice_files.len(),
            "lockedFileCount": 0,
            "files": alice_files,
            "lockedFiles": [],
            "token": 1,
        }),
        json!({
            "username": "bob",
            "hasFreeUploadSlot": false,
            "uploadSpeed": 500_000,
            "queueLength": 3,
            "fileCount": bob_files.len(),
            "lockedFileCount": 0,
            "files": bob_files,
            "lockedFiles": [],
            "token": 2,
        }),
        json!({
            "username": "charlie",
            "hasFreeUploadSlot": true,
            "uploadSpeed": 100_000,
            "queueLength": 0,
            "fileCount": charlie_files.len(),
            "lockedFileCount": 0,
            "files": charlie_files,
            "lockedFiles": [],
            "token": 3,
        }),
    ]
}

/// Whether a search text carries a 4-digit year (the specific rung of the
/// ladder). The mock answers those with zero peers.
fn carries_year(search_text: &str) -> bool {
    let chars: Vec<char> = search_text.chars().collect();
    chars
        .windows(4)
        .any(|window| window.iter().all(|ch| ch.is_ascii_digit()) && window[0] != '0')
}

async fn application(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let logged_out = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .logged_out;
    // slskd 0.26.2 (Core/State.cs ServerState): the state flags, and
    // `isLoggedIn` worked out from them.
    let server = if logged_out {
        json!({"state": "Connected", "address": "vps.slsknet.org", "isLoggedIn": false})
    } else {
        json!({"state": "Connected, LoggedIn", "address": "vps.slsknet.org", "isLoggedIn": true})
    };
    Json(json!({
        "version": {"current": "0.25.1.0", "latest": "0.25.1.0", "isUpdateAvailable": false},
        "server": server,
        "shares": {"directories": 277},
    }))
    .into_response()
}

async fn options(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    Json(json!({
        "directories": {
            "downloads": "/slskd/downloads",
            "incomplete": "/slskd/incomplete",
        },
    }))
    .into_response()
}

async fn start_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let (delay_ms, gate) = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = &guard.refusing {
            return refused(&format!("perform a search (currently: {state})"));
        }
        if guard.fail_next_search {
            guard.fail_next_search = false;
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"detail": "only one concurrent operation is permitted"})),
            )
                .into_response();
        }
        guard.in_flight += 1;
        guard.max_in_flight = guard.max_in_flight.max(guard.in_flight);
        (guard.handler_delay_ms, guard.next_search_gate.take())
    };
    if let Some(mut gate) = gate {
        gate.entered.notify_one();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            gate.release.wait_for(|done| *done),
        )
        .await;
    } else if delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    }
    let search_text = body
        .get("searchText")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let timeout_ms = body
        .get("searchTimeout")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let search_id = Uuid::new_v4().simple().to_string();
    let (file_count, response_count) = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.in_flight -= 1;
        guard.search_texts.push(search_text.to_owned());
        guard.search_timeouts.push(timeout_ms);
        guard.search_limits.push(
            body.get("responseLimit")
                .and_then(Value::as_i64)
                .zip(body.get("fileLimit").and_then(Value::as_i64)),
        );
        // Specific-query silence: a year-carrying query answers zero peers
        // (v2 `search_album`: a specific query sometimes returns nothing
        // when a broader one returns thousands; verified live).
        let responses = if let Some(responses) = guard.responses_by_query.get(search_text) {
            responses.clone()
        } else if carries_year(search_text) {
            Vec::new()
        } else {
            guard
                .scripted_responses
                .clone()
                .unwrap_or_else(canned_responses)
        };
        let file_count: usize = responses
            .iter()
            .map(|peer| peer["fileCount"].as_u64().unwrap_or(0) as usize)
            .sum();
        let response_count = responses.len();
        guard.searches.insert(search_id.clone(), responses);
        (file_count, response_count)
    };
    Json(json!({
        "id": search_id,
        "searchText": search_text,
        "state": "Completed, Succeeded",
        "isComplete": true,
        "fileCount": file_count,
        "responseCount": response_count,
        "lockedFileCount": 0,
        "token": 12345,
    }))
    .into_response()
}

/// slskd drops a search; one it no longer holds answers 404.
async fn delete_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(search_id): Path<String>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let mut guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.searches.remove(&search_id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    guard.deleted_searches.push(search_id);
    StatusCode::NO_CONTENT.into_response()
}

async fn search_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(search_id): Path<String>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.searches.get(&search_id) {
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "search not found"})),
        )
            .into_response(),
        Some(responses) => Json(json!({
            "id": search_id,
            "state": "Completed, Succeeded",
            "isComplete": true,
            "responseCount": responses.len(),
        }))
        .into_response(),
    }
}

async fn search_responses(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(search_id): Path<String>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.searches.get(&search_id) {
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "search not found"})),
        )
            .into_response(),
        Some(_) if guard.logged_out => Json(json!([])).into_response(),
        Some(responses) => Json(responses.clone()).into_response(),
    }
}

/// slskd's 409 while its Soulseek server connection is not connected and
/// logged in. The search text is the one a live slskd answered (#533); the
/// enqueue text follows the same pattern and was not captured.
fn refused(what: &str) -> Response {
    (
        StatusCode::CONFLICT,
        format!("The server connection must be connected and logged in to {what}"),
    )
        .into_response()
}

/// Plain array body `[{filename, size}]` -> 201 `{Enqueued, Failed}` (v2).
async fn enqueue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(files): Json<Vec<Value>>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let (delay_ms, gate) = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = &guard.refusing {
            return refused(&format!("download files (currently: {state})"));
        }
        if guard.fail_next_enqueue {
            guard.fail_next_enqueue = false;
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"detail": "only one concurrent operation is permitted"})),
            )
                .into_response();
        }
        if guard.offline_peers.contains(&username) {
            // slskd's own answer: 500 with the exception's text (#882). Its
            // controller looks the peer up before the duplicate check below.
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("User {username} appears to be offline"),
            )
                .into_response();
        }
        // slskd refuses a request that names a file twice, with this text
        // (0.25.1, issue #677). 0.25.1 and 0.26.2 compare name and size,
        // slskd's main branch the name alone, which this follows.
        let mut names = std::collections::HashSet::new();
        if !files
            .iter()
            .filter_map(|entry| entry.get("filename").and_then(Value::as_str))
            .all(|name| names.insert(name))
        {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Two or more files in request are duplicated (Parameter 'files')",
            )
                .into_response();
        }
        guard.in_flight += 1;
        guard.max_in_flight = guard.max_in_flight.max(guard.in_flight);
        (guard.handler_delay_ms, guard.next_enqueue_gate.take())
    };
    if let Some(mut gate) = gate {
        gate.entered.notify_one();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            gate.release.wait_for(|done| *done),
        )
        .await;
    } else if delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    }
    let mut enqueued = Vec::new();
    let mut failed = Vec::new();
    {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.in_flight -= 1;
        let queue_enqueued = guard.queue_enqueued;
        let bucket = guard.transfers.entry(username.clone()).or_default();
        for entry in &files {
            let filename = entry
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let size = entry.get("size").and_then(Value::as_i64).unwrap_or(0);
            if filename.contains(REJECT_MARKER) {
                failed.push(json!({"filename": filename, "size": size}));
                continue;
            }
            let mut transfer = Transfer::completed(
                Uuid::new_v4().simple().to_string(),
                &username,
                filename,
                size,
            );
            if queue_enqueued {
                transfer.bytes_transferred = 0;
                transfer.state = "Queued, Remotely".to_owned();
            }
            bucket.push(transfer);
            enqueued.push(json!({"filename": filename, "size": size}));
        }
    }
    (
        StatusCode::CREATED,
        Json(json!({"Enqueued": enqueued, "Failed": failed})),
    )
        .into_response()
}

/// Per-user transfers grouped as directories -> files (slskd shape, v2).
async fn user_transfers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Unknown users 404 like a missing bucket would; known-but-empty
    // buckets answer the empty grouped shape.
    if !guard.transfers.contains_key(&username) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "user not found"})),
        )
            .into_response();
    }
    let files = guard.transfers.get(&username).cloned().unwrap_or_default();
    let mut directories: HashMap<String, Vec<Value>> = HashMap::new();
    for transfer in &files {
        let parent = transfer
            .filename
            .replace('\\', "/")
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_owned())
            .unwrap_or_default();
        directories.entry(parent).or_default().push(transfer.json());
    }
    let mut grouped: Vec<Value> = directories
        .into_iter()
        .map(|(directory, items)| {
            json!({"directory": directory, "fileCount": items.len(), "files": items})
        })
        .collect();
    grouped.sort_by(|left, right| left["directory"].as_str().cmp(&right["directory"].as_str()));
    Json(json!({"username": username, "directories": grouped})).into_response()
}

async fn all_transfers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let blocks: Vec<Value> = guard
        .transfers
        .iter()
        .map(|(username, files)| {
            json!({
                "username": username,
                "directories": [{
                    "directory": "",
                    "fileCount": files.len(),
                    "files": files.iter().map(Transfer::json).collect::<Vec<_>>(),
                }],
            })
        })
        .collect();
    Json(blocks).into_response()
}

async fn remove_transfer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((username, transfer_id)): Path<(String, String)>,
    Query(_query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(rejection) = require_api_key(&headers, &state) {
        return *rejection;
    }
    let mut guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.fail_removals {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": "removal refused"})),
        )
            .into_response();
    }
    let before = guard.transfers.get(&username).map(Vec::len).unwrap_or(0);
    if let Some(bucket) = guard.transfers.get_mut(&username) {
        bucket.retain(|transfer| transfer.id != transfer_id);
    }
    let after = guard.transfers.get(&username).map(Vec::len).unwrap_or(0);
    if before == after {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "transfer not found"})),
        )
            .into_response();
    }
    Json(json!({"removed": transfer_id})).into_response()
}

/// The keyless `GET /api/v0/session/enabled`: whether sign-in is on.
async fn session_enabled() -> Json<bool> {
    Json(true)
}

/// The web UI's page, which needs no key.
async fn web_root() -> axum::response::Html<&'static str> {
    axum::response::Html("<!doctype html><html><head><title>slskd</title></head></html>")
}

fn router(state: AppState) -> axum::Router {
    axum::Router::new()
        .route("/", get(web_root))
        .route("/api/v0/session/enabled", get(session_enabled))
        .route("/api/v0/application", get(application))
        .route("/api/v0/options", get(options))
        .route("/api/v0/searches", post(start_search))
        .route(
            "/api/v0/searches/{id}",
            get(search_state).delete(delete_search),
        )
        .route("/api/v0/searches/{id}/responses", get(search_responses))
        .route("/api/v0/transfers/downloads", get(all_transfers))
        .route(
            "/api/v0/transfers/downloads/{username}",
            post(enqueue).get(user_transfers),
        )
        .route(
            "/api/v0/transfers/downloads/{username}/{id}",
            delete(remove_transfer),
        )
        .with_state(state)
}

/// A running mock slskd server on loopback, with scriptable fault modes.
/// Dropping it stops the server.
pub struct MockSlskd {
    state: AppState,
    statuses: ScriptedStatuses,
    addr: SocketAddr,
    _guard: ServerGuard,
}

impl MockSlskd {
    /// Serve the mock on an ephemeral loopback port. No live contact ever.
    pub async fn start() -> Result<Self, String> {
        Self::start_at(SocketAddr::from(([127, 0, 0, 1], 0))).await
    }

    /// Serve the mock on the given address.
    pub async fn start_at(addr: SocketAddr) -> Result<Self, String> {
        let state = AppState {
            inner: Arc::new(Mutex::new(MockState::default())),
        };
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|error| format!("mock binds {addr}: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("mock has an address: {error}"))?;
        let statuses = ScriptedStatuses::default();
        let app = statuses.layer(router(state.clone()));
        let guard = ServerGuard::new(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        Ok(Self {
            state,
            statuses,
            addr,
            _guard: guard,
        })
    }

    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Pin the key the mock accepts; `None` restores accept-any-non-empty
    /// (v2 `set_expected_api_key`).
    pub fn set_expected_api_key(&self, key: Option<&str>) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .expected_api_key = key.map(str::to_owned);
    }

    /// Answer every search with these peer responses (slskd's
    /// `/searches/{id}/responses` shape) instead of the canned three.
    pub fn script_responses(&self, responses: Vec<Value>) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .scripted_responses = Some(responses);
    }

    /// Answer one exact query with the given peers.
    pub fn script_query(&self, text: &str, responses: Vec<Value>) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .responses_by_query
            .insert(text.to_owned(), responses);
    }

    /// Error statuses the next requests answer with, and the request count.
    #[must_use]
    pub fn statuses(&self) -> &ScriptedStatuses {
        &self.statuses
    }

    /// Log slskd out of the Soulseek network, or back in: logged out, it
    /// still answers, and every search finds nothing.
    pub fn log_out(&self, logged_out: bool) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .logged_out = logged_out;
    }

    /// Refuse searches and enqueues with slskd's 409 while the server
    /// connection is in `state` (such as `Disconnected`), or take them
    /// again with `None`. `/application` is left as it is: slskd can still
    /// say it is logged in while it drops the connection.
    pub fn refuse_while(&self, state: Option<&str>) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .refusing = state.map(str::to_owned);
    }

    /// The next search answers 429 once (slskd single-op limit).
    pub fn fail_next_search(&self) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_next_search = true;
    }

    /// The next enqueue answers 429 once (slskd single-op limit).
    pub fn fail_next_enqueue(&self) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_next_enqueue = true;
    }

    /// Leave every later enqueued file waiting in its peer's queue, with
    /// no bytes moved, instead of finishing it at once.
    pub fn queue_enqueued(&self, queued: bool) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .queue_enqueued = queued;
    }

    /// Make every later transfer removal fail (or succeed again).
    pub fn fail_removals(&self, fail: bool) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .fail_removals = fail;
    }

    /// Delay (ms) inside search/enqueue handlers for the semaphore test.
    pub fn set_handler_delay_ms(&self, delay_ms: u64) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .handler_delay_ms = delay_ms;
    }

    /// Hold the next `POST /api/v0/searches` handler mid-flight until the
    /// returned [`SlskdGate`] is released (or dropped).
    #[must_use]
    pub fn hold_next_search(&self) -> SlskdGate {
        let (gate, pair) = SlskdGate::new();
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_search_gate = Some(pair);
        gate
    }

    /// Hold the next `POST /api/v0/transfers/downloads/{username}` handler
    /// mid-flight until the returned [`SlskdGate`] is released (or dropped).
    #[must_use]
    pub fn hold_next_enqueue(&self) -> SlskdGate {
        let (gate, pair) = SlskdGate::new();
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_enqueue_gate = Some(pair);
        gate
    }

    /// Highest concurrent in-flight searches+enqueues observed so far.
    #[must_use]
    pub fn max_in_flight(&self) -> usize {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .max_in_flight
    }

    /// Every search text received, in order.
    #[must_use]
    pub fn search_texts(&self) -> Vec<String> {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .search_texts
            .clone()
    }

    /// Every `searchTimeout` body value received, in order.
    #[must_use]
    pub fn search_timeouts(&self) -> Vec<i64> {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .search_timeouts
            .clone()
    }

    /// Every search's `responseLimit` and `fileLimit`, in order, `None` for
    /// one that sent neither.
    #[must_use]
    pub fn search_limits(&self) -> Vec<Option<(i64, i64)>> {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .search_limits
            .clone()
    }

    /// How many searches were deleted.
    #[must_use]
    pub fn deleted_searches(&self) -> usize {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .deleted_searches
            .len()
    }

    /// Inject a transfer record directly (for status-aggregation tests).
    pub fn inject_transfer(
        &self,
        username: &str,
        filename: &str,
        size: i64,
        state: &str,
        requested_at: Option<&str>,
        started_at: Option<&str>,
    ) {
        self.inject_transfer_progress(
            username,
            filename,
            size,
            size,
            state,
            requested_at,
            started_at,
        );
    }

    /// Inject a transfer record with explicit moved bytes (for the
    /// truncated-stub test, v2 #122).
    #[allow(clippy::too_many_arguments)]
    pub fn inject_transfer_progress(
        &self,
        username: &str,
        filename: &str,
        size: i64,
        bytes_transferred: i64,
        state: &str,
        requested_at: Option<&str>,
        started_at: Option<&str>,
    ) {
        self.inject_transfer_ended(
            username,
            filename,
            size,
            bytes_transferred,
            state,
            requested_at,
            started_at,
            None,
        );
    }

    /// Inject a transfer record with an explicit `endedAt` timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn inject_transfer_ended(
        &self,
        username: &str,
        filename: &str,
        size: i64,
        bytes_transferred: i64,
        state: &str,
        requested_at: Option<&str>,
        started_at: Option<&str>,
        ended_at: Option<&str>,
    ) {
        let mut guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut transfer = Transfer::completed(
            Uuid::new_v4().simple().to_string(),
            username,
            filename,
            size,
        );
        transfer.bytes_transferred = bytes_transferred;
        transfer.state = state.to_owned();
        transfer.requested_at = requested_at.map(str::to_owned);
        transfer.started_at = started_at.map(str::to_owned);
        transfer.ended_at = ended_at.map(str::to_owned);
        guard
            .transfers
            .entry(username.to_owned())
            .or_default()
            .push(transfer);
    }

    /// Answer enqueues for these peers as slskd does for an offline one.
    pub fn set_offline_peers(&self, peers: &[&str]) {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .offline_peers = peers.iter().map(|peer| (*peer).to_owned()).collect();
    }

    /// Clear in-memory state between tests (v2 `reset_state`).
    pub fn reset(&self) {
        let mut guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.searches.clear();
        guard.responses_by_query.clear();
        guard.transfers.clear();
        guard.search_texts.clear();
        guard.search_timeouts.clear();
        guard.search_limits.clear();
        guard.deleted_searches.clear();
        guard.expected_api_key = None;
        guard.fail_next_search = false;
        guard.fail_next_enqueue = false;
        guard.in_flight = 0;
        guard.max_in_flight = 0;
        guard.handler_delay_ms = 0;
        guard.queue_enqueued = false;
        guard.fail_removals = false;
        guard.logged_out = false;
        guard.refusing = None;
        guard.offline_peers.clear();
        guard.next_search_gate = None;
        guard.next_enqueue_gate = None;
        self.statuses.reset();
    }
}
