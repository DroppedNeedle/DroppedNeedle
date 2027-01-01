//! Request intake over the durable ledger: the approval gate, co-requesters,
//! quotas, the wanted and approval queues, and restart survival.
//!
//! Each test mounts the requests routes, signed in through the test sign-in
//! layer, over a scratch database. Asks dispatch into the real download
//! journal on the same database; a test settles a task the way the worker
//! would.

use crate::common::Probe;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use droppedneedle_acquire::requests::mix::{
    MixGrantHooks, MixSources, PersonalMixBuilder, SkipReason,
};
use droppedneedle_catalog::collections::db::CollectionsDb;
use droppedneedle_catalog::collections::store::playlists::PlaylistStore;
use droppedneedle_kernel::events::EventHub;
use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;
use droppedneedle_kernel::runtime_config::{ConfigStore, Live};
use droppedneedle_media::playback::listening::{ListeningStore, PrefsPatch};
use droppedneedle_media::playback::listening_routes::MixGrants as _;
use droppedneedle_media::playback::models::MixGrantState;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::listenbrainz::playlists::{
    PlaylistPage, RecommendationPlaylist, RecommendationTrack, RecommendedRecording, UserPlaylist,
};
use droppedneedle_providers::listenbrainz::{ListenBrainzCredentials, SimilarArtist, TopRecording};
use futures_util::future::BoxFuture;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::dispatch::DownloadDispatch;
use droppedneedle_acquire::downloads::state::{AttemptState, TaskStatus};
use droppedneedle_acquire::downloads::{PlannedAlbum, ReplaceVersion};
use droppedneedle_acquire::follows::ImportArtist;
use droppedneedle_acquire::requests::{
    self, MixRoutes, RequestsState,
    ledger::{WantedWatch, WatchKind, WatchOutcome, WatchState},
    models::RequestKind,
    quota::{QuotaLedger, QuotaPolicy},
    service::RequestsService,
    state::AcquireReadiness,
};
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::auth::{test_principal, with_test_principal};

/// A signed-in caller: user id, role and display name.
type Who = (&'static str, Role, &'static str);

const ADA: Who = ("u-ada", Role::User, "Ada");
const BOB: Who = ("u-bob", Role::User, "Bob");
const TRUSTED: Who = ("u-tris", Role::Trusted, "Tris");
const ADMIN: Who = ("u-root", Role::Admin, "Root");

const MBID_A: &str = "11111111-1111-4111-8111-111111111111";
const MBID_B: &str = "22222222-2222-4222-8222-222222222222";
const MBID_C: &str = "33333333-3333-4333-8333-333333333333";
const ARTIST: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

/// The requests state of a production acquire bundle on a scratch
/// database, with Soulseek on and no quota. Returns the state, the database (to seed users
/// and rows) and the dispatch (to read and settle its tasks).
pub(crate) async fn requests_state() -> (RequestsState, AcquireDb, Arc<DownloadDispatch>) {
    let db = AcquireDb::scratch().expect("scratch db");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    // A download source is on, so asks start at once.
    crate::common::acquire::save_slskd(&platform.settings, "http://127.0.0.1:9");
    let (library, _) = crate::common::library::library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        crate::common::auth::AuthRig::on(&platform).deps,
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    let quota = Arc::new(QuotaLedger::unlimited(acquire.db.clone()).expect("quota ledger"));
    let state = RequestsState {
        quota,
        ..acquire.requests.clone()
    };
    (state, db, acquire.dispatch)
}

/// State over a scratch database with every test user present.
async fn setup() -> (RequestsState, AcquireDb, Downloads) {
    let (state, db, dispatch) = requests_state().await;
    for (id, name, role) in [
        ("u-ada", "Ada", "user"),
        ("u-bob", "Bob", "user"),
        ("u-tris", "Tris", "trusted"),
        ("u-root", "Root", "admin"),
    ] {
        db.add_user(id, name, role).await.expect("user row");
    }
    let downloads = Downloads {
        dispatch,
        taken: Mutex::new(0),
        cancels: Mutex::new(HashSet::new()),
    };
    (state, db, downloads)
}

/// One task the dispatch wrote, with what its plan asks for.
struct Dispatched {
    id: String,
    user_id: String,
    release_mbid: Option<String>,
    wanted: Vec<(u32, u32)>,
    planned_album: Option<PlannedAlbum>,
}

/// The download journal behind a state, read the way the worker reads it.
struct Downloads {
    dispatch: Arc<DownloadDispatch>,
    /// Tasks already handed out by `take_calls`.
    taken: Mutex<usize>,
    /// Cancelled tasks already handed out by `take_cancels`.
    cancels: Mutex<HashSet<String>>,
}

impl Downloads {
    /// Every task id, oldest first.
    fn ids(&self) -> Vec<String> {
        self.dispatch.journal().db().db().column(
            "SELECT id FROM download_tasks ORDER BY created_at, rowid",
            [],
        )
    }

    /// The `n`th task dispatched (1-based).
    fn task(&self, n: usize) -> String {
        self.ids()[n - 1].clone()
    }

    /// The tasks dispatched since the last call, oldest first.
    async fn take_calls(&self) -> Vec<Dispatched> {
        let ids = self.ids();
        let from = std::mem::replace(&mut *self.taken.lock().unwrap(), ids.len());
        let mut out = Vec::new();
        for id in &ids[from..] {
            let row = self
                .dispatch
                .journal()
                .read_task(id)
                .await
                .expect("task reads")
                .expect("task row");
            let plan_task = id.clone();
            let plan = self
                .dispatch
                .journal()
                .read("test.plan", move |store| store.task_plan(&plan_task))
                .await
                .expect("plan reads");
            out.push(Dispatched {
                id: row.id,
                user_id: row.user_id,
                release_mbid: plan.release_mbid,
                wanted: plan
                    .album_wanted
                    .iter()
                    .map(|position| (position.disc, position.track))
                    .collect(),
                planned_album: plan.planned_album,
            });
        }
        out
    }

    /// The tasks cancelled since the last call.
    fn take_cancels(&self) -> Vec<String> {
        let cancelled: Vec<String> = self.dispatch.journal().db().db().column(
            "SELECT id FROM download_tasks WHERE status = 'cancelled' \
             ORDER BY updated_at, rowid",
            [],
        );
        let mut seen = self.cancels.lock().unwrap();
        cancelled
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect()
    }

    /// Settle one task as the worker would.
    async fn settle(&self, task_id: &str, status: TaskStatus) {
        let task_id = task_id.to_owned();
        self.dispatch
            .journal()
            .run("test.settle", move |store| {
                store.transition_task(&task_id, status, 1_700_000_000.0, None)
            })
            .await
            .expect("task settles");
    }

    /// The task landed and imported.
    async fn land(&self, task_id: &str) {
        self.settle(task_id, TaskStatus::Completed).await;
    }

    /// The task failed.
    async fn fail(&self, task_id: &str) {
        self.settle(task_id, TaskStatus::Failed).await;
    }
}

/// The download policy beside `db`, saved as `policy`.
fn saved_policy(db: &AcquireDb, policy: DownloadPolicy) -> Live<DownloadPolicy> {
    let dir = db.path().parent().expect("scratch dir").join("settings");
    let store = droppedneedle_acquire::test_support::scratch_settings(&dir).expect("settings open");
    store.save_blocking(policy).expect("policy saves");
    store.live()
}

/// A fresh state over the same database and `state`'s ports: what a
/// restart sees.
fn rebuilt(
    state: &RequestsState,
    db: &AcquireDb,
    quota: QuotaPolicy,
    downloads: &Downloads,
) -> RequestsState {
    let policy = saved_policy(
        db,
        DownloadPolicy {
            default_request_quota_count: i64::from(quota.request_count),
            default_request_quota_days: i64::from(quota.request_days),
            default_storage_quota_gb: i64::try_from(quota.storage_gb_per_user).expect("fits"),
            max_library_size_gb: i64::try_from(quota.max_library_gb).expect("fits"),
            ..DownloadPolicy::default()
        },
    );
    RequestsState {
        quota: Arc::new(QuotaLedger::new(policy, db.clone())),
        dispatch: downloads.dispatch.clone(),
        ..state.clone()
    }
}

/// Every requests route plus the follows' auto-download approval routes.
fn router(state: &RequestsState) -> Router {
    let follows = droppedneedle_acquire::follows::routes()
        .with_state(state.follows.clone())
        .into_router();
    requests::routes()
        .with_state(state.clone())
        .into_router()
        .merge(follows)
}

async fn call(
    state: &RequestsState,
    method: Method,
    uri: &str,
    identity: Option<Who>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_on(router(state), method, uri, identity, body).await
}

/// [`call`] on the Weekly Mix routes over `mix`.
async fn call_mix(
    mix: &MixRoutes,
    method: Method,
    uri: &str,
    identity: Option<Who>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let app = requests::mix_routes().with_state(mix.clone()).into_router();
    call_on(app, method, uri, identity, body).await
}

async fn call_on(
    mut app: Router,
    method: Method,
    uri: &str,
    identity: Option<Who>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    if let Some((user_id, role, name)) = identity {
        let principal = test_principal(user_id, role, "sess-test", SessionKind::Standard)
            .with_username_display(name);
        app = with_test_principal(app, principal);
    }
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Follow `artist` as `who` and ask for its auto-download.
async fn ask_auto_download(state: &RequestsState, who: Who, artist: &str) {
    let follow = format!("/api/v3/artists/{artist}/follow");
    let body = json!({"followed": true, "artist_name": "Artist"});
    assert_eq!(
        call(state, Method::PUT, &follow, Some(who), Some(body))
            .await
            .0,
        StatusCode::OK
    );
    let toggle = format!("/api/v3/artists/{artist}/auto-download");
    let enable = json!({"enabled": true});
    let (status, body) = call(state, Method::PUT, &toggle, Some(who), Some(enable)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["auto_download_state"], "pending");
}

async fn ask(state: &RequestsState, who: Who, mbid: &str) -> (StatusCode, Value) {
    call(
        state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(who),
        Some(json!({"musicbrainz_id": mbid, "artist": "Artist", "album": "Album"})),
    )
    .await
}

fn keys(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["musicbrainz_id"].as_str().unwrap().to_owned())
        .collect()
}

fn watch(key: &str, user: &str) -> WantedWatch {
    WantedWatch {
        key: key.to_owned(),
        user_id: user.to_owned(),
        user_name: None,
        artist_name: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        artist_mbid: None,
        year: None,
        cover_url: None,
        kind: WatchKind::Missing,
        state: WatchState::Watching,
        created_at: 1_700_000_000,
        first_release_date: None,
        check_count: 0,
        quiet_streak: 0,
        next_check_at: 1_700_000_000,
        new_candidate_count: 2,
        last_outcome: None,
    }
}

// A pending approval, a live dispatched row with a co-requester, an
// auto-download approval and a wanted watch all survive a rebuild over the
// same database.
#[tokio::test]
async fn requests_and_approvals_survive_a_rebuild() {
    let (state, db, dispatch) = setup().await;
    assert_eq!(
        ask(&state, ADA, MBID_A).await.1["status"],
        "awaiting_approval"
    );
    assert_eq!(ask(&state, TRUSTED, MBID_B).await.1["status"], "pending");
    assert_eq!(ask(&state, BOB, MBID_B).await.0, StatusCode::ACCEPTED);
    ask_auto_download(&state, ADA, ARTIST).await;
    state.wanted.enrol(watch(MBID_C, "u-ada")).await.unwrap();

    let after = rebuilt(&state, &db, QuotaPolicy::default(), &dispatch);
    let (_, approvals) = call(
        &after,
        Method::GET,
        "/api/v3/requests/approvals",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(keys(&approvals), vec![MBID_A.to_owned()]);
    let (_, bobs) = call(
        &after,
        Method::GET,
        "/api/v3/requests/active",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(keys(&bobs), vec![MBID_B.to_owned()]);
    assert_eq!(bobs["items"][0]["requester_count"], 1);
    let (_, count) = call(
        &after,
        Method::GET,
        "/api/v3/requests/approvals/count",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(count["count"], 2, "one album ask plus one follow approval");
    let (_, wanted) = call(
        &after,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(keys(&wanted), vec![MBID_C.to_owned()]);
}

// One task per album however it is asked for, owned by the requester: an
// approval (a second one dispatches nothing), a duplicate ask (a listener)
// and a batch (raw and live duplicates skipped).
#[tokio::test]
async fn an_album_dispatches_once_however_it_is_asked() {
    // A user's ask, an admin's approval, dispatch and landing: imported.
    let case = "approval";
    let (state, _db, dispatch) = setup().await;
    ask(&state, ADA, MBID_A).await;
    assert!(dispatch.take_calls().await.is_empty(), "{case}");
    let uri = format!("/api/v3/requests/approvals/{MBID_A}/approve");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{case}");
    assert_eq!(
        calls[0].user_id, "u-ada",
        "{case}: the owner, never the approver"
    );
    // A second approval loses the claim instead of dispatching again.
    let (_, again) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(again["success"], false, "{case}");
    assert!(dispatch.take_calls().await.is_empty(), "{case}");

    dispatch.land(&calls[0].id).await;
    let (_, active) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(ADA),
        None,
    )
    .await;
    assert!(keys(&active).is_empty(), "{case}");
    let (_, history) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(history["items"][0]["status"], "imported", "{case}");
    assert_eq!(history["items"][0]["reviewed_by_name"], "Root", "{case}");

    // A duplicate ask attaches as a listener: one dispatch, one row.
    let case = "duplicate ask";
    let (state, _db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    let (status, body) = ask(&state, BOB, MBID_A).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{case}");
    assert_eq!(body["message"], "Request already in progress", "{case}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{case}");
    let (_, all) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(all["count"], 1, "{case}");
    assert_eq!(all["items"][0]["task_id"], calls[0].id.as_str(), "{case}");

    // The listener reads the download's own state on the shared row, though
    // the task is the owner's and not in the listener's own task list.
    let active = "/api/v3/requests/active";
    let (_, bobs) = call(&state, Method::GET, active, Some(BOB), None).await;
    assert_eq!(
        bobs["items"][0]["task_state"], "searching",
        "{case}: {bobs}"
    );
    dispatch.settle(&calls[0].id, TaskStatus::Downloading).await;
    let (_, bobs) = call(&state, Method::GET, active, Some(BOB), None).await;
    assert_eq!(
        bobs["items"][0]["task_state"], "downloading",
        "{case}: {bobs}"
    );

    // A batch skips raw and live duplicates and dispatches the new rows.
    let case = "batch";
    let (state, _db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    dispatch.take_calls().await;
    let item = |mbid: &str| json!({"musicbrainz_id": mbid, "artist_name": "A", "album_title": "B"});
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/batches",
        Some(TRUSTED),
        Some(json!({"items": [item(MBID_A), item(MBID_B), item(MBID_B), item(MBID_C)]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{case}: {body}");
    assert_eq!(body["requested"], 2, "{case}");
    assert_eq!(body["skipped"], 2, "{case}");
    assert_eq!(dispatch.take_calls().await.len(), 2, "{case}");
}

/// What `who` holds of album `album`: their row's state, if any.
fn holding(db: &AcquireDb, who: Who, album: &str) -> Option<String> {
    db.db()
        .column::<String>(
            "SELECT state FROM library_user_albums WHERE user_id = ?1 AND local_album_id = ?2",
            [who.0, album],
        )
        .pop()
}

/// Album "al1" accepted on group `MBID_A`, release "rel-1", its two files
/// placed on the first two of `tracks` tracks of the edition on file.
async fn place_al1_on_its_edition(db: &AcquireDb, tracks: u32) {
    db.write("test.al1_edition", |tx| {
        tx.execute_batch(&format!(
            "DELETE FROM library_album_match_state;
             DELETE FROM local_track_external_identities;
             DELETE FROM local_album_external_identities;
             INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
               release_mbid, decision_source, selected_at) \
               VALUES ('al1', '{MBID_A}', 'rel-1', 'automatic', 0);
             INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
               release_mbid, release_track_mbid, decision_source, selected_at) \
               VALUES ('t1', '{MBID_B}', 'rel-1', 'rel-1-1', 'automatic', 0), \
               ('t3', '{MBID_C}', 'rel-1', 'rel-1-2', 'automatic', 0);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let release = droppedneedle_library::matching::model::Release {
        id: "rel-1".into(),
        release_group_id: MBID_A.into(),
        title: "T".into(),
        tracks: (1..=tracks)
            .map(
                |position| droppedneedle_library::matching::model::ReleaseTrack {
                    id: format!("rel-1-{position}"),
                    recording_id: format!("rec-{position}"),
                    title: format!("Song {position}"),
                    disc: 1,
                    position,
                    absolute_position: position,
                    ..Default::default()
                },
            )
            .collect(),
        ..Default::default()
    };
    droppedneedle_library::identify::sqlite::SqliteIdentifyStore::new(
        db.db().clone(),
        Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1)),
    )
    .save_release(&release, droppedneedle_kernel::db::Lane::Foreground)
    .expect("edition on file");
}

/// [`call`] as Ada with her own library, whose adds wait for an admin.
async fn call_restricted(
    state: &RequestsState,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let principal = test_principal(ADA.0, ADA.1, "sess-test", SessionKind::Standard)
        .with_username_display(ADA.2)
        .with_library(droppedneedle_auth::LibrarySetting::from_stored(
            droppedneedle_auth::LibraryMode::Own,
            true,
        ));
    call_on(
        with_test_principal(router(state), principal),
        method,
        uri,
        None,
        body,
    )
    .await
}

// The held door: an ask for what the server holds joins the asker's
// library and downloads nothing, before any quota. A song held on proof is
// held; a guessed match holds nothing. An album is held only on a copy
// proven complete: one short of its edition, or one nothing can be proven
// about, is asked for and downloads. A person's Add adds what is here,
// asking for the rest of a short copy; whose adds wait gets an ask, which
// an admin decides on their "Add from the server" card.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn asks_for_what_the_server_holds_join_the_library() {
    let (base, db, dispatch) = setup().await;
    let state = rebuilt(
        &base,
        &db,
        QuotaPolicy {
            request_count: 1,
            ..QuotaPolicy::default()
        },
        &dispatch,
    );
    seed_edition_album(&db).await;
    db.write("test.seed_recording", |tx| {
        tx.execute(
            "UPDATE local_tracks SET embedded_recording_mbid = ?1 WHERE id = 't1'",
            [MBID_B.to_uppercase()],
        )?;
        tx.execute_batch(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
               release_mbid, decision_source, selected_at)
               VALUES ('al1', '{MBID_A}', '{MBID_A}', 'automatic', 0);
             INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
               updated_at) VALUES ('al1', 'unconfirmed', 'LOW_CONFIDENCE', 0);
             INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
               decision_source, selected_at) VALUES ('t3', '{MBID_C}', 'automatic', 0);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();

    let guessed = json!({"recording_mbid": MBID_C, "artist_name": "A", "track_title": "T"});
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/tracks",
        Some(TRUSTED),
        Some(guessed),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "a guess holds nothing: {body}"
    );
    assert_eq!(dispatch.take_calls().await.len(), 1);

    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/tracks",
        Some(TRUSTED),
        Some(json!({"recording_mbid": MBID_B, "artist_name": "A", "track_title": "T"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "imported");
    assert_eq!(body["place"], "yours");
    assert!(
        state
            .store
            .get(RequestKind::Track, MBID_B)
            .await
            .unwrap()
            .is_none()
    );
    assert!(dispatch.take_calls().await.is_empty());
    assert_eq!(holding(&db, TRUSTED, "al1").as_deref(), Some("added"));

    // Ada spends her one request; a copy proven complete still joins her
    // library, as one ask and in a batch, with no row and no download.
    assert_eq!(ask(&state, ADA, MBID_C).await.0, StatusCode::ACCEPTED);
    assert_eq!(
        ask(&state, ADA, MBID_B).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    place_al1_on_its_edition(&db, 2).await;
    let (status, body) = ask(&state, ADA, MBID_A).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        (body["status"].as_str(), body["place"].as_str()),
        (Some("imported"), Some("yours"))
    );
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/batches",
        Some(BOB),
        Some(
            json!({"items": [{"musicbrainz_id": MBID_A, "artist_name": "A", "album_title": "T"}]}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        (body["status"].as_str(), body["added"].as_u64()),
        (Some("added"), Some(1))
    );
    assert!(
        state
            .store
            .get(RequestKind::Album, MBID_A)
            .await
            .unwrap()
            .is_none()
    );
    assert!(dispatch.take_calls().await.is_empty());
    assert_eq!(holding(&db, BOB, "al1").as_deref(), Some("added"));

    // A copy short of its edition is asked for and downloads the rest.
    place_al1_on_its_edition(&db, 3).await;
    let (status, body) = ask(&state, TRUSTED, MBID_A).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["place"], Value::Null);
    assert_eq!(dispatch.take_calls().await.len(), 1);

    // Ada's adds wait now. She takes the album out; her Add of it, short of
    // its edition, files only the ask for the album, and an album nothing
    // proves anything of waits on her card.
    db.write("test.restrict_ada", |tx| {
        tx.execute_batch(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
             WHERE id = 'u-ada';
             UPDATE local_albums SET album_artist_name = 'A' WHERE id = 'al1';
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_id, grouping_source, created_at, updated_at) \
               VALUES ('al2', 'r1', 'g2', 'Two', 'two', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
               album_title, album_title_folded, file_format, ingest_source, imported_at, \
               membership_source) VALUES ('t9', 'al2', 'r1', '/m/9.flac', '9.flac', 'h9', 1, \
               0, 's', 'N', 'n', 'Two', 'two', 'flac', 'scan', 0, 'automatic');",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let adds = "/api/v3/me/library/albums";
    let (status, _) = call_restricted(
        &state,
        Method::DELETE,
        adds,
        Some(json!({"album_ids": ["al1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call_restricted(
        &state,
        Method::POST,
        adds,
        Some(json!({"album_ids": ["al1", "al2", "nope"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["albums"],
        json!([
            {"id": "al1", "place": "waiting", "local_album_id": "al1"},
            {"id": "al2", "place": "waiting", "local_album_id": "al2"},
            {"id": "nope", "place": "not_held", "local_album_id": null},
        ])
    );
    assert_eq!(
        holding(&db, ADA, "al1").as_deref(),
        Some("removed"),
        "only the ask is filed"
    );
    assert_eq!(holding(&db, ADA, "al2").as_deref(), Some("asked"));
    assert!(dispatch.take_calls().await.is_empty(), "nothing downloads");
    let (_, cards) = call(
        &state,
        Method::GET,
        "/api/v3/requests/approvals/batches",
        Some(ADMIN),
        None,
    )
    .await;
    let card = &cards["library_adds"][0];
    assert_eq!(
        (card["id"].as_str(), card["waiting"].as_u64()),
        (Some("adds:u-ada"), Some(1))
    );
    assert_eq!(card["items"][0]["album_id"], "al2");
    let decide = "/api/v3/requests/approvals/library-adds/u-ada/decide";
    let (status, body) = call(
        &state,
        Method::POST,
        decide,
        Some(ADMIN),
        Some(json!({"approve_ids": ["al2", "al1"], "reject_ids": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"approved": 1, "rejected": 0, "skipped": 1}));
    assert_eq!(holding(&db, ADA, "al2").as_deref(), Some("added"));

    // Remove, then Add again, asks again while her adds wait.
    let ids = json!({"album_ids": ["al2"]});
    let (status, _) = call_restricted(&state, Method::DELETE, adds, Some(ids.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(holding(&db, ADA, "al2").as_deref(), Some("removed"));
    let (_, body) = call_restricted(&state, Method::POST, adds, Some(ids.clone())).await;
    assert_eq!(body["albums"][0]["place"], "waiting");
    let (_, body) = call(
        &state,
        Method::POST,
        decide,
        Some(ADMIN),
        Some(json!({"reject_ids": ["al2"]})),
    )
    .await;
    assert_eq!(body["rejected"], 1);
    assert_eq!(
        holding(&db, ADA, "al2"),
        None,
        "a declined ask can be asked again"
    );

    // An Approvals card with more than 100 waiting asks decides cleanly in chunks.
    db.write("test.seed_bulk_asks", |tx| {
        for i in 0..120 {
            let id = format!("bulk-{i:03}");
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
                 created_at, updated_at) VALUES (?1, 'r1', ?1, ?1, ?1, 'Artist', 'artist', 'ar1', \
                 'automatic', 1000, 1000)",
                [&id],
            )?;
            tx.execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                 artist_name, artist_name_folded, album_title, album_title_folded, \
                 album_artist_name, album_artist_name_folded, disc_number, track_number, \
                 duration_seconds, file_format, availability, ingest_source, imported_at, \
                 membership_source) VALUES (?1, ?2, 'r1', ?3, ?3, ?1, 1000, 1, 's', 'T', 't', \
                 'Artist', 'artist', ?2, ?2, 'Artist', 'artist', 1, 1, 180.0, 'flac', 'indexed', \
                 'scan', 1000.0, 'automatic')",
                rusqlite::params![format!("bulk-t-{i:03}"), &id, format!("/m/{id}.flac")],
            )?;
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'asked', 1000)",
                rusqlite::params![ADA.0, &id],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let approve_ids: Vec<String> = (0..105).map(|i| format!("bulk-{i:03}")).collect();
    let reject_ids: Vec<String> = (105..120).map(|i| format!("bulk-{i:03}")).collect();
    let (status, body) = call(
        &state,
        Method::POST,
        decide,
        Some(ADMIN),
        Some(json!({"approve_ids": approve_ids, "reject_ids": reject_ids})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"approved": 105, "rejected": 15, "skipped": 0}));
    assert_eq!(holding(&db, ADA, "bulk-000").as_deref(), Some("added"));
    assert_eq!(holding(&db, ADA, "bulk-104").as_deref(), Some("added"));
    assert_eq!(holding(&db, ADA, "bulk-105"), None);
    assert_eq!(holding(&db, ADA, "bulk-119"), None);
}

/// The marks of `who`, `track state` each, in order.
fn marks(db: &AcquireDb, who: Who) -> Vec<String> {
    db.db().column::<String>(
        "SELECT local_track_id || ' ' || state FROM library_user_track_marks \
         WHERE user_id = ?1 ORDER BY 1",
        [who.0],
    )
}

/// A library by the song: only the songs named join or leave, an album they
/// bring is theirs in part, the last song takes a part's album along, and an
/// Undo puts back exactly what a Remove took.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn single_songs_join_and_leave_a_library() {
    let (state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    place_al1_on_its_edition(&db, 3).await;
    db.write("test.own_libraries", |tx| {
        tx.execute_batch("UPDATE auth_users SET library_mode = 'own', adds_need_approval = 0")?;
        Ok(())
    })
    .await
    .unwrap();
    let own = |who: Who, waits: bool| {
        test_principal(who.0, who.1, "sess-test", SessionKind::Standard)
            .with_username_display(who.2)
            .with_library(droppedneedle_auth::LibrarySetting::from_stored(
                droppedneedle_auth::LibraryMode::Own,
                waits,
            ))
    };
    let send = async |who: Who, waits: bool, method: Method, uri: &str, body: Value| {
        call_on(
            with_test_principal(router(&state), own(who, waits)),
            method,
            uri,
            None,
            Some(body),
        )
        .await
    };
    let (tracks, albums) = ("/api/v3/me/library/tracks", "/api/v3/me/library/albums");
    let (put, delete) = (Method::POST, Method::DELETE);

    // One song: the album shows with it alone, and nothing downloads.
    let (status, body) = send(
        BOB,
        false,
        put.clone(),
        tracks,
        json!({"track_ids": ["t1", "nope"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["tracks"],
        json!([{"id": "t1", "place": "yours"}, {"id": "nope", "place": "not_held"}])
    );
    assert_eq!(holding(&db, BOB, "al1").as_deref(), Some("added"));
    assert_eq!(marks(&db, BOB), ["t3 absent"]);
    assert!(dispatch.take_calls().await.is_empty(), "nothing downloads");

    // Taking the part out and back leaves it as it was.
    let (status, body) = send(
        BOB,
        false,
        delete.clone(),
        albums,
        json!({"album_ids": ["al1"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["removed"],
        json!([{"album_id": "al1", "whole": false, "track_ids": ["t1"]}])
    );
    let restore = "/api/v3/me/library/restore";
    let back = json!({"albums": body["removed"]});
    let (status, body) = send(BOB, false, put.clone(), restore, back).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["albums"][0]["place"], "yours");
    assert_eq!(marks(&db, BOB), ["t3 absent"]);

    // Its last song takes the album along: he never had more of it.
    let (status, body) = send(
        BOB,
        false,
        delete.clone(),
        tracks,
        json!({"track_ids": ["t1"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tracks"][0]["place"], "on_server");

    // The whole album without one song, taken out and put back the same.
    let (_, body) = send(
        BOB,
        false,
        put.clone(),
        albums,
        json!({"album_ids": ["al1"]}),
    )
    .await;
    assert_eq!(body["albums"][0]["place"], "yours");
    dispatch.take_calls().await;
    assert!(marks(&db, BOB).is_empty());
    send(
        BOB,
        false,
        delete.clone(),
        tracks,
        json!({"track_ids": ["t3"]}),
    )
    .await;
    assert_eq!(marks(&db, BOB), ["t3 removed"]);
    let (_, body) = send(
        BOB,
        false,
        delete.clone(),
        albums,
        json!({"album_ids": ["al1"]}),
    )
    .await;
    assert_eq!(
        body["removed"],
        json!([{"album_id": "al1", "whole": true, "track_ids": ["t3"]}])
    );
    let back = json!({"albums": body["removed"]});
    send(BOB, false, put.clone(), restore, back).await;
    assert_eq!(holding(&db, BOB, "al1").as_deref(), Some("added"));
    assert_eq!(marks(&db, BOB), ["t3 removed"]);
    assert!(
        dispatch.take_calls().await.is_empty(),
        "an Undo downloads nothing"
    );

    // A song asked for that the server holds joins alone.
    let ask = json!({"recording_mbid": MBID_C, "artist_name": "A", "track_title": "T"});
    let (status, body) = send(TRUSTED, false, put.clone(), "/api/v3/requests/tracks", ask).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["place"], "yours");
    assert_eq!(marks(&db, TRUSTED), ["t1 absent"]);

    // Songs of a person whose adds wait are asked for by the song.
    db.write("test.restrict_ada", |tx| {
        tx.execute_batch("UPDATE auth_users SET adds_need_approval = 1 WHERE id = 'u-ada'")?;
        Ok(())
    })
    .await
    .unwrap();
    let (_, body) = send(ADA, true, put.clone(), tracks, json!({"track_ids": ["t1"]})).await;
    assert_eq!(body["tracks"][0]["place"], "waiting");
    let cards = async || {
        call(
            &state,
            Method::GET,
            "/api/v3/requests/approvals/batches",
            Some(ADMIN),
            None,
        )
        .await
        .1["library_adds"]
            .clone()
    };
    let decide = async |body: Value| {
        call(
            &state,
            Method::POST,
            "/api/v3/requests/approvals/library-adds/u-ada/decide",
            Some(ADMIN),
            Some(body),
        )
        .await
        .1
    };
    assert_eq!(cards().await[0]["items"][0]["songs"], 1);
    let body = decide(json!({"approve_ids": ["al1"], "reject_ids": []})).await;
    assert_eq!(body, json!({"approved": 1, "rejected": 0, "skipped": 0}));
    assert_eq!(marks(&db, ADA), ["t3 absent"]);
    // Another song of an album she has: the ask stands beside what is hers.
    let (_, body) = send(ADA, true, put, tracks, json!({"track_ids": ["t3"]})).await;
    assert_eq!(body["tracks"][0]["place"], "waiting");
    assert_eq!(cards().await[0]["items"][0]["songs"], 1);
    let body = decide(json!({"approve_ids": [], "reject_ids": ["al1"]})).await;
    assert_eq!(body, json!({"approved": 0, "rejected": 1, "skipped": 0}));
    assert_eq!(holding(&db, ADA, "al1").as_deref(), Some("added"));
    assert_eq!(marks(&db, ADA), ["t3 absent"]);
    assert_eq!(cards().await, json!([]));

    // Nothing named, or nothing known.
    let (status, _) = send(BOB, false, delete.clone(), tracks, json!({"track_ids": []})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(BOB, false, delete, tracks, json!({"track_ids": ["nope"]})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A song the library gains after its download failed is not fetched
/// again: retrying it answers 409 ALREADY_IN_LIBRARY, starts nothing, and
/// lands the song's album for whoever waits on the row.
#[tokio::test]
async fn retrying_a_song_the_library_now_holds_starts_nothing() {
    let (state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    let ask = json!({"recording_mbid": MBID_B, "artist_name": "A", "track_title": "T"});
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/tracks",
        Some(TRUSTED),
        Some(ask),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let first = dispatch.task(1);
    dispatch.fail(&first).await;
    dispatch.take_calls().await;

    // The song lands on an accepted album after the request failed.
    let recording = MBID_B.to_owned();
    db.write("test.seed_held_recording", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
               release_group_mbid, release_mbid, decision_source, selected_at) \
               VALUES ('al1', 'musicbrainz', '{MBID_A}', 'rel-1', 'automatic', 0);
             INSERT INTO local_track_external_identities (local_track_id, provider, \
               recording_mbid, decision_source, selected_at) \
               VALUES ('t1', 'musicbrainz', '{recording}', 'automatic', 0);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();

    let before = dispatch.ids();
    let (status, body) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/retry/{MBID_B}?kind=track"),
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ALREADY_IN_LIBRARY");
    assert_eq!(body["error"]["message"], "Already in your library.");
    assert_eq!(dispatch.ids(), before, "nothing starts");
    let row = state
        .store
        .get(RequestKind::Track, MBID_B)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status.as_str(), "failed");
    assert_eq!(holding(&db, TRUSTED, "al1").as_deref(), Some("added"));
}

/// Each asker's row matching `filter`, with where they asked.
async fn places(db: &AcquireDb, filter: &str) -> Vec<(String, Option<String>)> {
    let query = format!(
        "SELECT user_id, made_from FROM request_history_requesters WHERE {filter} \
         ORDER BY user_id, musicbrainz_id_lower"
    );
    db.db()
        .read("test.places", move |conn| {
            conn.prepare(&query)?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .unwrap()
}

/// Ask for album `mbid` as `who`, made on `place` when one is given.
async fn ask_from(state: &RequestsState, who: Who, mbid: &str, place: Option<&str>) -> StatusCode {
    let mut body = json!({"musicbrainz_id": mbid, "artist": "Artist", "album": "Album"});
    if let Some(place) = place {
        body["made_from"] = json!(place);
    }
    let path = "/api/v3/requests/albums";
    call(state, Method::POST, path, Some(who), Some(body))
        .await
        .0
}

// Where an ask was made lands on the asker's own row: a second asker keeps
// their own, a later ask by the same person keeps the first, an ask that
// names none stores none and works as any other, and a place off the list
// is refused.
#[tokio::test]
async fn an_ask_keeps_where_its_asker_made_it() {
    let (state, db, dispatch) = setup().await;
    assert_eq!(
        ask_from(&state, TRUSTED, MBID_A, Some("deck")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ask_from(&state, BOB, MBID_A, Some("search")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ask_from(&state, BOB, MBID_A, Some("album_page")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ask_from(&state, TRUSTED, MBID_B, None).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        dispatch.take_calls().await.len(),
        2,
        "the place changes nothing the ask does"
    );
    assert_eq!(
        places(&db, "1").await,
        [
            ("u-bob".to_owned(), Some("search".to_owned())),
            ("u-tris".to_owned(), Some("deck".to_owned())),
            ("u-tris".to_owned(), None),
        ]
    );
    let (status, _) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(ADA),
        Some(json!({"musicbrainz_id": MBID_C, "artist": "A", "album": "B", "made_from": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

const REL_1: &str = "44444444-4444-4444-8444-444444444444";
const REL_2: &str = "55555555-5555-4555-8555-555555555555";
const REL_3: &str = "66666666-6666-4666-8666-666666666666";

/// Ask for album `mbid` in edition `release` as `who`.
async fn ask_edition(state: &RequestsState, who: Who, mbid: &str, release: &str) -> Value {
    let body = json!({
        "musicbrainz_id": mbid, "artist": "Artist", "album": "Album", "release_mbid": release
    });
    let uri = "/api/v3/requests/albums";
    call(state, Method::POST, uri, Some(who), Some(body))
        .await
        .1
}

/// The edition album `mbid`'s live request fetches, as the album page reads it.
async fn requested_edition(state: &RequestsState, mbid: &str) -> Value {
    let (_, active) = call(
        state,
        Method::GET,
        "/api/v3/requests/active",
        Some(ADMIN),
        None,
    )
    .await;
    let items = active["items"].as_array().expect("active items");
    let item = items.iter().find(|item| item["musicbrainz_id"] == mbid);
    item.expect("live request")["release_mbid"].clone()
}

// A fresh curator's ask is fetched in the edition the page asked for. A
// curator's other edition switches a live request while no download serves
// it; a plain user's ask never does, and once the download has started the
// request keeps its edition.
#[tokio::test]
async fn a_request_switches_edition_only_before_its_download_starts() {
    let (state, _db, dispatch) = setup().await;

    // An album the library does not hold is fetched in the edition the page
    // asked for, not the catalog's preferred one.
    let case = "fresh trusted ask";
    assert_eq!(
        ask_edition(&state, TRUSTED, MBID_B, REL_2).await["status"],
        "pending",
        "{case}"
    );
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{case}");
    assert_eq!(calls[0].release_mbid.as_deref(), Some(REL_2), "{case}");
    assert_eq!(requested_edition(&state, MBID_B).await, REL_2, "{case}");

    let case = "switch before the download";
    ask_edition(&state, ADA, MBID_A, REL_1).await;
    ask_edition(&state, BOB, MBID_A, REL_3).await;
    assert_eq!(requested_edition(&state, MBID_A).await, REL_1, "{case}");
    let answer = ask_edition(&state, TRUSTED, MBID_A, REL_2).await;
    assert_eq!(answer["status"], "awaiting_approval", "{case}: {answer}");
    assert_eq!(
        answer["message"], "The request now gets this edition",
        "{case}"
    );
    assert_eq!(requested_edition(&state, MBID_A).await, REL_2, "{case}");

    let uri = format!("/api/v3/requests/approvals/{MBID_A}/approve");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{case}");
    assert_eq!(calls[0].release_mbid.as_deref(), Some(REL_2), "{case}");

    let case = "after the download started";
    let answer = ask_edition(&state, TRUSTED, MBID_A, REL_3).await;
    assert_eq!(answer["status"], "downloading", "{case}: {answer}");
    assert_eq!(
        answer["message"], "Already downloading, so the edition stays as it is",
        "{case}"
    );
    assert_eq!(requested_edition(&state, MBID_A).await, REL_2, "{case}");
    assert!(dispatch.take_calls().await.is_empty(), "{case}");
}

// Listeners detach and owners or an admin stop the task; a cancel outlasts
// the automatic retry; a retry dispatches only with approval provenance.
// Another user's cancel and retry answer 404 in the ownership table.
#[tokio::test]
async fn cancel_and_retry_respect_owner_and_approval() {
    let case = "cancel";
    let (state, _db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    ask(&state, BOB, MBID_A).await;
    let uri = format!("/api/v3/requests/active/{MBID_A}");
    let (_, detached) = call(&state, Method::DELETE, &uri, Some(BOB), None).await;
    assert_eq!(detached["success"], true, "{case}");
    assert!(
        dispatch.take_cancels().is_empty(),
        "{case}: a listener never stops the task"
    );
    let (_, cancelled) = call(&state, Method::DELETE, &uri, Some(TRUSTED), None).await;
    assert_eq!(cancelled["success"], true, "{case}: {cancelled}");
    assert_eq!(dispatch.take_cancels(), vec![dispatch.task(1)], "{case}");
    let (_, history) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(history["items"][0]["status"], "cancelled", "{case}");

    // An admin stops someone else's download: stopping the task settles
    // the row, and the cancel answers success.
    let case = "admin cancel";
    ask(&state, TRUSTED, MBID_B).await;
    let uri = format!("/api/v3/requests/active/{MBID_B}");
    let (_, stopped) = call(&state, Method::DELETE, &uri, Some(ADMIN), None).await;
    assert_eq!(stopped["success"], true, "{case}: {stopped}");
    assert_eq!(dispatch.take_cancels(), vec![dispatch.task(2)], "{case}");
    let (_, history) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(TRUSTED),
        None,
    )
    .await;
    let stopped = history["items"]
        .as_array()
        .expect("history items")
        .iter()
        .find(|item| item["musicbrainz_id"] == MBID_B)
        .expect("the stopped row");
    assert_eq!(stopped["status"], "cancelled", "{case}: {history}");

    // A requester's cancel that meets a download which has just failed stops
    // it for good: the automatic retry neither starts the album again nor
    // moves the request back. Retrying the stopped download by hand brings
    // the request back with it.
    let case = "cancel outlasts the automatic retry";
    let (state, db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    let first = dispatch.task(1);
    // The download fails as the cancel arrives, before the request follows.
    let failed = first.clone();
    db.write("test.fail_behind", move |tx| {
        tx.execute(
            "UPDATE download_tasks SET status = 'failed', completed_at = 1000 WHERE id = ?1",
            rusqlite::params![failed],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let uri = format!("/api/v3/requests/active/{MBID_A}");
    let (_, cancelled) = call(&state, Method::DELETE, &uri, Some(TRUSTED), None).await;
    assert_eq!(cancelled["success"], true, "{case}: {cancelled}");

    let journal = dispatch.dispatch.journal().clone();
    let settings_dir = db
        .path()
        .parent()
        .expect("scratch dir")
        .join("worker-settings");
    let settings = droppedneedle_acquire::test_support::scratch_settings(&settings_dir)
        .expect("settings open");
    let (worker, _) = crate::common::acquire::worker_over(
        &db,
        journal.clone(),
        &settings,
        settings_dir.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    worker.run_once(1).await;
    let row = state.store.get(RequestKind::Album, MBID_A).await.unwrap();
    assert_eq!(row.unwrap().status.as_str(), "cancelled", "{case}");
    assert_eq!(
        dispatch.ids(),
        std::slice::from_ref(&first),
        "{case}: nothing starts again"
    );

    let source = journal.read_task(&first).await.unwrap().unwrap();
    let successor = worker
        .retry_now(
            &source,
            false,
            &droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: source.user_id.clone(),
                admin: false,
            },
        )
        .await
        .expect("a hand retry starts");
    let row = state.store.get(RequestKind::Album, MBID_A).await.unwrap();
    let row = row.unwrap();
    assert_eq!(row.status.as_str(), "downloading", "{case}");
    assert_eq!(row.task_id.as_deref(), Some(successor.as_str()), "{case}");

    // A retry dispatches only with approval provenance; otherwise it queues.
    let case = "retry provenance";
    let (state, _db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    ask(&state, ADA, MBID_B).await;
    call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/approvals/{MBID_B}/reject"),
        Some(ADMIN),
        None,
    )
    .await;
    dispatch.fail(&dispatch.task(1)).await;
    dispatch.take_calls().await;

    let (_, retried) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/retry/{MBID_A}"),
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(retried["success"], true, "{case}: {retried}");
    assert_eq!(dispatch.take_calls().await.len(), 1, "{case}");
    // A rejected row is not retryable at all.
    let (_, rejected) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/retry/{MBID_B}"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(rejected["success"], false, "{case}");
    assert!(dispatch.take_calls().await.is_empty(), "{case}");
}

/// A settings store in `dir` whose download policy was copied in from a
/// `config.json` unvalidated and does not decode: a quota of one, FLAC
/// only, and a recipe entry with a key the section does not know.
pub(crate) fn unreadable_policy_store(dir: &std::path::Path) -> ConfigStore {
    std::fs::create_dir_all(dir).expect("settings dir");
    let stored = json!({
        "download_policy": {
            "default_request_quota_count": 1,
            "quality_min": "flac",
            "quality_max": "flac",
            "quality_recipe": [{"format": "flac", "quality": "lossless", "preset": "x"}],
        }
    });
    std::fs::write(dir.join("config.json"), stored.to_string()).expect("config.json");
    let store = droppedneedle_acquire::test_support::scratch_settings(dir).expect("settings open");
    assert!(store.live::<DownloadPolicy>().get().is_err());
    store
}

// Quotas count durable rows and never read as unlimited: the request count
// survives a restart and its refusal writes nothing, a download policy that
// does not read refuses until saved, and the library cap reads the library.
#[tokio::test]
async fn quotas_count_durable_rows_and_never_read_as_unlimited() {
    let case = "restart";
    let (state, db, dispatch) = setup().await;
    let limited = QuotaPolicy {
        request_count: 1,
        ..QuotaPolicy::default()
    };
    let state = rebuilt(&state, &db, limited.clone(), &dispatch);
    assert_eq!(
        ask(&state, ADA, MBID_A).await.0,
        StatusCode::ACCEPTED,
        "{case}"
    );

    let state = rebuilt(&state, &db, limited, &dispatch);
    let (status, body) = ask(&state, ADA, MBID_B).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{case}");
    assert_eq!(body["error"]["code"], "QUOTA_EXCEEDED", "{case}");
    assert_eq!(body["error"]["details"]["used"], 1, "{case}");
    // Curators are exempt.
    assert_eq!(
        ask(&state, TRUSTED, MBID_B).await.0,
        StatusCode::ACCEPTED,
        "{case}"
    );

    // A download policy that does not read is never "unlimited": a request
    // answers 500 and leaves no request or task behind. Saving the policy
    // again brings the quota back without a restart.
    let case = "unreadable policy";
    let (base, db, dispatch) = setup().await;
    let dir = db
        .path()
        .parent()
        .expect("scratch dir")
        .join("broken-settings");
    let store = unreadable_policy_store(&dir);
    let state = RequestsState {
        quota: Arc::new(QuotaLedger::new(store.live(), db.clone())),
        dispatch: dispatch.dispatch.clone(),
        ..base
    };

    let (status, _) = ask(&state, ADA, MBID_A).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{case}");
    let (_, history) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(history["items"], json!([]), "{case}");
    assert!(dispatch.take_calls().await.is_empty(), "{case}");

    store
        .save_blocking(DownloadPolicy {
            default_request_quota_count: 1,
            ..DownloadPolicy::default()
        })
        .expect("policy saves");
    assert_eq!(
        ask(&state, ADA, MBID_A).await.0,
        StatusCode::ACCEPTED,
        "{case}"
    );
    assert_eq!(
        ask(&state, ADA, MBID_B).await.0,
        StatusCode::TOO_MANY_REQUESTS,
        "{case}"
    );

    // The library cap reads the real library size.
    let case = "library cap";
    let (base, db, dispatch) = setup().await;
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, ingest_source, imported_at,
               membership_source)
               VALUES ('t1', 'al1', 'r1', '/m/a.flac', 'a.flac', 'h', 2147483648, 0, 's',
                 'T', 't', 'T', 't', 'flac', 'scan', 0, 'automatic');",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let state = rebuilt(
        &base,
        &db,
        QuotaPolicy {
            max_library_gb: 1,
            ..QuotaPolicy::default()
        },
        &dispatch,
    );
    let (status, body) = ask(&state, ADMIN, MBID_A).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{case}");
    assert_eq!(body["error"]["code"], "STORAGE_FULL", "{case}");
}

// A watch stops and resumes, a fulfilled one refuses to stop, the retrying
// rows come from the auto-retry schedule and say when a held copy waits,
// removing a watch takes its seen candidates with it, and clearing takes
// only the caller's finished watches.
// Another user's stop and remove answer 404 in the ownership table.
#[tokio::test]
async fn wanted_watches_stop_resume_remove_and_clear() {
    const MBID_D: &str = "44444444-4444-4444-8444-444444444444";
    const MBID_E: &str = "55555555-5555-4555-8555-555555555555";

    let case = "stop and resume";
    let (state, db, dispatch) = setup().await;
    state.wanted.enrol(watch(MBID_A, "u-ada")).await.unwrap();
    let stop = format!("/api/v3/requests/wanted/{MBID_A}/stop");
    let (_, stopped) = call(&state, Method::POST, &stop, Some(ADA), None).await;
    assert_eq!(stopped["state"], "stopped", "{case}");
    let (_, resumed) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/wanted/{MBID_A}/resume"),
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(resumed["state"], "watching", "{case}");
    state
        .store
        .settle_in_library(MBID_A, WatchOutcome::InLibrary, 1_700_000_100)
        .await
        .unwrap();
    assert_eq!(
        call(&state, Method::POST, &stop, Some(ADA), None).await.0,
        StatusCode::BAD_REQUEST,
        "{case}: a fulfilled watch refuses"
    );

    let case = "retrying";
    ask(&state, TRUSTED, MBID_B).await;
    // Bob joins Tris's live row as a co-requester before it fails.
    assert_eq!(
        ask(&state, BOB, MBID_B).await.0,
        StatusCode::ACCEPTED,
        "{case}: co-requester joins the live row"
    );
    dispatch.fail(&dispatch.task(1)).await;
    let (_, wanted) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(TRUSTED),
        None,
    )
    .await;
    // The default policy retries a failed download six times; none spent.
    assert_eq!(wanted["retrying"][0]["musicbrainz_id"], MBID_B, "{case}");
    assert_eq!(wanted["retrying"][0]["retry_count"], 0, "{case}");
    assert_eq!(wanted["retrying"][0]["max_attempts"], 6, "{case}");
    assert_eq!(wanted["retrying"][0]["waiting_on_held"], false, "{case}");
    assert!(
        wanted["retrying"][0].get("held_entry_id").is_none(),
        "{case}"
    );
    assert!(wanted["retrying"][0]["next_retry_at"].is_u64(), "{case}");

    // A copy of the album held from that download waits for a person: the
    // retry pass skips the ask, so its row says so and shows no time. Its
    // owner and admins may open the entry; a co-requester cannot.
    let case = "waiting on a held copy";
    let failed = dispatch.task(1);
    db.write("test.held_copy", move |tx| {
        tx.execute(
            "INSERT INTO acquire_held_entries \
             (id, user_id, origin, group_key, state, created_at, expires_at) \
             VALUES (1, 'u-tris', 'download', 'held-album', 'held', 1, 2000000000000)",
            [],
        )?;
        tx.execute(
            "INSERT INTO acquire_held_files \
             (entry_id, root, path, original_name, source, source_task_id, reason, state, created_at) \
             VALUES (1, 'held', 'held.flac', 'held.flac', 'soulseek', ?1, 'weak_match', 'held', 1)",
            [failed],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (_, wanted) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(wanted["retrying"][0]["musicbrainz_id"], MBID_B, "{case}");
    assert_eq!(wanted["retrying"][0]["waiting_on_held"], true, "{case}");
    assert!(
        wanted["retrying"][0].get("next_retry_at").is_none(),
        "{case}: absent, never null"
    );
    assert_eq!(wanted["retrying"][0]["held_entry_id"], 1, "{case}");
    let (_, wanted) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(wanted["retrying"][0]["waiting_on_held"], true, "{case}");
    assert_eq!(wanted["retrying"][0]["held_entry_id"], 1, "{case}");
    let (_, wanted) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(wanted["retrying"][0]["musicbrainz_id"], MBID_B, "{case}");
    assert_eq!(wanted["retrying"][0]["waiting_on_held"], true, "{case}");
    assert!(
        wanted["retrying"][0].get("next_retry_at").is_none(),
        "{case}"
    );
    assert!(
        wanted["retrying"][0].get("held_entry_id").is_none(),
        "{case}: a co-requester cannot open the owner's entry"
    );

    // A later failed download of the same ask owns no held file: it waits on
    // the earlier task's held copy all the same.
    let case = "twin task waits on the earlier held copy";
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/retry/{MBID_B}"),
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{case}");
    dispatch.fail(&dispatch.task(2)).await;
    let (_, wanted) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(wanted["retrying"][0]["musicbrainz_id"], MBID_B, "{case}");
    assert_eq!(wanted["retrying"][0]["waiting_on_held"], true, "{case}");
    assert!(
        wanted["retrying"][0].get("next_retry_at").is_none(),
        "{case}"
    );
    assert_eq!(wanted["retrying"][0]["held_entry_id"], 1, "{case}");

    // Removing a watch takes its seen candidates with it, and an active one
    // goes in one step. Clearing takes only the finished watches the caller
    // can see.
    let case = "remove and clear";
    let (state, _db, _dispatch) = setup().await;
    state.wanted.enrol(watch(MBID_A, "u-ada")).await.unwrap();
    state
        .wanted
        .add_seen(MBID_A, vec![("slskd".into(), "peer".into())], 1_700_000_000)
        .await
        .unwrap();
    let remove = format!("/api/v3/requests/wanted/{MBID_A}");
    let (status, removed) = call(&state, Method::DELETE, &remove, Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK, "{case}");
    assert_eq!(removed["removed"], 1, "{case}");
    assert!(state.wanted.get(MBID_A).await.unwrap().is_none(), "{case}");
    assert!(
        state.wanted.seen(MBID_A).await.unwrap().is_empty(),
        "{case}"
    );
    assert_eq!(
        call(&state, Method::DELETE, &remove, Some(ADA), None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "{case}"
    );

    for (key, user) in [
        (MBID_B, "u-ada"),
        (MBID_C, "u-ada"),
        (MBID_D, "u-ada"),
        (MBID_E, "u-bob"),
    ] {
        state.wanted.enrol(watch(key, user)).await.unwrap();
    }
    for (key, who) in [(MBID_B, ADA), (MBID_E, BOB)] {
        let stop = format!("/api/v3/requests/wanted/{key}/stop");
        call(&state, Method::POST, &stop, Some(who), None).await;
    }
    state
        .store
        .settle_in_library(MBID_C, WatchOutcome::InLibrary, 1_700_000_100)
        .await
        .unwrap();
    let clear = "/api/v3/requests/wanted/clear-finished";
    let (_, cleared) = call(&state, Method::POST, clear, Some(ADA), None).await;
    assert_eq!(
        cleared["removed"], 2,
        "{case}: stopped and fulfilled, own only"
    );
    let (_, left) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(
        keys(&left),
        vec![MBID_D.to_owned(), MBID_E.to_owned()],
        "{case}"
    );
    let (_, cleared) = call(&state, Method::POST, clear, Some(ADMIN), None).await;
    assert_eq!(
        cleared["removed"], 1,
        "{case}: an admin's covers everyone's"
    );
    let (_, left) = call(
        &state,
        Method::GET,
        "/api/v3/requests/wanted",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(keys(&left), vec![MBID_D.to_owned()], "{case}: active stays");
}

// Standing grants: an auto-download ask waits for an admin (a single
// approve and a batch reject), the weekly mix grant builds and refreshes and
// follows the role, and a curator's pending mix ask is neither listed nor
// kept.
#[tokio::test]
async fn standing_grants_wait_for_an_admin_and_follow_the_role() {
    // Auto-download approvals: single approve, then a batch reject.
    let case = "auto-download";
    let (state, db, _dispatch) = setup().await;
    ask_auto_download(&state, ADA, ARTIST).await;
    let imported = state
        .follows
        .import(
            "u-bob",
            [(MBID_A, "One"), (MBID_B, "Two")]
                .into_iter()
                .map(|(mbid, name)| ImportArtist {
                    mbid: mbid.to_owned(),
                    name: name.to_owned(),
                    monitors_new: true,
                })
                .collect(),
        )
        .await
        .unwrap();
    assert_eq!(imported.auto_download_enabled, 2, "{case}");
    // A batch of asks arrives only with the upgrade from v2: seed one.
    db.write("seed batch", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO auto_download_approvals (user_id, artist_mbid, artist_mbid_lower, \
               artist_name, state, requested_at, batch_id, source) VALUES \
               ('u-bob', '{MBID_A}', lower('{MBID_A}'), 'One', 'pending', 1, 'batch-1', 'lidarr_import'), \
               ('u-bob', '{MBID_B}', lower('{MBID_B}'), 'Two', 'pending', 1, 'batch-1', 'lidarr_import');"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let (_, count) = call(
        &state,
        Method::GET,
        "/api/v3/requests/approvals/count",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(count["count"], 2, "{case}: one single plus one batch");
    let approve = format!("/api/v3/requests/auto-download-approvals/u-ada/{ARTIST}/approve");
    assert_eq!(
        call(&state, Method::POST, &approve, Some(ADA), None)
            .await
            .0,
        StatusCode::FORBIDDEN,
        "{case}"
    );
    let (_, approved) = call(&state, Method::POST, &approve, Some(ADMIN), None).await;
    assert_eq!(approved["success"], true, "{case}");
    let status = state.follows.status("u-ada", ARTIST).await.unwrap();
    assert!(
        status.auto_download,
        "{case}: the verdict arms the follow with it"
    );
    assert_eq!(
        serde_json::to_value(status.auto_download_state).unwrap(),
        "approved",
        "{case}"
    );
    let (_, again) = call(&state, Method::POST, &approve, Some(ADMIN), None).await;
    assert_eq!(
        again["success"], false,
        "{case}: only a pending row decides"
    );
    let (_, rejected) = call(
        &state,
        Method::POST,
        "/api/v3/requests/auto-download-approval-batches/batch-1/reject",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(
        rejected["message"], "Auto-download rejected for 2 artists",
        "{case}"
    );
    let status = state.follows.status("u-bob", MBID_A).await.unwrap();
    assert!(
        status.followed && !status.auto_download,
        "{case}: a rejected batch keeps the follow and clears its intent"
    );

    // A grant stays listed for an admin until it is revoked.
    let list = "/api/v3/requests/auto-download-approvals";
    let (_, listed) = call(&state, Method::GET, list, Some(ADMIN), None).await;
    assert_eq!(
        listed["granted"][0]["artist_mbid"], ARTIST,
        "{case}: {listed}"
    );
    assert_eq!(listed["count"], 0, "{case}: a grant is not a pending ask");
    let revoke = format!("/api/v3/requests/auto-download-approvals/u-ada/{ARTIST}/revoke");
    let (_, revoked) = call(&state, Method::POST, &revoke, Some(ADMIN), None).await;
    assert_eq!(revoked["success"], true, "{case}");
    let (_, listed) = call(&state, Method::GET, list, Some(ADMIN), None).await;
    assert_eq!(listed["granted"], json!([]), "{case}: {listed}");

    // The weekly mix journey: the toggle queues an approval, the admin
    // grants it, a build writes the playlist and requests the missing albums
    // without a per-request approval wait, both without what the person told
    // Discover to hide, a reject turns the toggle off, and the refresh route
    // needs a ListenBrainz link.
    let case = "weekly mix";
    let (state, db, dispatch) = setup().await;
    let prefs = ListeningStore::new(
        db.db().clone(),
        Arc::new(droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32]).unwrap()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let playlists = PlaylistStore::new(CollectionsDb::new(db.db().clone(), db.clock().clone()));
    let builder = Arc::new(PersonalMixBuilder::new(
        Arc::new(FakeMix),
        prefs.clone(),
        playlists.clone(),
        state.clone(),
        EventHub::new(),
    ));
    let mix = MixRoutes {
        requests: state.clone(),
        mixer: builder.clone(),
    };
    let hooks = MixGrantHooks::new(
        builder.clone(),
        droppedneedle_acquire::spotify_sync::store::SyncStore::new(
            db.db().clone(),
            db.clock().clone(),
            droppedneedle_kernel::jobs::queue::JobQueue::new(db.db().clone(), db.clock().clone()),
        ),
    );

    prefs
        .update_prefs(
            "u-ada",
            &PrefsPatch {
                auto_request_personal_mix: Some(true),
                ..PrefsPatch::default()
            },
        )
        .await
        .unwrap();
    hooks.on_toggle("u-ada", Role::User, true).await;
    assert_eq!(
        hooks.state("u-ada", Role::User, true).await,
        MixGrantState::Pending,
        "{case}"
    );
    let approve = "/api/v3/requests/personal-mix-approvals/u-ada/approve";
    assert_eq!(
        call(&state, Method::POST, approve, Some(ADMIN), None)
            .await
            .1["success"],
        true,
        "{case}"
    );
    assert_eq!(
        hooks.state("u-ada", Role::User, true).await,
        MixGrantState::Approved,
        "{case}"
    );

    // Ada hid the artist of the second album, Tris will pass on the first.
    db.write("test.mix_feedback", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
             created_at) VALUES ('u-ada', 'artist', '{MIX_ARTIST}', 'not_artist', 1), \
             ('u-tris', 'album', '{MBID_A}', 'no', 1)"
        ))?;
        Ok(())
    })
    .await
    .expect("feedback rows");
    let built = builder.build_for_user("u-ada", false).await.unwrap();
    assert_eq!(
        (built.track_count, built.requested_albums, built.skipped),
        (1, 1, None),
        "{case}: the song by the artist Ada hid is neither dealt nor requested"
    );
    assert_eq!(
        places(&db, "user_id = 'u-ada'").await,
        [("u-ada".to_owned(), Some("weekly_mix".to_owned()))],
        "{case}: the mix's ask says where it was made"
    );
    let playlist = built.playlist_id.expect("mix playlist");
    assert_eq!(
        playlists
            .owned_by("u-ada")
            .tracks(&playlist)
            .await
            .unwrap()
            .len(),
        1,
        "{case}"
    );
    assert_eq!(
        dispatch.take_calls().await.len(),
        1,
        "{case}: granted asks dispatch straight away"
    );
    let again = builder.build_for_user("u-ada", false).await.unwrap();
    assert_eq!(again.skipped, Some(SkipReason::Fresh), "{case}");

    // The server comes to hold Ada's pick. Once her adds wait, her mix holds
    // only what she may play: the held pick is left out, not asked for,
    // until the album is hers.
    db.write("test.mix_held", |tx| {
        tx.execute_batch(&format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
             WHERE id = 'u-ada';
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
               updated_at) VALUES ('ar-mix', 'M', 'm', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_id, grouping_source, created_at, updated_at) \
               VALUES ('al-mix', 'r1', 'g-mix', 'Song A LP', 'song a lp', 'ar-mix', \
               'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
               album_title, album_title_folded, file_format, ingest_source, imported_at, \
               membership_source, embedded_release_group_mbid, embedded_recording_mbid) \
               VALUES ('t-mix', 'al-mix', 'r1', '/m/mix.flac', 'mix.flac', 'h-mix', 1, 0, 's', \
               'Song A', 'song a', 'Song A LP', 'song a lp', 'flac', 'scan', 0, 'automatic', \
               '{MBID_A}', '{MIX_REC_A}');"
        ))?;
        Ok(())
    })
    .await
    .expect("held pick");
    let held = builder.build_for_user("u-ada", true).await.unwrap();
    assert_eq!(
        (held.requested_albums, held.skipped),
        (0, Some(SkipReason::NoTracks)),
        "{case}: a held pick she may not play is left out"
    );
    db.write("test.mix_added", |tx| {
        tx.execute_batch(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('u-ada', 'al-mix', 'added', 1)",
        )?;
        Ok(())
    })
    .await
    .expect("added");
    let added = builder.build_for_user("u-ada", true).await.unwrap();
    assert_eq!(
        (added.track_count, added.requested_albums),
        (1, 0),
        "{case}: once hers, it plays from her library"
    );

    // A trusted user holds the grant by role, so the toggle files no approval
    // row and the build requests straight away. Demoted to user, the grant is
    // gone and the build requests nothing.
    let toggle = PrefsPatch {
        auto_request_personal_mix: Some(true),
        ..PrefsPatch::default()
    };
    prefs.update_prefs("u-tris", &toggle).await.unwrap();
    hooks.on_toggle("u-tris", Role::Trusted, true).await;
    assert_eq!(
        hooks.state("u-tris", Role::Trusted, true).await,
        MixGrantState::Approved,
        "{case}"
    );
    let trusted = builder.build_for_user("u-tris", false).await.unwrap();
    assert_eq!(
        trusted.requested_albums, 1,
        "{case}: trusted asks need no approval row, and skip the album passed on"
    );

    db.write("test.demote_tris", |tx| {
        tx.execute(
            "UPDATE auth_users SET role = 'user' WHERE id = 'u-tris'",
            rusqlite::params![],
        )?;
        Ok(())
    })
    .await
    .expect("demotion");
    assert_eq!(
        hooks.state("u-tris", Role::User, true).await,
        MixGrantState::None,
        "{case}"
    );
    let demoted = builder.build_for_user("u-tris", true).await.unwrap();
    assert_eq!(
        demoted.requested_albums, 0,
        "{case}: a demotion drops the grant"
    );

    let list = "/api/v3/requests/personal-mix-approvals";
    let (_, listed) = call(&state, Method::GET, list, Some(ADMIN), None).await;
    assert_eq!(listed["granted"][0]["user_id"], "u-ada", "{case}: {listed}");
    let revoke = "/api/v3/requests/personal-mix-approvals/u-ada/revoke";
    assert_eq!(
        call_mix(&mix, Method::POST, revoke, Some(ADMIN), None)
            .await
            .1["success"],
        true,
        "{case}"
    );
    let (_, listed) = call(&state, Method::GET, list, Some(ADMIN), None).await;
    assert_eq!(listed["granted"], json!([]), "{case}: {listed}");
    assert!(
        !prefs.prefs("u-ada").await.auto_request_personal_mix,
        "{case}: revoke turns the toggle off"
    );

    let refresh = "/api/v3/requests/personal-mix/refresh";
    assert_eq!(
        call_mix(&mix, Method::POST, refresh, Some(ADA), None)
            .await
            .1["status"],
        "started",
        "{case}"
    );
    assert_eq!(
        call_mix(&mix, Method::POST, refresh, Some(BOB), None)
            .await
            .0,
        StatusCode::BAD_REQUEST,
        "{case}: no ListenBrainz link"
    );

    // An admin's or a trusted user's Weekly Mix grant never waits for review:
    // a pending ask of theirs (filed before their role changed, or brought
    // over from v2) is not in the admin's list, and startup removes it.
    let case = "curator's pending mix ask";
    let (state, _db, _) = setup().await;
    state
        .mixes
        .file_pending("u-tris", 1_700_000_000)
        .await
        .unwrap();
    state
        .mixes
        .file_pending("u-ada", 1_700_000_001)
        .await
        .unwrap();

    let uri = "/api/v3/requests/personal-mix-approvals";
    let (_, listed) = call(&state, Method::GET, uri, Some(ADMIN), None).await;
    let users: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["user_id"].as_str().unwrap())
        .collect();
    assert_eq!(users, ["u-ada"], "{case}");

    let report = RequestsService::new(&state).recover().await.unwrap();
    assert_eq!(report.mix_asks_cleared, 1, "{case}");
    assert_eq!(state.mixes.state("u-tris").await.unwrap(), None, "{case}");
    assert_eq!(
        state.mixes.state("u-ada").await.unwrap(),
        Some(droppedneedle_acquire::requests::ledger::ApprovalState::Pending),
        "{case}"
    );
}

/// The time `days` days ago, as ListenBrainz writes one.
fn days_ago(days: i64) -> String {
    (time::OffsetDateTime::now_utc() - time::Duration::days(days))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

/// ListenBrainz stand-in: one weekly-jams playlist made today with two tracks on two
/// albums, the second by [`MIX_ARTIST`], no similar artists.
struct FakeMix;

const MIX_REC_A: &str = "aaaa0000-0000-4000-8000-000000000001";
const MIX_REC_B: &str = "aaaa0000-0000-4000-8000-000000000002";
const MIX_ARTIST: &str = "aaaa0000-0000-4000-8000-0000000000a1";

impl MixSources for FakeMix {
    fn reads_on(&self) -> bool {
        true
    }
    fn identity<'a>(&'a self, user_id: &'a str) -> BoxFuture<'a, Option<ListenBrainzCredentials>> {
        Box::pin(async move {
            matches!(user_id, "u-ada" | "u-tris").then(|| ListenBrainzCredentials {
                username: Some("ada".to_owned()),
                user_token: Some("token".to_owned()),
            })
        })
    }
    fn linked_users(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(vec!["u-ada".to_owned(), "u-tris".to_owned()]) })
    }
    fn recommendation_playlists<'a>(
        &'a self,
        _creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendationPlaylist>, String>> {
        Box::pin(async {
            Ok(vec![RecommendationPlaylist {
                playlist_id: "jams".to_owned(),
                source_patch: "weekly-jams".to_owned(),
                identifier: "https://listenbrainz.org/playlist/jams".to_owned(),
                date: days_ago(0),
            }])
        })
    }
    fn user_playlists<'a>(
        &'a self,
        _creds: &'a ListenBrainzCredentials,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<UserPlaylist>, droppedneedle_providers::ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn playlist<'a>(
        &'a self,
        _id: &'a str,
        _creds: &'a ListenBrainzCredentials,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<PlaylistPage>, droppedneedle_providers::ProviderError>> {
        let track = |title: &str, rec: &str, artists: &[&str]| RecommendationTrack {
            title: title.to_owned(),
            creator: "Band".to_owned(),
            album: format!("{title} LP"),
            recording_mbid: Some(rec.to_owned()),
            artist_mbids: artists.iter().map(|id| (*id).to_owned()).collect(),
            caa_release_mbid: None,
            duration_ms: None,
            release_group_mbid: None,
        };
        Box::pin(async move {
            Ok(Some(PlaylistPage {
                tracks: vec![
                    track("One", MIX_REC_A, &[]),
                    track("Two", MIX_REC_B, &[MIX_ARTIST]),
                ],
                ..PlaylistPage::default()
            }))
        })
    }
    fn recommended_recordings<'a>(
        &'a self,
        _creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendedRecording>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn recording_tracks<'a>(
        &'a self,
        _recs: &'a [String],
        _creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<HashMap<String, RecommendationTrack>, String>> {
        Box::pin(async { Ok(HashMap::new()) })
    }
    fn release_groups<'a>(
        &'a self,
        _recs: &'a [String],
        _creds: &'a ListenBrainzCredentials,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<HashMap<String, String>, droppedneedle_providers::ProviderError>>
    {
        Box::pin(async {
            Ok(HashMap::from([
                (MIX_REC_A.to_owned(), MBID_A.to_owned()),
                (MIX_REC_B.to_owned(), MBID_B.to_owned()),
            ]))
        })
    }
    fn similar_artists<'a>(
        &'a self,
        _user_id: &'a str,
        mbids: &'a [String],
        _limit: usize,
    ) -> BoxFuture<'a, Vec<Result<Vec<SimilarArtist>, String>>> {
        Box::pin(async move { mbids.iter().map(|_| Ok(Vec::new())).collect() })
    }
    fn top_recording<'a>(
        &'a self,
        _user_id: &'a str,
        _mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<TopRecording>, droppedneedle_providers::ProviderError>> {
        Box::pin(async { Ok(None) })
    }
}

/// Radiohead, Karma Police and OK Computer: the artist, recording and
/// album the recorded ListenBrainz answers are for.
const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const KARMA_POLICE: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";
const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";
/// Two artists labs finds like Radiohead, each with a top song of its own,
/// the album ListenBrainz places it on and that album's name.
const SIMILAR_TOPS: [(&str, &str, &str, &str); 2] = [
    (
        "ada7a83c-e3e1-40f1-93f9-3e73dbc9298a",
        "5e1a0000-0000-4000-8000-00000000000a",
        "a1b00000-0000-4000-8000-00000000000a",
        "Album A",
    ),
    (
        "f181961b-20f7-459e-89de-920ef03c7ed0",
        "5e1a0000-0000-4000-8000-00000000000b",
        "a1b00000-0000-4000-8000-00000000000b",
        "Album B",
    ),
];

/// The production Weekly Mix builder over `wire`, for Ada's own
/// ListenBrainz link, with its providers and the playlists it writes.
async fn live_mix(
    state: &RequestsState,
    db: &AcquireDb,
    wire: &Arc<droppedneedle_providers::test_support::ScriptedWire>,
) -> (
    droppedneedle_providers::Providers,
    PlaylistStore,
    Arc<PersonalMixBuilder>,
) {
    use droppedneedle_providers::listenbrainz::{DEFAULT_BASE_URL, LABS_BASE_URL};

    let providers = droppedneedle_providers::Providers::unpaced_at(
        wire.clone(),
        droppedneedle_providers::ProviderEndpoints {
            listenbrainz: DEFAULT_BASE_URL.to_owned(),
            listenbrainz_labs: LABS_BASE_URL.to_owned(),
            ..droppedneedle_providers::ProviderEndpoints::closed()
        },
    );
    let listening = ListeningStore::new(
        db.db().clone(),
        Arc::new(droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32]).unwrap()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    listening
        .save_listenbrainz("u-ada", "ada-lb", "ada-token")
        .await
        .expect("link");
    let dir = db.path().parent().expect("scratch dir").join("lb-settings");
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir).expect("settings");
    let playlists = PlaylistStore::new(CollectionsDb::new(db.db().clone(), db.clock().clone()));
    let builder = droppedneedle_acquire::requests::mix_sources::live_builder(
        state,
        &providers,
        listening,
        playlists.clone(),
        EventHub::new(),
        Arc::new(droppedneedle_catalog::discover::facts::KeptFacts::new(
            db.db().clone(),
            db.clock().clone(),
        )),
        settings.live(),
    );
    (providers, playlists, builder)
}

/// A linked person's Weekly Mix is topped up with the top song of each
/// artist similar to the ones in it, on the album ListenBrainz places that
/// song on, and no song twice. The similar artists are the kept list, read
/// earlier for an artist page with no one's token. ListenBrainz gives an
/// artist's top songs only to a linked account, so those reads and the
/// album lookup carry the person's own token; an artist's top albums are
/// never asked for. ListenBrainz's browser check page ends a top-up at once:
/// the mix is written with what was found so far. An unlinked person gets
/// no mix and nothing is sent.
#[tokio::test]
async fn a_weekly_mix_tops_up_with_the_persons_own_link() {
    use droppedneedle_providers::listenbrainz::DEFAULT_BASE_URL;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};

    let (state, db, _) = setup().await;
    let lb = |path: &str| format!("{DEFAULT_BASE_URL}/1/{path}");
    let wire = Arc::new(ScriptedWire::new());
    // The recording account has no recommended playlist, so these two
    // answers are written to the models' shape.
    let playlists = json!({"playlists": [{"playlist": {
        "identifier": "https://listenbrainz.org/playlist/jams",
        "date": days_ago(0),
        "extension": {"https://musicbrainz.org/doc/jspf#playlist": {"additional_metadata":
            {"algorithm_metadata": {"source_patch": "weekly-jams"}}}}}}]});
    let jams = json!({"playlist": {"title": "Weekly Jams", "track": [{
        "title": "Karma Police", "creator": "Radiohead", "album": "OK Computer",
        "identifier": [format!("https://musicbrainz.org/recording/{KARMA_POLICE}")],
        "extension": {"https://musicbrainz.org/doc/jspf#track": {"additional_metadata":
            {"artists": [{"artist_mbid": RADIOHEAD}]}}}}]}});
    wire.answer(
        &lb("user/ada-lb/playlists/recommendations"),
        200,
        &[],
        playlists.to_string(),
    );
    wire.answer(&lb("playlist/jams"), 200, &[], jams.to_string());
    // The recorded album lookup for Karma Police, with the similar artists'
    // songs added in its shape.
    let mut lookup: Value = serde_json::from_str(include_str!(
        "../fixtures/listenbrainz/recording_metadata_post.json"
    ))
    .unwrap();
    for (_, song, album, _) in SIMILAR_TOPS {
        let mut entry = lookup[KARMA_POLICE].clone();
        entry["release"]["release_group_mbid"] = json!(album);
        lookup[song] = entry;
    }
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &lb("metadata/recording/"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: lookup.to_string().into_bytes(),
        },
    );
    // Labs' list and the listener counts, written to the recorded shapes.
    let neighbours: Vec<Value> = SIMILAR_TOPS
        .iter()
        .enumerate()
        .map(|(at, (artist, ..))| {
            json!({"artist_mbid": artist, "name": format!("Like Radiohead {at}"),
                "score": 100 - at, "reference_mbid": RADIOHEAD})
        })
        .collect();
    wire.answer(
        &format!(
            "{}/similar-artists/json",
            droppedneedle_providers::listenbrainz::LABS_BASE_URL
        ),
        200,
        &[],
        Value::Array(neighbours).to_string(),
    );
    let counts: Vec<Value> = SIMILAR_TOPS
        .iter()
        .map(|(artist, ..)| {
            json!({"artist_mbid": artist, "total_listen_count": 5000, "total_user_count": 500})
        })
        .collect();
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &lb("popularity/artist"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: Value::Array(counts).to_string().into_bytes(),
        },
    );
    let top_songs = |artist: &str| lb(&format!("popularity/top-recordings-for-artist/{artist}"));
    let page = [("content-type", "text/html")];
    let check = "<title>Verifying your browser</title>";
    wire.answer(&top_songs(SIMILAR_TOPS[0].0), 200, &page, check);
    for (artist, song, _, release) in SIMILAR_TOPS {
        let top = json!([{"recording_name": format!("Song on {release}"),
            "artist_name": "Someone", "total_listen_count": 900, "recording_mbid": song,
            "release_name": release}]);
        wire.answer(&top_songs(artist), 200, &[], top.to_string());
        // ListenBrainz would answer the artist's top albums too; the mix
        // never asks for them.
        wire.answer(
            &lb(&format!(
                "popularity/top-release-groups-for-artist/{artist}"
            )),
            200,
            &[],
            include_str!("../fixtures/listenbrainz/top_release_groups_radiohead.json"),
        );
    }
    let (providers, playlists, builder) = live_mix(&state, &db, &wire).await;
    // The list an artist page kept: the mix reads kept lists only.
    droppedneedle_catalog::discover::listening::shared::similar_artists(
        &droppedneedle_catalog::discover::facts::KeptFacts::new(
            db.db().clone(),
            db.clock().clone(),
        ),
        &providers.listenbrainz,
        RADIOHEAD,
        10,
        droppedneedle_providers::RequestPriority::UserInitiated,
    )
    .await
    .expect("the artist page's similar artists");
    let counted = wire.sent().len();

    let short = builder.build_for_user("u-ada", false).await.unwrap();
    assert_eq!((short.track_count, short.skipped), (1, None));
    let last = wire.sent().pop().expect("a read");
    assert_eq!(
        last.url.as_str(),
        top_songs(SIMILAR_TOPS[0].0),
        "nothing is asked after the page"
    );
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    tokio::time::resume();

    let built = builder.build_for_user("u-ada", true).await.unwrap();
    assert_eq!(built.skipped, None);
    let entries = playlists
        .owned_by("u-ada")
        .tracks(&built.playlist_id.expect("mix playlist"))
        .await
        .unwrap();
    let mut placed: Vec<(Option<String>, Option<String>, String)> = entries
        .into_iter()
        .map(|entry| (entry.track_source_id, entry.album_id, entry.album_name))
        .collect();
    placed.sort();
    let mut expected = vec![(
        Some(KARMA_POLICE.to_owned()),
        Some(OK_COMPUTER.to_owned()),
        "OK Computer".to_owned(),
    )];
    for (_, song, album, release) in SIMILAR_TOPS {
        expected.push((
            Some(song.to_owned()),
            Some(album.to_owned()),
            release.to_owned(),
        ));
    }
    expected.sort();
    assert_eq!(
        placed, expected,
        "each song once, on the album its own lookup names"
    );

    let sent = wire.sent();
    let asked = |path: &str| {
        sent.iter()
            .filter(|sent| sent.url.path().contains(path))
            .collect::<Vec<_>>()
    };
    assert!(
        asked("top-release-groups-for-artist").is_empty(),
        "an artist's top albums are never asked for"
    );
    for sent in &sent[..counted] {
        assert!(
            sent.headers
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("authorization")),
            "{} carried a token",
            sent.url
        );
    }
    assert!(
        sent[counted..]
            .iter()
            .all(|sent| !sent.url.path().contains("similar-artists")
                && !sent.url.path().contains("popularity/artist")),
        "the mix reads the kept list and counts"
    );
    for read in ["top-recordings-for-artist", "metadata/recording"] {
        assert!(!asked(read).is_empty(), "{read} was asked");
        for sent in asked(read) {
            let token = sent
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .map(|(_, value)| value.as_str());
            assert_eq!(token, Some("Token ada-token"), "{}", sent.url);
        }
    }

    let unlinked = builder.build_for_user("u-bob", true).await.unwrap();
    assert_eq!(unlinked.skipped, Some(SkipReason::NotLinked));
    assert_eq!(wire.sent().len(), sent.len(), "nothing was sent for Bob");
}

/// A linked person's own ListenBrainz playlists, the ones they made and
/// the ones they edit, are listed with their own token (deduplicated across
/// lists by lowercase id) and imported with songs in order, normalized MBIDs,
/// malformed recording URIs skipped, and library copies linked immediately.
/// Re-importing replaces entries in place while preserving the playlist id
/// and custom name, and upstream 404/401/429 failures leave existing entries
/// intact with typed status and Retry-After propagation.
#[tokio::test]
async fn a_listenbrainz_playlist_is_imported_once_with_its_songs() {
    use droppedneedle_providers::listenbrainz::DEFAULT_BASE_URL;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};

    const ROAD_TRIP: &str = "11111111-1111-4111-8111-111111111111";
    const BAND_NIGHT: &str = "22222222-2222-4222-8222-222222222222";
    const UNPLACED: &str = "33333333-3333-4333-8333-333333333333";
    let (state, db, _) = setup().await;
    let lb = |path: &str| format!("{DEFAULT_BASE_URL}/1/{path}");
    let wire = Arc::new(ScriptedWire::new());
    let list = |entries: &[(&str, &str, &str)]| {
        let playlists: Vec<Value> = entries
            .iter()
            .map(|(id, title, creator)| {
                json!({"playlist": {
                    "identifier": format!("https://listenbrainz.org/playlist/{id}"),
                    "title": title, "creator": creator, "track": []}})
            })
            .collect();
        json!({"count": 100, "offset": 0, "playlist_count": playlists.len(), "playlists": playlists})
            .to_string()
    };
    // Seed a local library copy of Karma Police so we verify immediate linking on import.
    db.write("test.lb_owned_karma_police", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
               updated_at) VALUES ('ar-rh', 'Radiohead', 'radiohead', 'group', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_id, grouping_source, created_at, updated_at) \
               VALUES ('al-okc', 'r1', 'g-okc', 'OK Computer', 'ok computer', 'ar-rh', \
               'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
               album_title, album_title_folded, file_format, ingest_source, imported_at, \
               membership_source, embedded_release_group_mbid, embedded_recording_mbid) \
               VALUES ('t-karma', 'al-okc', 'r1', '/m/karma.flac', 'karma.flac', 'h-karma', 1, 0, \
               's', 'Karma Police', 'karma police', 'OK Computer', 'ok computer', 'flac', 'scan', \
               0, 'automatic', '{OK_COMPUTER}', '{KARMA_POLICE}');"
        ))?;
        Ok(())
    })
    .await
    .expect("seed local track");
    let road_trip_upper = ROAD_TRIP.to_ascii_uppercase();
    // Duplicate playlist_id across own and collaborator lists (different case) must dedupe
    // keeping the first occurrence.
    wire.answer(
        &lb("user/ada-lb/playlists"),
        200,
        &[],
        list(&[(ROAD_TRIP, "Road trip", "ada-lb")]),
    );
    wire.answer(
        &lb("user/ada-lb/playlists/collaborator"),
        200,
        &[],
        list(&[
            (&road_trip_upper, "Road trip duplicate", "other"),
            (BAND_NIGHT, "Band night", "someone"),
        ]),
    );
    let road_trip = json!({"playlist": {"title": " Road trip ", "creator": "ada-lb", "track": [
        {"title": "Karma Police", "creator": "Radiohead", "album": "OK Computer",
         "duration": 264_000,
         "identifier": [format!("https://musicbrainz.org/recording/{}", KARMA_POLICE.to_ascii_uppercase())],
         "extension": {"https://musicbrainz.org/doc/jspf#track": {"additional_metadata":
             {"artists": [{"artist_mbid": RADIOHEAD.to_ascii_uppercase()}]}}}},
        {"title": "Somewhere", "creator": "Someone",
         "identifier": [format!("https://musicbrainz.org/recording/{UNPLACED}")]},
        {"title": "Mystery", "creator": "Unknown",
         "identifier": ["https://musicbrainz.org/recording/not-a-valid-mbid"]}]}});
    let updated_road_trip = json!({"playlist": {"title": "Road trip v2", "creator": "ada-lb", "track": [
        {"title": "Somewhere", "creator": "Someone",
         "identifier": [format!("https://musicbrainz.org/recording/{UNPLACED}")]},
        {"title": "Karma Police", "creator": "Radiohead", "album": "OK Computer",
         "identifier": [format!("https://musicbrainz.org/recording/{KARMA_POLICE}")]}]}});
    // ScriptedWire pops while len > 1 and repeats the last item, so queue
    // all sequential answers for ROAD_TRIP up front:
    // 1) initial import, 2) updated re-import, 3) 404 missing/private, 4) 401 revoked token.
    wire.answer(
        &lb(&format!("playlist/{ROAD_TRIP}")),
        200,
        &[],
        road_trip.to_string(),
    );
    wire.answer(
        &lb(&format!("playlist/{ROAD_TRIP}")),
        200,
        &[],
        updated_road_trip.to_string(),
    );
    wire.answer(&lb(&format!("playlist/{ROAD_TRIP}")), 404, &[], "");
    wire.answer(&lb(&format!("playlist/{ROAD_TRIP}")), 401, &[], "");
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &lb("metadata/recording/"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: include_bytes!("../fixtures/listenbrainz/recording_metadata_post.json").to_vec(),
        },
    );
    let (_, playlists, builder) = live_mix(&state, &db, &wire).await;
    let mix = MixRoutes {
        requests: state.clone(),
        mixer: builder,
    };
    let ada = Some(("u-ada", Role::User, "Ada"));
    let listing = "/api/v3/acquire/listenbrainz/playlists";

    let (status, listed) = call_mix(&mix, Method::GET, listing, ada, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["playlists"],
        json!([
            {"id": ROAD_TRIP, "title": "Road trip", "creator": "ada-lb", "imported_as": null},
            {"id": BAND_NIGHT, "title": "Band night", "creator": "someone", "imported_as": null},
        ]),
        "duplicate playlist_id across lists must be deduplicated keeping first occurrence"
    );
    let import = |id: &str| format!("{listing}/{id}/import");
    // Pass uppercase playlist id to verify lowercasing before wire call and source_ref lookup.
    let (status, made) = call_mix(&mix, Method::POST, &import(&road_trip_upper), ada, None).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id = made["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    let entries = playlists.owned_by("u-ada").tracks(&id).await.unwrap();
    let songs: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry.track_name.as_str(),
                entry.recording_mbid.as_deref(),
                entry.album_id.as_deref(),
                entry.artist_id.as_deref(),
                entry.library_file_id.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        songs,
        [
            (
                "Karma Police",
                Some(KARMA_POLICE),
                Some(OK_COMPUTER),
                Some(RADIOHEAD),
                Some("t-karma"),
            ),
            ("Somewhere", Some(UNPLACED), None, None, None),
            ("Mystery", None, None, None, None),
        ],
        "in order, with normalized MBIDs, malformed URI skipped, and owned song linked immediately"
    );
    let sent = wire.sent();
    for sent in &sent {
        let token = sent
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str());
        assert_eq!(token, Some("Token ada-token"), "{}", sent.url);
    }
    let metadata_post = sent
        .iter()
        .find(|req| req.url.path().ends_with("/1/metadata/recording/"))
        .expect("recording metadata lookup sent");
    let droppedneedle_providers::executor::Body::Json(metadata_bytes) = &metadata_post.body else {
        panic!("expected json body, got {:?}", metadata_post.body);
    };
    let metadata_body: Value = serde_json::from_slice(metadata_bytes).expect("json body");
    assert_eq!(
        metadata_body["recording_mbids"],
        json!([UNPLACED, KARMA_POLICE]),
        "malformed JSPF recording URI must be filtered out before ListenBrainz batch lookup"
    );

    // Rename playlist locally, then re-import in place with updated tracks:
    // keeps playlist id and custom name, replaces tracks in order, and links library copies.
    playlists
        .owned_by("u-ada")
        .rename(&id, "My Custom Name")
        .await
        .expect("rename");
    let (status, again) = call_mix(&mix, Method::POST, &import(ROAD_TRIP), ada, None).await;
    assert_eq!(
        (status, &again["playlist_id"]),
        (StatusCode::OK, &json!(id)),
        "re-import preserves existing playlist id"
    );
    let renamed = playlists
        .owned_by("u-ada")
        .get(&id)
        .await
        .unwrap()
        .expect("playlist detail");
    assert_eq!(
        renamed.name, "My Custom Name",
        "re-import preserves custom playlist name"
    );
    let updated_entries = playlists.owned_by("u-ada").tracks(&id).await.unwrap();
    let updated_songs: Vec<_> = updated_entries
        .iter()
        .map(|entry| (entry.track_name.as_str(), entry.library_file_id.as_deref()))
        .collect();
    assert_eq!(
        updated_songs,
        [("Somewhere", None), ("Karma Police", Some("t-karma"))],
        "re-import replaces entries in place and links library copies"
    );

    // 404 on Re-import returns 400 and never wipes the existing playlist.
    let (status, missing) = call_mix(&mix, Method::POST, &import(ROAD_TRIP), ada, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(
        playlists.owned_by("u-ada").tracks(&id).await.unwrap().len(),
        2,
        "404 on re-import must not wipe existing tracks"
    );

    // List now reports imported_as for ROAD_TRIP.
    let (_, listed) = call_mix(&mix, Method::GET, listing, ada, None).await;
    assert_eq!(listed["playlists"][0]["imported_as"], json!(id));

    let bob = Some(("u-bob", Role::User, "Bob"));
    let (status, refused) = call_mix(&mix, Method::GET, listing, bob, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, refused) = call_mix(&mix, Method::POST, &import("not-an-id"), ada, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // 401 revoked token maps distinctly to 409 CONFLICT (not 503) and preserves existing playlist.
    let (status, revoked) = call_mix(&mix, Method::POST, &import(ROAD_TRIP), ada, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{revoked}");
    assert_eq!(
        playlists.owned_by("u-ada").tracks(&id).await.unwrap().len(),
        2,
        "401 on re-import must not wipe existing tracks"
    );

    // 429 rate limited propagates retry_after into Unavailable::Provider (503).
    wire.answer(
        &lb(&format!("playlist/{BAND_NIGHT}")),
        429,
        &[("retry-after", "17")],
        "",
    );
    let err = mix
        .mixer
        .import_listenbrainz_playlist("u-ada", BAND_NIGHT)
        .await
        .expect_err("429 must fail");
    let api_err = droppedneedle_kernel::error::ApiError::from(err);
    assert_eq!(api_err.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(api_err.code(), "PROVIDER_UNAVAILABLE");
    let response = axum::response::IntoResponse::into_response(api_err);
    let fault = response
        .extensions()
        .get::<droppedneedle_kernel::error::Fault>()
        .expect("fault extension");
    assert_eq!(
        fault.unavailable(),
        Some(droppedneedle_kernel::error::Unavailable::Provider {
            provider: "listenbrainz",
            retry_after: Some(17),
        })
    );
}

/// With no playlist of this week listed, only old ones, the Weekly Mix is
/// dealt from the recordings ListenBrainz recommends: songs the person
/// knows, then songs they never heard, which fill the mix when they know
/// few, at most two by one artist and none by an artist they hid. One heard in the last 60 days, or at a time that
/// does not read, is never even looked up. A failed read deals nothing and
/// says ListenBrainz was not read, not that it has nothing; the last mix
/// stays either way.
#[tokio::test]
async fn a_weekly_mix_without_this_weeks_playlists_deals_the_recommendations() {
    use droppedneedle_providers::executor::{Body, Method as WireMethod};
    use droppedneedle_providers::listenbrainz::DEFAULT_BASE_URL;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};

    let (state, db, _) = setup().await;
    let lb = |path: &str| format!("{DEFAULT_BASE_URL}/1/{path}");
    let wire = Arc::new(ScriptedWire::new());
    // Four builds with last month's playlist still listed, the third with
    // many recommended and the fourth with nothing; one with this week's, which does not read; and
    // one whose list is ListenBrainz's browser check page.
    let listed = |id: &str, days: i64| {
        json!({"playlists": [{"playlist": {
            "identifier": format!("https://listenbrainz.org/playlist/{id}"),
            "date": days_ago(days),
            "extension": {"https://musicbrainz.org/doc/jspf#playlist": {"additional_metadata":
                {"algorithm_metadata": {"source_patch": "weekly-jams"}}}}}}]})
        .to_string()
    };
    for (kind, list) in [
        ("application/json", listed("old-jams", 30)),
        ("application/json", listed("old-jams", 30)),
        ("application/json", listed("old-jams", 30)),
        ("application/json", listed("old-jams", 30)),
        ("application/json", listed("jams", 1)),
        (
            "text/html",
            "<title>Verifying your browser</title>".to_owned(),
        ),
    ] {
        let path = "user/ada-lb/playlists/recommendations";
        wire.answer(&lb(path), 200, &[("content-type", kind)], list);
    }
    let old_jams = json!({"playlist": {"title": "Weekly Jams", "track": [{
        "title": "Level 5", "creator": "King Gizzard & the Lizard Wizard",
        "identifier": ["https://musicbrainz.org/recording/d54fa3ef-0541-4587-9e1a-e83a53e12d7c"]}]}});
    wire.answer(&lb("playlist/old-jams"), 200, &[], old_jams.to_string());
    wire.answer(&lb("playlist/jams"), 403, &[], "");
    let mut recommended: Value = serde_json::from_str(include_str!(
        "../fixtures/listenbrainz/recording_recommendations_user.json"
    ))
    .unwrap();
    let rows = &mut recommended["payload"]["mbids"];
    rows[3]["latest_listened_at"] = json!(days_ago(1));
    rows[5]["latest_listened_at"] = json!("last spring");
    let recommended = recommended.to_string();
    // Four known songs by two artists, then 400 never heard by 200 others.
    let id = |kind: u32, n: u32| format!("{kind:08x}-0000-4000-8000-{n:012x}");
    let (mut rows, mut songs_of_many) = (Vec::new(), serde_json::Map::new());
    for n in 0..404 {
        let heard = (n < 4).then(|| days_ago(90));
        rows.push(json!({"recording_mbid": id(1, n), "latest_listened_at": heard, "score": 0.5}));
        let song = json!({
            "recording": {"name": if n < 4 { "known" } else { "new" }},
            "artist": {"name": "A", "artists": [{"artist_mbid": id(2, n / 2)}]},
            "release": {"name": "R", "release_group_mbid": id(3, n)},
        });
        songs_of_many.insert(id(1, n), song);
    }
    let many = json!({"payload": {"mbids": rows}}).to_string();
    for (status, rows) in [
        (200, &*recommended),
        (200, &*recommended),
        (200, &*many),
        (204, ""),
    ] {
        let path = "cf/recommendation/user/ada-lb/recording";
        wire.answer(&lb(path), status, &[], rows);
    }
    let few = include_str!("../fixtures/listenbrainz/recording_metadata_artist_post.json");
    for body in [few, few, &Value::Object(songs_of_many).to_string()] {
        wire.on(
            WireMethod::Post,
            &lb("metadata/recording/"),
            Scripted::Answer {
                status: 200,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            },
        );
    }
    let (_, playlists, builder) = live_mix(&state, &db, &wire).await;
    let songs = || async {
        let mine = playlists.owned_by("u-ada");
        let mix = mine.find_by_source("personal-mix:u-ada").await.unwrap();
        let entries = mine.tracks(&mix.expect("mix playlist")).await.unwrap();
        entries
            .into_iter()
            .map(|entry| entry.track_name)
            .collect::<Vec<_>>()
    };

    let built = builder.build_for_user("u-ada", true).await.unwrap();
    assert_eq!(built.skipped, None);
    let dealt = songs().await;
    assert_eq!(dealt.len(), 3, "{dealt:?}");
    let known: HashSet<&str> = dealt[..2].iter().map(String::as_str).collect();
    assert_eq!(known, HashSet::from(["Sarniezz", "Angor"]));
    assert_eq!(
        dealt[2..],
        ["Sapience"],
        "the new song by the artist of the two known ones is a third"
    );
    let lookups: Vec<Value> = wire
        .sent()
        .iter()
        .filter_map(|sent| match &sent.body {
            Body::Json(body) => Some(serde_json::from_slice(body).unwrap()),
            _ => None,
        })
        .collect();
    assert_eq!(
        lookups,
        [json!({
            "recording_mbids": [
                "2456f690-add7-467f-9ca7-4669dd923b54",
                "729a06c4-cd63-497e-ab6f-80ffc02e8956",
                "c1f8c611-e808-4f57-be01-c74996686822",
                "d54fa3ef-0541-4587-9e1a-e83a53e12d7c",
            ],
            "inc": "artist release",
        })]
    );

    db.write("test.mix_feedback", |tx| {
        tx.execute_batch(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
             created_at) VALUES ('u-ada', 'artist', '5fd29907-c3c5-4b1d-a799-7cf9bbd288fc', \
             'not_artist', 1)",
        )?;
        Ok(())
    })
    .await
    .expect("feedback row");
    builder.build_for_user("u-ada", true).await.unwrap();
    assert_eq!(songs().await, ["Sapience"], "the hidden artist is left out");

    let sent = wire.sent().len();
    builder.build_for_user("u-ada", true).await.unwrap();
    let dealt = songs().await;
    assert_eq!((dealt.len(), &*dealt[3], &*dealt[4]), (100, "known", "new"));
    let sent = wire.sent().split_off(sent);
    let paths: Vec<&str> = sent.iter().map(|sent| sent.url.path()).collect();
    assert_eq!(
        paths,
        [
            "/1/user/ada-lb/playlists/recommendations",
            "/1/cf/recommendation/user/ada-lb/recording",
            "/1/metadata/recording/",
        ],
        "one lookup, and nothing left to top up"
    );
    let Body::Json(lookup) = &sent[2].body else {
        panic!("the lookup sends JSON");
    };
    let lookup: Value = serde_json::from_slice(lookup).unwrap();
    assert_eq!(lookup["recording_mbids"].as_array().unwrap().len(), 300);

    for (case, reason) in [
        ("nothing is recommended", SkipReason::NoTracks),
        (
            "this week's playlist fails",
            SkipReason::ListenBrainzUnavailable,
        ),
        ("the list is a page", SkipReason::ListenBrainzUnavailable),
    ] {
        let failed = builder.build_for_user("u-ada", true).await.unwrap();
        assert_eq!(failed.skipped, Some(reason), "{case}");
        assert_eq!(songs().await, dealt, "{case}: the last mix stays");
    }
    let asked: Vec<_> = wire
        .sent()
        .iter()
        .filter(|sent| sent.url.path().contains("/cf/recommendation/"))
        .map(|sent| sent.query("count"))
        .collect();
    let once = Some("1000".to_owned());
    assert_eq!(asked, vec![once; 4], "a failed read never starts a deal");
}

// History pages; a user hides a row from their own view while an admin
// deletes it, a rejected row included, `status=reimportable` lists only the
// failed requests whose download kept its files, and an admin's `requester`
// splits rows by primary owner before counting and paging. The last two are
// for an admin only.
#[tokio::test]
async fn history_pages_hides_and_lists_reimportable() {
    let case = "pages and clears";
    let (state, _db, dispatch) = setup().await;
    for mbid in [MBID_A, MBID_B, MBID_C] {
        ask(&state, TRUSTED, mbid).await;
    }
    ask(&state, BOB, MBID_A).await;
    let tasks = dispatch.take_calls().await;
    assert_eq!(tasks.len(), 3, "{case}");
    for task in &tasks {
        dispatch.land(&task.id).await;
    }
    let (_, page) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history?page=2&page_size=2",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(page["total"], 3, "{case}");
    assert_eq!(page["total_pages"], 2, "{case}");
    assert_eq!(page["items"].as_array().unwrap().len(), 1, "{case}");

    let clear = format!("/api/v3/requests/history/{MBID_A}");
    assert_eq!(
        call(&state, Method::DELETE, &clear, Some(ADA), None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "{case}"
    );
    assert_eq!(
        call(&state, Method::DELETE, &clear, Some(BOB), None)
            .await
            .1["success"],
        true,
        "{case}"
    );
    let (_, bobs) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(bobs["total"], 0, "{case}: hidden from Bob only");
    let (_, owners) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(owners["total"], 3, "{case}");
    call(&state, Method::DELETE, &clear, Some(ADMIN), None).await;
    let (_, owners) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(owners["total"], 2, "{case}");

    // A rejected request clears like a failed or cancelled one.
    let case = "rejected";
    let (state, _db, _dispatch) = setup().await;
    ask(&state, ADA, MBID_B).await;
    let reject = format!("/api/v3/requests/approvals/{MBID_B}/reject");
    call(&state, Method::POST, &reject, Some(ADMIN), None).await;
    let clear = format!("/api/v3/requests/history/{MBID_B}");
    let (_, cleared) = call(&state, Method::DELETE, &clear, Some(ADA), None).await;
    assert_eq!(cleared["success"], true, "{case}: {cleared}");
    let (_, adas) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(adas["total"], 0, "{case}: hidden from Ada");
    let (_, cleared) = call(&state, Method::DELETE, &clear, Some(ADMIN), None).await;
    assert_eq!(cleared["success"], true, "{case}: {cleared}");
    let row = state.store.get(RequestKind::Album, MBID_B).await.unwrap();
    assert!(row.is_none(), "{case}: an admin deletes it");

    let case = "reimportable";
    let (state, _db, dispatch) = setup().await;
    for mbid in [MBID_A, MBID_B] {
        ask(&state, TRUSTED, mbid).await;
    }
    let kept = dispatch.task(1);
    let bare = dispatch.task(2);
    let attempt_task = kept.clone();
    dispatch
        .dispatch
        .journal()
        .run("test.attempt", move |store| {
            store.insert_attempt(
                "kept-a0",
                &attempt_task,
                "soulseek",
                0,
                "",
                r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#,
                AttemptState::Preserved,
                1_700_000_000.0,
            )
        })
        .await
        .expect("attempt recorded");
    dispatch.fail(&kept).await;
    dispatch.fail(&bare).await;

    let uri = "/api/v3/requests/history?status=reimportable";
    let (status, body) = call(&state, Method::GET, uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    assert_eq!(body["total"], 1, "{case}: {body}");
    assert_eq!(body["items"][0]["musicbrainz_id"], MBID_A, "{case}");
    assert_eq!(body["items"][0]["can_reimport"], true, "{case}");

    let (status, body) = call(&state, Method::GET, uri, Some(TRUSTED), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");

    // A co-request never makes a row the admin's, and a row whose owner was
    // deleted belongs to the other users.
    let case = "requester";
    let (state, db, dispatch) = setup().await;
    const GONE: Who = ("u-gone", Role::Trusted, "Gone");
    db.add_user(GONE.0, GONE.2, "trusted")
        .await
        .expect("user row");
    ask(&state, ADMIN, MBID_A).await;
    ask(&state, TRUSTED, MBID_B).await;
    ask(&state, GONE, MBID_C).await;
    for who in [ADMIN, BOB] {
        ask(&state, who, MBID_B).await;
    }
    let tasks = dispatch.take_calls().await;
    assert_eq!(tasks.len(), 3, "{case}");
    for task in &tasks {
        dispatch.land(&task.id).await;
    }
    db.write("test.delete_gone", |tx| {
        tx.execute(
            "DELETE FROM auth_users WHERE id = 'u-gone'",
            rusqlite::params![],
        )?;
        Ok(())
    })
    .await
    .expect("account deleted");

    let history = "/api/v3/requests/history?status=imported&page_size=1";
    let (status, body) = call(
        &state,
        Method::GET,
        &format!("{history}&requester=unknown"),
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
    for (requester, expected) in [
        ("mine", vec![(MBID_A, json!(ADMIN.0))]),
        (
            "others",
            vec![(MBID_B, json!(TRUSTED.0)), (MBID_C, Value::Null)],
        ),
    ] {
        let mut rows = Vec::new();
        for page in 1..=expected.len() {
            let uri = format!("{history}&requester={requester}&page={page}");
            let (status, body) = call(&state, Method::GET, &uri, Some(ADMIN), None).await;
            assert_eq!(status, StatusCode::OK, "{case} {requester}: {body}");
            assert_eq!(body["total"], expected.len(), "{case} {requester}: {body}");
            assert_eq!(body["total_pages"], expected.len(), "{case} {requester}");
            let item = &body["items"][0];
            let mbid = item["musicbrainz_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            rows.push((mbid, item["user_id"].clone()));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(mbid, owner)| (mbid.to_owned(), owner))
            .collect();
        assert_eq!(rows, expected, "{case} {requester}");
        for who in [BOB, TRUSTED] {
            let uri = format!("{history}&requester={requester}");
            let (status, body) = call(&state, Method::GET, &uri, Some(who), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{case} {}: {body}", who.2);
        }
    }
    let (_, bobs) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(bobs["total"], 1, "{case}: Bob still sees his co-request");
    assert_eq!(bobs["items"][0]["musicbrainz_id"], MBID_B, "{case}");
}

// Startup recovery finishes an interrupted cancel and dispatches an
// approved row whose task never got linked.
#[tokio::test]
async fn recovery_finishes_cancels_and_dispatches() {
    let (state, _db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    // An owner cancel cut off after the row moved to `cancelling`.
    state
        .store
        .prepare_requester_cancel(RequestKind::Album, MBID_A, "u-tris", 1_700_000_000, false)
        .await
        .unwrap();
    // An approval whose dispatch never happened.
    ask(&state, ADA, MBID_B).await;
    let row = state
        .store
        .get(RequestKind::Album, MBID_B)
        .await
        .unwrap()
        .unwrap();
    state
        .store
        .claim_approval(
            RequestKind::Album,
            MBID_B,
            droppedneedle_acquire::requests::ledger::RequestStatus::Pending,
            None,
            1_700_000_000,
            row.generation,
        )
        .await
        .unwrap();
    dispatch.take_calls().await;

    let report = RequestsService::new(&state).recover().await.unwrap();
    assert_eq!((report.cancelled, report.redispatched), (1, 1));
    let first = dispatch.task(1);
    assert_eq!(dispatch.take_cancels(), vec![first.clone()]);
    assert_eq!(
        dispatch
            .dispatch
            .task(&first)
            .await
            .unwrap()
            .map(|task| task.status),
        Some(TaskStatus::Cancelled)
    );
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].user_id, "u-ada");
    let row = state
        .store
        .get(RequestKind::Album, MBID_B)
        .await
        .unwrap()
        .unwrap();
    assert!(row.task_id.is_some(), "the new task is linked");
}

/// An album or track ask whose download cannot be queued because the
/// database is busy is never failed: the row waits, and the next pass of
/// waiting requests starts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_database_leaves_an_ask_waiting_until_the_next_pass() {
    use droppedneedle_acquire::downloads::journal::Journal;
    use droppedneedle_kernel::db::{DbConfig, DbError, Lane, LaneLimits, open_runtime};

    let (state, _db, dispatch) = setup().await;
    // A download journal whose writer is held, so a dispatch hears busy.
    let dir = crate::common::ScratchDir::new("requests-busy-dispatch");
    let path = dir.join("journal.db");
    crate::common::migrated_db(&path);
    let runtime = open_runtime(
        &DbConfig::new(
            &path,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
        .with_lane_limits(LaneLimits {
            foreground_wait: std::time::Duration::from_millis(200),
            watch_tick: std::time::Duration::from_millis(10),
            ..LaneLimits::default()
        }),
    )
    .await
    .expect("runtime opens");
    let held = AcquireDb::new(
        runtime.db().clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings open");
    let busy = Arc::new(DownloadDispatch::new(
        Arc::new(Journal::new(held, crate::common::bundles::quiet_ticks())),
        Arc::new(droppedneedle_kernel::ids::UuidGenerator),
        settings.live(),
    ));
    let busy_state = RequestsState {
        dispatch: busy,
        ..state.clone()
    };
    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let writer = {
        let db = runtime.db().clone();
        std::thread::spawn(move || {
            let _ = db.write_blocking(Lane::Foreground, "test.hold", |_| {
                let _ = entered.send(());
                let _ = release.recv();
                Ok::<_, DbError>(())
            });
        })
    };
    inside
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the writer is held");

    let (status, body) = ask(&busy_state, TRUSTED, MBID_A).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");
    let (status, body) = call(
        &busy_state,
        Method::POST,
        "/api/v3/requests/tracks",
        Some(TRUSTED),
        Some(json!({
            "recording_mbid": MBID_B,
            "artist_name": "Artist",
            "track_title": "Song",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");
    drop(let_go);
    writer.join().expect("writer joins");
    for (kind, key) in [(RequestKind::Album, MBID_A), (RequestKind::Track, MBID_B)] {
        let row = state.store.get(kind, key).await.unwrap().unwrap();
        assert!(row.waits_for_quota(), "{kind:?} waits: {:?}", row.status);
    }

    let started = RequestsService::new(&state)
        .start_waiting(2_000_000_000)
        .await
        .unwrap();
    assert!(started.is_empty(), "no follow notice for a person's ask");
    assert_eq!(dispatch.take_calls().await.len(), 2);
    for (kind, key) in [(RequestKind::Album, MBID_A), (RequestKind::Track, MBID_B)] {
        let row = state.store.get(kind, key).await.unwrap().unwrap();
        assert_eq!(row.status.as_str(), "downloading", "{kind:?} started");
        assert!(row.task_id.is_some(), "{kind:?} is linked");
    }
    runtime.shutdown().await;
}

/// An album ask that names the edition its page showed is still fetched
/// in the library's chosen edition. While that edition does not read (a
/// busy database), the ask answers busy and stores nothing, so the named
/// edition never stands in for the chosen one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_edition_read_never_lets_the_asked_edition_stand_in() {
    use droppedneedle_kernel::db::{DbConfig, DbError, LaneLimits, open_runtime};

    const ASKED: &str = "22222222-2222-4222-8222-222222222222";
    const CHOSEN: &str = "33333333-3333-4333-8333-333333333333";
    let (mut state, _db, dispatch) = setup().await;
    // The library's database, with one reader, holding the chosen edition.
    let dir = crate::common::ScratchDir::new("requests-busy-edition");
    let path = dir.join("library.db");
    crate::common::migrated_db(&path);
    let mut config = DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(std::time::Duration::from_millis(200))
    .with_lane_limits(LaneLimits {
        watch_tick: std::time::Duration::from_millis(10),
        ..LaneLimits::default()
    });
    config.readers = 1;
    let runtime = open_runtime(&config).await.expect("runtime opens");
    let library = AcquireDb::new(
        runtime.db().clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    library
        .write("test.seed_edition", |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at,
                   updated_at) VALUES ('ar1', 'A', 'a', 'person', 0, 0);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, bit_rate, ingest_source,
                   imported_at, membership_source, availability)
                   VALUES ('tr1', 'al1', 'r1', 'a.mp3', 'a.mp3', 'h', 1, 0, 's', 'T', 't', 'T', 't',
                     'mp3', 320, 'scan', 0, 'automatic', 'indexed');
                 INSERT INTO local_album_external_identities (local_album_id, provider,
                   release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
                   VALUES ('al1', 'musicbrainz', '{MBID_A}', '{CHOSEN}', 'manual', 5, 1);"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
    state.library = library;
    let body = json!({
        "musicbrainz_id": MBID_A,
        "artist": "Artist",
        "album": "Album",
        "release_mbid": ASKED,
    });

    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let reader = {
        let db = runtime.db().clone();
        std::thread::spawn(move || {
            db.read_blocking("test.hold", move |_| {
                let _ = entered.send(());
                let _ = release.recv();
                Ok::<_, DbError>(())
            })
        })
    };
    inside
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the reader is held");
    let (status, answer) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(TRUSTED),
        Some(body.clone()),
    )
    .await;
    drop(let_go);
    reader
        .join()
        .expect("reader joins")
        .expect("held read ends");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert!(
        state
            .store
            .get(RequestKind::Album, MBID_A)
            .await
            .unwrap()
            .is_none(),
        "nothing is stored"
    );
    assert!(dispatch.take_calls().await.is_empty(), "nothing is queued");

    let (status, answer) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(TRUSTED),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].release_mbid.as_deref(), Some(CHOSEN));
    runtime.shutdown().await;
}

/// The library's plan for one album, scripted: track 1 kept, track 2
/// missing (held by "t2" when `complete`), track 3 kept and track 4 held
/// only by "t4v", another version of it.
struct PlannedEdition {
    complete: bool,
}

impl droppedneedle_library::edition::port::EditionPlans for PlannedEdition {
    fn group_plan<'a>(
        &'a self,
        _album_id: Option<&'a str>,
        _release_group_mbid: &'a str,
    ) -> droppedneedle_library::edition::port::BoxFuture<
        'a,
        Result<
            Option<droppedneedle_library::edition::plan::EditionPlan>,
            droppedneedle_library::jobs::models::OperationError,
        >,
    > {
        use droppedneedle_library::edition::plan::EditionFacts;
        use droppedneedle_library::edition::plan::EditionPlan;
        use droppedneedle_library::edition::plan::FileFate;
        use droppedneedle_library::edition::plan::PlanFile;
        use droppedneedle_library::edition::plan::PlanTrack;
        let track = |position: u32, file: Option<&str>| PlanTrack {
            disc: 1,
            position,
            title: format!("T{position}"),
            recording_mbid: format!("rec-{position}"),
            release_track_mbid: format!("rt-{position}"),
            length_ms: Some(200_000),
            local_track_id: file.map(str::to_owned),
        };
        let kept = |id: &str| PlanFile {
            local_track_id: id.to_owned(),
            title: String::new(),
            disc: 1,
            track: 0,
            length_ms: None,
            fate: FileFate::Keep,
            edition_track: None,
            note: None,
            suggested: None,
        };
        let two = self.complete.then_some("t2");
        let mut files = vec![kept("t1"), kept("t3")];
        files.extend(two.map(kept));
        files.push(PlanFile {
            fate: FileFate::OtherVersion,
            edition_track: Some((1, 4)),
            ..kept("t4v")
        });
        Box::pin(async move {
            Ok(Some(EditionPlan {
                local_album_id: "al1".into(),
                release_group_mbid: MBID_A.into(),
                release_mbid: "rel-1".into(),
                title: "Album".into(),
                artist_name: "Artist".into(),
                is_current: true,
                same_album: true,
                edition: EditionFacts::default(),
                tracks: vec![
                    track(1, Some("t1")),
                    track(2, two),
                    track(3, Some("t3")),
                    track(4, None),
                ],
                files,
            }))
        })
    }
}

/// The library album "al1" the edition tests plan from: one flac track and
/// one mp3 track, so the plan has a missing track and one below cutoff.
async fn seed_edition_album(db: &AcquireDb) {
    db.write("test.seed_library", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'A', 'a', 'person', 0, 0);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source, imported_at,
               membership_source)
               VALUES ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 1, 0, 's', 'T', 't', 'T',
                 't', 'flac', NULL, 'scan', 0, 'automatic'),
                      ('t3', 'al1', 'r1', '/m/3.mp3', '3.mp3', 'h3', 1, 0, 's', 'T', 't', 'T',
                 't', 'mp3', 128, 'scan', 0, 'automatic');",
        )?;
        Ok(())
    })
    .await
    .unwrap();
}

/// A state whose library plans album "al1" (see [`PlannedEdition`]), with
/// upgrades below lossless on.
async fn edition_setup() -> (RequestsState, AcquireDb, Downloads) {
    let (mut state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    state.edition_plans = Arc::new(PlannedEdition { complete: false });
    state.upgrade_policy = saved_policy(
        &db,
        DownloadPolicy {
            upgrade_allowed: true,
            quality_cutoff: "lossless".into(),
            ..DownloadPolicy::default()
        },
    );
    (state, db, dispatch)
}

// Which copy and release an edition fetch joins: the copy the album page
// shows, a copy a person picked, and with no plan the copy asked about.
#[tokio::test]
async fn a_fetch_joins_the_copy_the_album_page_shows() {
    // With two copies and no chosen release, a fetch with no album named
    // joins the copy the album page shows, on its release: here the newer
    // copy, the only one with files. A shown copy that names no release
    // gives no edition.
    let case = "shown copy";
    let (state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    let group = MBID_A.to_owned();
    let seed_group = group.clone();
    db.write("test.seed_copies", move |tx| {
        tx.execute_batch(&format!(
            "UPDATE local_albums SET created_at = 5, title = 'Shown', album_artist_name = 'A' WHERE id = 'al1';
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al0', 'r1', 'g0', 'Empty', 'empty', 'ar1', 'automatic', 0, 0);
             INSERT INTO local_album_external_identities (local_album_id, provider,
               release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
               VALUES ('al0', 'musicbrainz', '{seed_group}', 'rel-empty', 'automatic', 0, 1),
                      ('al1', 'musicbrainz', '{seed_group}', 'rel-shown', 'automatic', 0, 1);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let page = droppedneedle_catalog::metadata::library::LocalCatalog::new(db.db().clone())
        .album(&group)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.title, "Shown", "{case}");
    let edition = droppedneedle_acquire::edition::chosen_edition(db.db(), &group)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edition.release_mbid, "rel-shown", "{case}");
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    let planned = dispatch.take_calls().await[0]
        .planned_album
        .clone()
        .expect("a planned copy");
    assert_eq!(
        (planned.album_id.as_str(), planned.release_mbid.as_str()),
        ("al1", "rel-shown"),
        "{case}"
    );

    db.write("test.unmanaged", |tx| {
        tx.execute_batch(
            "UPDATE local_album_external_identities SET release_mbid = NULL \
             WHERE local_album_id = 'al1'",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        droppedneedle_acquire::edition::chosen_edition(db.db(), &group)
            .await
            .unwrap(),
        None,
        "{case}: another copy's release does not stand in"
    );

    // Two copies with files: the newer one a person picked is the one the
    // album page shows and a fetch joins.
    let case = "picked copy";
    let (state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    let group = MBID_A.to_owned();
    let seed_group = group.clone();
    db.write("test.seed_copies", move |tx| {
        tx.execute_batch(&format!(
            "UPDATE local_albums SET created_at = 5, title = 'Picked', album_artist_name = 'A'
               WHERE id = 'al1';
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, album_artist_name, created_at, updated_at)
               VALUES ('al0', 'r1', 'g0', 'Older', 'older', 'ar1', 'automatic', 'A', 0, 0);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, bit_rate, ingest_source, imported_at,
               membership_source)
               VALUES ('t0', 'al0', 'r1', '/m/0.flac', '0.flac', 'h0', 1, 0, 's', 'T', 't', 'T',
                 't', 'flac', NULL, 'scan', 0, 'automatic');
             INSERT INTO local_album_external_identities (local_album_id, provider,
               release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
               VALUES ('al0', 'musicbrainz', '{seed_group}', 'rel-older', 'automatic', 0, 1),
                      ('al1', 'musicbrainz', '{seed_group}', 'rel-picked', 'manual', 0, 1);"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
    let page = droppedneedle_catalog::metadata::library::LocalCatalog::new(db.db().clone())
        .album(&group)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.title, "Picked", "{case}");
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    let planned = dispatch.take_calls().await[0]
        .planned_album
        .clone()
        .expect("a planned copy");
    assert_eq!(planned.album_id, "al1", "{case}");

    // With no plan, "Get missing tracks" fetches the whole album for the copy
    // asked about, on the release its identity names.
    let case = "no plan";
    let (mut state, db, dispatch) = setup().await;
    let seed = format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
           VALUES ('ar1', 'A', 'a', 'person', 0, 0);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
           album_artist_id, grouping_source, created_at, updated_at)
           VALUES ('al1', 'r1', 'g', 'T', 't', 'ar1', 'automatic', 0, 0);
         UPDATE local_albums SET album_artist_name = 'A' WHERE id = 'al1';
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
           path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
           album_title, album_title_folded, file_format, bit_rate, ingest_source, imported_at,
           membership_source)
           VALUES ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 1, 0, 's', 'T', 't', 'T',
             't', 'flac', NULL, 'scan', 0, 'automatic');
         INSERT INTO local_album_external_identities (local_album_id, provider,
           release_group_mbid, release_mbid, decision_source, selected_at)
           VALUES ('al1', 'musicbrainz', '{MBID_A}', 'rel-x', 'automatic', 0);"
    );
    db.write("test.seed_library", move |tx| {
        tx.execute_batch(&seed)?;
        Ok(())
    })
    .await
    .unwrap();
    state.edition_plans = Arc::new(NoPlan);
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire?album_id=al1");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{case}: {body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{case}: {body}");
    assert_eq!(calls[0].release_mbid.as_deref(), Some("rel-x"), "{case}");
    assert_eq!(
        calls[0].planned_album,
        Some(PlannedAlbum {
            album_id: "al1".into(),
            release_mbid: "rel-x".into(),
            replace: Vec::new(),
        }),
        "{case}"
    );
}

// "Get missing" pressed by someone who has only part of the album asks for
// all of it for them; by someone who has none, it asks for nothing.
#[tokio::test]
async fn an_edition_fetch_makes_a_part_whole() {
    for (part, waits) in [(true, 1), (false, 0)] {
        let (mut state, db, dispatch) = setup().await;
        db.write("test.seed_part", move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                   updated_at) VALUES ('ar1', 'A', 'a', 'person', 0, 0);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                   created_at, updated_at)
                   VALUES ('al1', 'r1', 'g', 'T', 't', 'A', 'a', 'ar1', 'automatic', 0, 0);
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, ingest_source, imported_at,
                   membership_source)
                   VALUES ('t1', 'al1', 'r1', '1', '1', '1', 1, 0, 's', 'T', 't', 'T', 't',
                     'flac', 'scan', 0, 'automatic');
                 INSERT INTO local_album_external_identities (local_album_id, provider,
                   release_group_mbid, release_mbid, decision_source, selected_at)
                   VALUES ('al1', 'musicbrainz', '{MBID_A}', 'rel-x', 'automatic', 0);"
            ))?;
            if part {
                tx.execute_batch(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
                       VALUES ('u-tris', 'al1', 'added', 1);
                     INSERT INTO library_user_partial_albums (user_id, local_album_id)
                       VALUES ('u-tris', 'al1');",
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        state.edition_plans = Arc::new(NoPlan);
        let person = test_principal(TRUSTED.0, TRUSTED.1, "sess-test", SessionKind::Standard)
            .with_username_display(TRUSTED.2)
            .with_library(droppedneedle_auth::LibrarySetting::from_stored(
                droppedneedle_auth::LibraryMode::Own,
                false,
            ));
        let (status, body) = call_on(
            with_test_principal(router(&state), person),
            Method::POST,
            &format!("/api/v3/albums/{MBID_A}/edition/acquire?album_id=al1"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(dispatch.take_calls().await.len(), 1, "{body}");
        let found: Vec<i64> = db.db().column(
            "SELECT COUNT(*) FROM acquire_album_waits WHERE user_id = 'u-tris'",
            [],
        );
        assert_eq!(found, [waits], "has a part: {part}");
    }
}

// A removed album (no indexed files) neither pins a new request to its old
// edition nor takes the files an edition fetch gets.
#[tokio::test]
async fn a_removed_album_does_not_pin_a_new_request_or_planned_copy() {
    async fn seed_removed(db: &AcquireDb) {
        let group = MBID_A.to_owned();
        db.write("test.seed_removed", move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                   updated_at) VALUES ('ar1', 'A', 'a', 'person', 0, 0);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                   created_at, updated_at)
                   VALUES ('al1', 'r1', 'g', 'T', 't', 'A', 'a', 'ar1', 'automatic', 0, 0);
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, bit_rate, ingest_source,
                   imported_at, membership_source)
                   VALUES ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 1, 0, 's', 'T', 't',
                     'T', 't', 'flac', NULL, 'scan', 0, 'automatic');
                 INSERT INTO local_album_external_identities (local_album_id, provider,
                   release_group_mbid, release_mbid, decision_source, selected_at, row_revision)
                   VALUES ('al1', 'musicbrainz', '{group}', 'release-old', 'manual', 0, 1);
                 UPDATE local_tracks SET availability = 'missing' WHERE local_album_id = 'al1';"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
    }

    // No edition asked: the removed copy's old release does not stand in.
    let (state, db, dispatch) = setup().await;
    seed_removed(&db).await;
    let (status, body) = ask(&state, ADMIN, MBID_A).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{body}");
    assert_eq!(
        calls[0].release_mbid, None,
        "a removed album pins no release: {body}"
    );

    // An edition the page asked for is kept: the removed copy does not
    // overwrite it.
    const ASKED: &str = "44444444-4444-4444-8444-444444444444";
    let (state, db, dispatch) = setup().await;
    seed_removed(&db).await;
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(ADMIN),
        Some(json!({
            "musicbrainz_id": MBID_A,
            "artist": "Artist",
            "album": "Album",
            "release_mbid": ASKED,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{body}");
    assert_eq!(calls[0].release_mbid.as_deref(), Some(ASKED), "{body}");

    // "Get missing tracks" for the group opens no planned copy.
    let (state, db, dispatch) = setup().await;
    seed_removed(&db).await;
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{body}");
    assert_eq!(
        calls[0].planned_album, None,
        "the removed copy takes no files: {body}"
    );

    // Nor when the page names the removed copy by id.
    let (state, db, dispatch) = setup().await;
    seed_removed(&db).await;
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire?album_id=al1");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "{body}");
    assert_eq!(
        calls[0].planned_album, None,
        "the removed copy takes no files: {body}"
    );
}

// "Get missing tracks" for many albums asks each for its missing tracks
// alone, in a download of its own: not the owned track below the cutoff
// nor the track held in another version. An album already downloading is
// skipped.
#[tokio::test]
async fn many_albums_get_only_their_missing_tracks() {
    use droppedneedle_acquire::requests::missing_tracks::{
        MissingTracksAlbum, MissingTracksStatus,
    };
    use droppedneedle_acquire::requests::service::RequestsService;
    use droppedneedle_auth::Curator;

    let (state, _db, dispatch) = edition_setup().await;
    let curator = Curator::try_from(test_principal(
        ADMIN.0,
        ADMIN.1,
        "sess-test",
        SessionKind::Standard,
    ))
    .unwrap();
    let service = RequestsService::new(&state);
    let mut asked = Vec::new();
    for group in [MBID_A, MBID_B, MBID_A] {
        let album = MissingTracksAlbum {
            album_id: "al1".into(),
            release_group_mbid: group.into(),
        };
        let result = service.fetch_missing_tracks(&curator, &album).await;
        asked.push((result.status, result.requested));
    }
    assert_eq!(
        asked,
        vec![
            (MissingTracksStatus::Started, Some(1)),
            (MissingTracksStatus::Started, Some(1)),
            (MissingTracksStatus::AlreadyInProgress, None),
        ]
    );
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 2, "one download an album");
    for call in &calls {
        assert_eq!(call.wanted, vec![(1, 2)], "the missing track alone");
    }
}

// "Get missing tracks" sends one album download on the chosen edition for
// the missing track plus the owned track below the cutoff, and refuses a
// second while it runs. A track the copy holds in another version is
// asked for with "replace_versions" (on by default), naming the file it
// replaces, and never on a copy the app leaves alone.
#[tokio::test]
async fn edition_acquire_asks_once_for_missing_and_below_cutoff_tracks() {
    let (state, _db, dispatch) = edition_setup().await;
    let asked = format!("/api/v3/albums/{MBID_A}/edition/acquire?album_id=al1");
    let uri = format!("{asked}&replace_versions=false");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "started");
    assert_eq!(
        (&body["requested"], &body["upgrades"], &body["versions"]),
        (&json!(1), &json!(1), &json!(0))
    );
    let calls = dispatch.take_calls().await;
    assert_eq!(calls.len(), 1, "one download for the album");
    assert_eq!(calls[0].release_mbid.as_deref(), Some("rel-1"));
    assert_eq!(calls[0].wanted, vec![(1, 2), (1, 3)], "your version stays");
    assert_eq!(
        calls[0].planned_album,
        Some(PlannedAlbum {
            album_id: "al1".into(),
            release_mbid: "rel-1".into(),
            replace: Vec::new(),
        }),
        "the files join the copy the plan was for"
    );

    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "already_in_progress");
    assert!(dispatch.take_calls().await.is_empty(), "never two at once");

    // "replace_versions" is on when not given.
    let replacing = asked;
    let (state, _db, dispatch) = edition_setup().await;
    let (status, body) = call(&state, Method::POST, &replacing, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["requested"], &body["upgrades"], &body["versions"]),
        (&json!(1), &json!(1), &json!(1))
    );
    assert_eq!(
        body["message"],
        "Downloading the 1 missing track of this edition and 1 in this edition's version."
    );
    let calls = dispatch.take_calls().await;
    assert_eq!(calls[0].wanted, vec![(1, 2), (1, 3), (1, 4)]);
    assert_eq!(
        calls[0]
            .planned_album
            .as_ref()
            .map(|planned| planned.replace.clone()),
        Some(vec![ReplaceVersion {
            release_track_mbid: "rt-4".into(),
            local_track_id: "t4v".into(),
        }])
    );

    // A person's "leave unmanaged" keeps their version.
    let (state, db, dispatch) = edition_setup().await;
    db.write("test.exclude", |tx| {
        tx.execute_batch(
            "INSERT INTO library_management_exclusions (local_album_id, reason, \
             excluded_by_user_id, excluded_at) VALUES ('al1', 'mine', 'u-root', 0);",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (status, body) = call(&state, Method::POST, &replacing, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["versions"], json!(0));
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.ends_with(
                "Your own versions stay, because this \
                 album's files are left as they are."
            )),
        "{body}"
    );
    assert_eq!(dispatch.take_calls().await[0].wanted, vec![(1, 2), (1, 3)]);

    // Only a version left, not asked for (upgrades off).
    let (mut state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    state.edition_plans = Arc::new(PlannedEdition { complete: true });
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "already_complete", "{body}");
    assert_eq!(
        body["message"],
        "Every track of this edition is in your library, 1 of them in another version."
    );
    assert!(dispatch.take_calls().await.is_empty());
}

/// The library's plan, unavailable (MusicBrainz down).
struct NoPlan;

impl droppedneedle_library::edition::port::EditionPlans for NoPlan {
    fn group_plan<'a>(
        &'a self,
        _album_id: Option<&'a str>,
        _release_group_mbid: &'a str,
    ) -> droppedneedle_library::edition::port::BoxFuture<
        'a,
        Result<
            Option<droppedneedle_library::edition::plan::EditionPlan>,
            droppedneedle_library::jobs::models::OperationError,
        >,
    > {
        Box::pin(async {
            Err(
                droppedneedle_library::jobs::models::OperationError::Unavailable(
                    "MusicBrainz is down".into(),
                ),
            )
        })
    }
}

// With no download source set up, "Get missing tracks" is held like any
// request: the download is queued for the worker, which waits for a source,
// and the answer says so. It is not refused.
#[tokio::test]
async fn edition_acquire_is_held_while_no_source_is_ready() {
    let (mut state, db, dispatch) = setup().await;
    seed_edition_album(&db).await;
    state.edition_plans = Arc::new(PlannedEdition { complete: false });
    let staging = crate::common::ScratchDir::new("edition-held");
    // Sources read from settings where none is set up.
    let settings = droppedneedle_acquire::test_support::scratch_settings(&staging.join("settings"))
        .expect("settings open");
    let (worker, _) = crate::common::acquire::worker_over(
        &db,
        dispatch.dispatch.journal().clone(),
        &settings,
        staging.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    state.readiness = AcquireReadiness {
        sources: worker.readiness().clone(),
        staging_root: staging.to_path_buf(),
    };
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire?album_id=al1");
    let (status, body) = call(&state, Method::POST, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "started", "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("waits")),
        "{body}"
    );
    assert_eq!(dispatch.take_calls().await.len(), 1, "queued, not refused");
}

/// The library's plan for album "al1" as its files stand: tracks 1 to 4,
/// each held by file "t{n}" once the library has it.
struct LibraryPlan {
    db: AcquireDb,
}

impl droppedneedle_library::edition::port::EditionPlans for LibraryPlan {
    fn group_plan<'a>(
        &'a self,
        _album_id: Option<&'a str>,
        _release_group_mbid: &'a str,
    ) -> droppedneedle_library::edition::port::BoxFuture<
        'a,
        Result<
            Option<droppedneedle_library::edition::plan::EditionPlan>,
            droppedneedle_library::jobs::models::OperationError,
        >,
    > {
        use droppedneedle_library::edition::plan::EditionFacts;
        use droppedneedle_library::edition::plan::EditionPlan;
        use droppedneedle_library::edition::plan::FileFate;
        use droppedneedle_library::edition::plan::PlanFile;
        use droppedneedle_library::edition::plan::PlanTrack;
        Box::pin(async move {
            let files: Vec<String> = self.db.db().column(
                "SELECT id FROM local_tracks WHERE local_album_id = 'al1'",
                [],
            );
            let tracks = (1..=4)
                .map(|position: u32| {
                    let file = format!("t{position}");
                    PlanTrack {
                        disc: 1,
                        position,
                        title: format!("T{position}"),
                        recording_mbid: format!("rec-{position}"),
                        release_track_mbid: format!("rt-{position}"),
                        length_ms: Some(200_000),
                        local_track_id: files.contains(&file).then_some(file),
                    }
                })
                .collect();
            let files = files
                .into_iter()
                .map(|id| PlanFile {
                    local_track_id: id,
                    title: String::new(),
                    disc: 1,
                    track: 0,
                    length_ms: None,
                    fate: FileFate::Keep,
                    edition_track: None,
                    note: None,
                    suggested: None,
                })
                .collect();
            Ok(Some(EditionPlan {
                local_album_id: "al1".into(),
                release_group_mbid: MBID_A.into(),
                release_mbid: "rel-1".into(),
                title: "Album".into(),
                artist_name: "Artist".into(),
                is_current: true,
                same_album: true,
                edition: EditionFacts::default(),
                tracks,
                files,
            }))
        })
    }
}

/// A landing of `task_id` as the worker records it: `outcome` with the
/// release positions still `missing`, file `t{landed}` joining album "al1",
/// and the task settled at `status`.
async fn land_edition(
    db: &AcquireDb,
    downloads: &Downloads,
    task_id: &str,
    (outcome, missing): (&str, &str),
    landed: u32,
    status: TaskStatus,
) {
    let row = droppedneedle_acquire::downloads::landing_rows::ImportDecisionRow {
        task_id: task_id.to_owned(),
        outcome: droppedneedle_acquire::downloads::landing_rows::ImportOutcome::parse(outcome)
            .unwrap(),
        files_total: 1,
        files_imported: 1,
        checks_json: "[]".to_owned(),
        missing_positions: missing.to_owned(),
        decided_at: 1_700_000_000.0,
        ..Default::default()
    };
    downloads
        .dispatch
        .journal()
        .run("test.landing", move |store| {
            store.record_import_decision(&row)
        })
        .await
        .expect("landing recorded");
    let file = format!(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
           path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
           album_title, album_title_folded, file_format, bit_rate, ingest_source, imported_at,
           membership_source)
         VALUES ('t{landed}', 'al1', 'r1', '/m/{landed}.flac', '{landed}.flac', 'h{landed}', 1,
           0, 's', 'T', 't', 'T', 't', 'flac', NULL, 'scan', 0, 'automatic');"
    );
    db.write("test.landed_file", move |tx| {
        tx.execute_batch(&file)?;
        Ok(())
    })
    .await
    .unwrap();
    downloads.settle(task_id, status).await;
}

/// `(disc, position, state)` of each track the edition fetch asked for.
fn fetch_tracks(body: &Value) -> Vec<(u64, u64, String)> {
    body["latest"]["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| {
            (
                track["disc"].as_u64().unwrap(),
                track["position"].as_u64().unwrap(),
                track["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

// The edition fetch shows each track it asked for, after the sheet that
// started it is gone: a short landing leaves one track landed and one
// failed, a retry asks only for the failed one, and once that lands the
// album lacks nothing.
#[tokio::test]
async fn an_edition_fetch_shows_its_tracks_and_retries_what_failed() {
    let (mut state, db, downloads) = setup().await;
    seed_edition_album(&db).await;
    state.edition_plans = Arc::new(LibraryPlan { db: db.clone() });
    let uri = format!("/api/v3/albums/{MBID_A}/edition/acquire");
    let (status, body) = call(&state, Method::GET, &uri, Some(ADMIN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["latest"], Value::Null, "no fetch yet: {body}");

    let asked = format!("{uri}?album_id=al1");
    let (status, body) = call(&state, Method::POST, &asked, Some(ADMIN), None).await;
    assert_eq!(
        (status, &body["status"]),
        (StatusCode::OK, &json!("started"))
    );
    let first = downloads.take_calls().await.remove(0);
    assert_eq!(first.wanted, vec![(1, 2), (1, 4)]);

    let (status, body) = call(&state, Method::GET, &uri, Some(TRUSTED), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["latest"]["task_id"], first.id.as_str());
    assert_eq!(body["latest"]["state"], "waiting");
    assert_eq!(
        fetch_tracks(&body),
        vec![(1, 2, "waiting".into()), (1, 4, "waiting".into())]
    );
    assert_eq!(
        (&body["latest"]["can_stop"], &body["latest"]["can_retry"]),
        (&json!(true), &json!(false))
    );

    // Track 2 lands; no source had track 4.
    land_edition(
        &db,
        &downloads,
        &first.id,
        ("partial", "[[1,4]]"),
        2,
        TaskStatus::Partial,
    )
    .await;
    let (_, body) = call(&state, Method::GET, &uri, Some(ADMIN), None).await;
    assert_eq!(body["latest"]["state"], "failed", "{body}");
    assert_eq!(
        fetch_tracks(&body),
        vec![(1, 2, "landed".into()), (1, 4, "failed".into())]
    );
    assert_eq!(
        (&body["latest"]["can_stop"], &body["latest"]["can_retry"]),
        (&json!(false), &json!(true))
    );

    // Retry is the same acquire again: it asks only for track 4.
    let (status, body) = call(&state, Method::POST, &asked, Some(ADMIN), None).await;
    assert_eq!(
        (status, &body["status"]),
        (StatusCode::OK, &json!("started"))
    );
    let retry = downloads.take_calls().await.remove(0);
    assert_eq!(retry.wanted, vec![(1, 4)], "only what is still missing");
    let (_, body) = call(&state, Method::GET, &uri, Some(ADMIN), None).await;
    assert_eq!(body["latest"]["task_id"], retry.id.as_str());
    assert_eq!(fetch_tracks(&body), vec![(1, 4, "waiting".into())]);

    land_edition(
        &db,
        &downloads,
        &retry.id,
        ("imported", "[]"),
        4,
        TaskStatus::Completed,
    )
    .await;
    let (_, body) = call(&state, Method::GET, &uri, Some(ADMIN), None).await;
    assert_eq!(body["latest"]["state"], "done", "{body}");
    assert_eq!(fetch_tracks(&body), vec![(1, 4, "landed".into())]);
    let (_, body) = call(&state, Method::POST, &asked, Some(ADMIN), None).await;
    assert_eq!(
        body["status"], "already_complete",
        "both tracks landed: {body}"
    );
}

// The badge count reads without writing, even with a row whose task
// finished behind the journal's back. `Db::commits()` moves only when a
// commit changed rows, so an unchanged count proves the read wrote none.
#[tokio::test]
async fn active_count_issues_no_write() {
    let (state, db, dispatch) = setup().await;
    ask(&state, TRUSTED, MBID_A).await;
    let task = dispatch.task(1);
    db.write("test.complete", move |tx| {
        tx.execute(
            "UPDATE download_tasks SET status = 'completed' WHERE id = ?1",
            [task],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let commits = db.db().commits();
    let before = *commits.borrow();
    let (status, body) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active/count",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = *commits.borrow();
    assert_eq!(after, before, "the badge read wrote");
}

/// An album ask with `monitor_artist` and `auto_download_artist`.
fn ask_to_follow(album: &str, artist: &str, auto_download: bool) -> Value {
    json!({
        "musicbrainz_id": album, "artist": "Artist", "album": "Album",
        "artist_mbid": artist, "monitor_artist": true, "auto_download_artist": auto_download,
    })
}

// A request that asks to follow its artist follows it in the request's own
// write: one that names no artist is refused, a plain user's auto-download
// waits for an admin, a repeat ask on a
// live row follows too, a batch follows each artist, and a request the
// quota refuses leaves no follow behind. No follow is ever stored without
// the artist's name.
#[tokio::test]
async fn a_request_that_asks_to_follow_follows_the_artist() {
    let (state, db, dispatch) = setup().await;
    let limited = QuotaPolicy {
        request_count: 1,
        ..QuotaPolicy::default()
    };
    let state = rebuilt(&state, &db, limited, &dispatch);
    let albums = "/api/v3/requests/albums";
    let no_artist = json!({
        "musicbrainz_id": MBID_C, "artist": "Artist", "album": "Album", "monitor_artist": true,
    });
    let (status, _) = call(&state, Method::POST, albums, Some(ADA), Some(no_artist)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a follow needs its artist");
    let body = ask_to_follow(MBID_A, ARTIST, true);
    let (status, _) = call(&state, Method::POST, albums, Some(ADA), Some(body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let follow = state.follows.status("u-ada", ARTIST).await.unwrap();
    assert!(follow.followed);
    assert_eq!(
        serde_json::to_value(follow.auto_download_state).unwrap(),
        "pending"
    );

    let refused = ask_to_follow(MBID_B, MBID_C, false);
    let (status, _) = call(&state, Method::POST, albums, Some(ADA), Some(refused)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !state
            .follows
            .status("u-ada", MBID_C)
            .await
            .unwrap()
            .followed,
        "a refused request follows nobody"
    );

    let again = ask_to_follow(MBID_A, ARTIST, false);
    call(&state, Method::POST, albums, Some(BOB), Some(again)).await;
    assert!(
        state
            .follows
            .status("u-bob", ARTIST)
            .await
            .unwrap()
            .followed
    );

    let batch = json!({
        "items": [{"musicbrainz_id": MBID_B, "artist_name": "Other", "album_title": "Album",
                   "artist_mbid": MBID_C}],
        "monitor_artist": true,
        "auto_download_artist": true,
    });
    let batches = "/api/v3/requests/batches";
    call(&state, Method::POST, batches, Some(TRUSTED), Some(batch)).await;
    let follow = state.follows.status("u-tris", MBID_C).await.unwrap();
    assert!(
        follow.followed && follow.auto_download,
        "a trusted ask arms itself"
    );

    let names = |user: &str, artist: &str| -> Vec<String> {
        db.db().column(
            "SELECT artist_name FROM acquire_followed_artists \
             WHERE user_id = ?1 AND artist_mbid_lower = ?2",
            [user, artist],
        )
    };
    // A batch item that names no artist keeps a follow's own name, else
    // takes the name of the row it joins when that row is for the same
    // artist, and otherwise follows nobody.
    let nameless = |artist: &str| {
        json!({
            "items": [{"musicbrainz_id": MBID_A, "album_title": "Album", "artist_mbid": artist}],
            "monitor_artist": true,
        })
    };
    call(
        &state,
        Method::POST,
        batches,
        Some(TRUSTED),
        Some(nameless(ARTIST)),
    )
    .await;
    assert_eq!(names("u-tris", ARTIST), ["Artist"], "the row's name");
    let own = format!("/api/v3/artists/{ARTIST}/follow");
    let named = json!({"followed": true, "artist_name": "Radiohead"});
    call(&state, Method::PUT, &own, Some(ADMIN), Some(named)).await;
    call(
        &state,
        Method::POST,
        batches,
        Some(ADMIN),
        Some(nameless(ARTIST)),
    )
    .await;
    assert_eq!(
        names("u-root", ARTIST),
        ["Radiohead"],
        "a follow's own name"
    );
    call(
        &state,
        Method::POST,
        batches,
        Some(ADMIN),
        Some(nameless(MBID_B)),
    )
    .await;
    assert!(names("u-root", MBID_B).is_empty(), "another artist's row");

    // The follow route stores a name: a new follow without one is refused
    // and stores nothing, an existing follow keeps its name, and an
    // unfollow needs none.
    let artist = "44444444-4444-4444-8444-444444444444";
    let put = format!("/api/v3/artists/{artist}/follow");
    for body in [
        json!({"followed": true}),
        json!({"followed": true, "artist_name": "  "}),
    ] {
        let (status, _) = call(&state, Method::PUT, &put, Some(ADA), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "a new follow needs a name");
    }
    assert!(names("u-ada", artist).is_empty(), "a refused follow");
    let named = json!({"followed": true, "artist_name": "Someone"});
    let (status, _) = call(&state, Method::PUT, &put, Some(ADA), Some(named)).await;
    assert_eq!(status, StatusCode::OK);
    let again = json!({"followed": true});
    let (status, _) = call(&state, Method::PUT, &put, Some(ADA), Some(again)).await;
    assert_eq!(status, StatusCode::OK, "a follow kept");
    assert_eq!(names("u-ada", artist), ["Someone"], "a follow kept");
    let off = json!({"followed": false});
    let (status, _) = call(&state, Method::PUT, &put, Some(ADA), Some(off)).await;
    assert_eq!(status, StatusCode::OK, "an unfollow");
    assert!(names("u-ada", artist).is_empty(), "an unfollow");
}

// A dispatch whose link loses the row's generation to another linker of the
// same task (a waiting pass, a recovery) keeps that task: the ask answers as
// started, the row follows the task, and nothing is cancelled.
#[tokio::test]
async fn a_link_won_by_another_linker_of_the_same_task_stands() {
    let (state, db, dispatch) = setup().await;
    db.write("test.steal_link", |tx| {
        tx.execute_batch(
            "CREATE TRIGGER steal_link AFTER INSERT ON download_tasks BEGIN \
             UPDATE request_history SET download_task_id = NEW.id, status = 'downloading', \
             generation = generation + 1 \
             WHERE musicbrainz_id_lower = lower(NEW.release_group_mbid); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let (status, body) = ask(&state, TRUSTED, MBID_A).await;
    assert!(status.is_success(), "{status} {body}");
    let task = dispatch.task(1);
    assert!(dispatch.take_cancels().is_empty(), "nothing is cancelled");
    let row = state.store.get(RequestKind::Album, MBID_A).await.unwrap();
    assert_eq!(row.unwrap().task_id.as_deref(), Some(task.as_str()));
}

#[tokio::test]
async fn active_requests_mine_only_scopes_admin_to_own_and_corequested_asks() {
    let (state, _, _) = setup().await;

    // Ada asks for MBID_A, Bob asks for MBID_B, Admin asks for MBID_C and co-requests MBID_A.
    let (s, b) = ask(&state, ADA, MBID_A).await;
    assert!(s.is_success(), "{s} {b}");
    let (s, b) = ask(&state, BOB, MBID_B).await;
    assert!(s.is_success(), "{s} {b}");
    let (s, b) = ask(&state, ADMIN, MBID_C).await;
    assert!(s.is_success(), "{s} {b}");
    let (s, b) = ask(&state, ADMIN, MBID_A).await;
    assert!(s.is_success(), "{s} {b}");

    let ids_of = |body: &Value| -> HashSet<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["musicbrainz_id"].as_str().unwrap().to_owned())
            .collect()
    };

    // Default admin view still returns every user's active requests.
    let (status, all) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(
        ids_of(&all),
        HashSet::from([MBID_A.to_owned(), MBID_B.to_owned(), MBID_C.to_owned()])
    );

    // Explicit mine_only=false matches default admin view.
    let (status, explicit_all) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active?mine_only=false",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{explicit_all}");
    assert_eq!(ids_of(&explicit_all), ids_of(&all));

    // mine_only=true restricts admin strictly to own + co-requested rows (MBID_C + MBID_A).
    let (status, mine) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active?mine_only=true",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(
        ids_of(&mine),
        HashSet::from([MBID_A.to_owned(), MBID_C.to_owned()]),
        "admin mine_only=true includes own and co-requested asks and excludes Bob's: {mine}"
    );
    assert_eq!(mine["count"], 2);

    // Regular member with mine_only=true still sees only their own ask.
    let (status, ada_mine) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active?mine_only=true",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ada_mine}");
    assert_eq!(ids_of(&ada_mine), HashSet::from([MBID_A.to_owned()]));
}

#[tokio::test]
async fn request_item_scopes_error_and_progress_by_status() {
    let (state, db, _) = setup().await;
    const MBID_D: &str = "44444444-4444-4444-8444-444444444444";
    const MBID_E: &str = "55555555-5555-4555-8555-555555555555";

    // Seed legacy/stale task rows and linked request_history rows across Imported,
    // Downloading, AwaitingApproval, Cancelling, and Failed statuses.
    db.write("test.seed_request_views", |tx| {
        for (task_id, mbid, req_status, task_status) in [
            ("t-imp", MBID_A, "imported", "completed"),
            ("t-dl", MBID_B, "downloading", "downloading"),
            ("t-appr", MBID_C, "awaiting_approval", "queued"),
            ("t-canc", MBID_D, "cancelling", "downloading"),
            ("t-fail", MBID_E, "failed", "failed"),
        ] {
            tx.execute(
                "INSERT INTO download_tasks \
                 (id, user_id, artist_name, album_title, release_group_mbid, origin, retry_count, \
                  status, progress_percent, total_size_bytes, downloaded_bytes, error_message, \
                  created_at, updated_at) \
                 VALUES (?1, 'u-ada', 'Artist', 'Album', ?2, 'user', 0, ?3, 88, 1000, 880, \
                  'stale prior attempt error', 1700000000000, 1700000000000)",
                rusqlite::params![task_id, mbid, task_status],
            )?;
            tx.execute(
                "INSERT INTO request_history \
                 (musicbrainz_id_lower, musicbrainz_id, artist_name, album_title, requested_at, \
                  status, user_id, download_task_id, request_kind) \
                 VALUES (lower(?1), ?1, 'Artist', 'Album', 1700000000000, ?2, 'u-ada', ?3, 'album')",
                rusqlite::params![mbid, req_status, task_id],
            )?;
        }
        tx.execute(
            "INSERT INTO acquire_held_entries \
             (id, user_id, origin, group_key, state, created_at, expires_at) \
             VALUES (1, 'u-ada', 'download', 'held-album', 'held', 1, 2000000000000)",
            [],
        )?;
        tx.execute(
            "INSERT INTO acquire_held_files \
             (entry_id, root, path, original_name, source, source_task_id, reason, state, created_at) \
             VALUES (1, 'held', 'held.flac', 'held.flac', 'soulseek', 't-fail', 'weak_match', 'held', 1)",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let (status, body) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history?page_size=20",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items array");
    let item_of = |mbid: &str| {
        items
            .iter()
            .find(|item| item["musicbrainz_id"] == mbid)
            .unwrap_or_else(|| panic!("missing {mbid} in {body}"))
    };

    // Imported request normalizes legacy stale task row to 100%, 0 remaining, no error_message.
    let imported = item_of(MBID_A);
    assert_eq!(imported["progress"], 100.0, "{imported}");
    assert_eq!(imported["size"], 1000.0, "{imported}");
    assert_eq!(imported["size_remaining"], 0.0, "{imported}");
    assert!(
        imported["error_message"].is_null(),
        "Imported request must hide stale error_message: {imported}"
    );

    // Live statuses (Downloading, AwaitingApproval, Cancelling) hide stale error_message
    // while keeping live progress/size_remaining.
    for (mbid, label) in [
        (MBID_B, "Downloading"),
        (MBID_C, "AwaitingApproval"),
        (MBID_D, "Cancelling"),
    ] {
        let item = item_of(mbid);
        assert_eq!(item["progress"], 88.0, "{label}: {item}");
        assert_eq!(item["size_remaining"], 120.0, "{label}: {item}");
        assert!(
            item["error_message"].is_null(),
            "{label} request must hide stale error_message: {item}"
        );
    }

    // Failed request preserves error_message and snapshot progress.
    let failed = item_of(MBID_E);
    assert_eq!(failed["progress"], 88.0, "{failed}");
    assert_eq!(failed["size_remaining"], 120.0, "{failed}");
    assert_eq!(
        failed["error_message"], "stale prior attempt error",
        "Failed request must keep error_message: {failed}"
    );
    assert_eq!(failed["task_state"], "awaiting_review");
    assert_eq!(item_of(MBID_B)["task_state"], "downloading");

    // One unreadable task must not strip progress or holds from its neighbours.
    db.write("test.bad_task_text", |tx| {
        tx.execute(
            "UPDATE download_tasks SET error_message = CAST(x'80' AS TEXT) WHERE id = 't-dl'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (status, after) = call(
        &state,
        Method::GET,
        "/api/v3/requests/history?page_size=20",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = after["items"].as_array().unwrap();
    assert_eq!(rows.len(), items.len());
    for (before, current) in items.iter().zip(rows) {
        if before["task_id"] == "t-dl" {
            assert_eq!(current["task_id"], "t-dl");
            assert!(current["progress"].is_null());
        } else {
            assert_eq!(current, before);
        }
    }
}

/// A song someone asks for goes ahead of playlist imports: two listeners
/// tapping a song an import already queued share its download, it takes
/// the next free transfer slot inside the cap, and the import carries on
/// after it.
#[tokio::test]
async fn a_tapped_song_takes_the_next_slot_ahead_of_imports() {
    use crate::common::acquire::{FixedAlbums, FixedPlugin, save_policy, worker_over};
    use droppedneedle_acquire::requests::models::{TrackAsk, TrackIntake};
    use droppedneedle_kernel::runtime_config::sections::SourcePriority;

    let (state, db, dispatch) = setup().await;
    let dir = db.path().parent().unwrap().to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let source = FixedPlugin::install(&platform, library.core.clone());
    source.serve(&dir.join("plugin"), &[]);
    source.set_running(true);
    platform
        .settings
        .save_blocking(SourcePriority(vec!["plugin:fixed".to_owned()]))
        .unwrap();
    save_policy(&platform.settings, |policy| {
        policy.search_review = "off".to_owned();
        policy.max_concurrent_downloads = 2;
    });
    let (worker, _) = worker_over(
        &db,
        dispatch.dispatch.journal().clone(),
        &platform.settings,
        dir.join("slskd"),
        Arc::new(FixedAlbums::default()),
        Some(source.host.clone()),
        platform.events.clone(),
    )
    .await;

    // A playlist import queues four songs; the first two fill both slots.
    let song = |n: u32| format!("00000000-0000-4000-8000-{n:012}");
    let ask = |n: u32| json!({"recording_mbid": song(n), "artist_name": "A", "track_title": "T"});
    let tris = test_principal(TRUSTED.0, TRUSTED.1, "s-tris", SessionKind::Standard);
    let mut tasks = Vec::new();
    for n in 1..=4 {
        let intake: TrackIntake = serde_json::from_value(ask(n)).unwrap();
        let asked = RequestsService::new(&state)
            .request_track(&tris, &intake, TrackAsk::Import)
            .await
            .unwrap();
        tasks.push(asked.task_id.unwrap());
    }
    worker.run_once(1).await;
    // The two lookups run side by side, so either may reach the client first.
    let mut started = source.adds();
    started.sort();
    let mut first_two = tasks[..2].to_vec();
    first_two.sort();
    assert_eq!(started, first_two);

    // Two listeners tap the fourth and join its download.
    for who in [ADA, BOB] {
        let (status, body) = call(
            &state,
            Method::POST,
            "/api/v3/requests/tracks",
            Some(who),
            Some(ask(4)),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["task_id"], tasks[3]);
    }
    let row = state
        .store
        .get(RequestKind::Track, &song(4))
        .await
        .unwrap()
        .unwrap();
    assert!(row.has_requester(ADA.0) && row.has_requester(BOB.0));

    // The next free slot goes to it, ahead of the older third song; then
    // the import carries on.
    dispatch.land(&tasks[0]).await;
    worker.run_once(2).await;
    assert_eq!(source.adds()[2..], [tasks[3].clone()]);
    dispatch.land(&tasks[1]).await;
    worker.run_once(3).await;
    assert_eq!(source.adds()[2..], [tasks[3].clone(), tasks[2].clone()]);
}

#[tokio::test]
async fn mix_sources_shares_artist_top_recordings_and_meters_background_budget() {
    use droppedneedle_acquire::requests::mix::MixSources as _;
    use droppedneedle_acquire::requests::mix_sources::LiveMixSources;
    use droppedneedle_catalog::discover::facts::KeptFacts;
    use droppedneedle_catalog::metadata::{
        Catalog, library::LocalCatalog, upstream::LiveCatalogSettings, upstream::Upstream,
    };
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::listenbrainz::DEFAULT_BASE_URL;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
    use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};

    let (state, db, _) = setup().await;
    let wire = Arc::new(ScriptedWire::new());
    let lb = |path: &str| format!("{DEFAULT_BASE_URL}/1/{path}");
    let rec_id = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";
    wire.answer(
        &lb(&format!("popularity/top-recordings-for-artist/{RADIOHEAD}")),
        200,
        &[],
        json!([{
            "recording_mbid": rec_id,
            "recording_name": "Karma Police",
            "artist_name": "Radiohead",
            "total_listen_count": 500
        }])
        .to_string(),
    );
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &lb("metadata/recording/"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!({
                rec_id: {
                    "recording": {"name": "Karma Police"},
                    "release": {"release_group_mbid": "b1392450-e666-3926-a536-22c65f834433", "name": "OK Computer"}
                }
            })
            .to_string()
            .into_bytes(),
        },
    );
    wire.answer(
        &lb("user/ada-lb/playlists/recommendations"),
        200,
        &[],
        r#"{"playlists":[]}"#,
    );
    wire.answer(
        &lb("user/ada-lb/playlists"),
        200,
        &[],
        r#"{"playlists":[]}"#,
    );
    wire.answer(
        &lb("user/ada-lb/playlists/collaborator"),
        200,
        &[],
        r#"{"playlists":[]}"#,
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            listenbrainz: DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let crypto =
        Arc::new(droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[7u8; 32]).unwrap());
    let listening = ListeningStore::new(db.db().clone(), crypto, db.clock().clone());
    listening
        .save_listenbrainz("u-ada", "ada-lb", "ada-token")
        .await
        .unwrap();
    let dir = db.path().parent().unwrap().join("lb-mix-budget");
    let config = droppedneedle_acquire::test_support::scratch_settings(&dir).unwrap();
    let catalog = Catalog::new(
        Upstream::new(
            providers.clone(),
            Arc::new(LiveCatalogSettings::new(&config)),
            listening.clone(),
        ),
        LocalCatalog::new(db.db().clone()),
        crate::common::bundles::quiet_page_sources(db.db(), db.clock().clone()),
    );

    // 1. Catalog::top_songs populates listenbrainz:artist_top_recordings:<mbid>.
    let top = catalog
        .top_songs(
            "u-ada",
            RADIOHEAD,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(top.songs.len(), 1);

    let facts = Arc::new(KeptFacts::new(db.db().clone(), db.clock().clone()));
    let sources = LiveMixSources::new(
        providers.listenbrainz.clone(),
        providers.cache.clone(),
        listening,
        db.db().clone(),
        facts,
        config.live(),
    );

    // 2. LiveMixSources::top_recording reuses the shared artist_top_recordings entry (0 new LB calls, 0 budget spent).
    let rec = sources.top_recording("u-ada", RADIOHEAD).await.unwrap();
    assert_eq!(rec.as_ref().map(|r| r.title.as_str()), Some("Karma Police"));
    let top_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path().contains("top-recordings-for-artist"))
        .count();
    assert_eq!(
        top_calls, 1,
        "LiveMixSources::top_recording must reuse artist_top_recordings cache"
    );

    let reads_today = || async {
        db.db()
            .read("check_budget", |conn| {
                conn.query_row(
                    "SELECT COALESCE(SUM(reads), 0) FROM catalog_background_read_days WHERE source = 'listenbrainz'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .unwrap()
    };
    assert_eq!(
        reads_today().await,
        0,
        "cache hit must not spend ReadBudget"
    );

    // 3. Background recommendation_playlists spends 1; UserInitiated user_playlists spends 0.
    let creds = sources.identity("u-ada").await.unwrap();
    let _ = sources.recommendation_playlists(&creds).await.unwrap();
    assert_eq!(
        reads_today().await,
        1,
        "background LB call must increment catalog_background_read_days"
    );
    let _ = sources
        .user_playlists(&creds, RequestPriority::UserInitiated)
        .await
        .unwrap();
    assert_eq!(
        reads_today().await,
        1,
        "user-initiated LB call must not increment background budget"
    );

    // 4. Empty username / playlist_id short-circuit with 0 HTTP and 0 budget spent.
    let empty_creds = droppedneedle_providers::listenbrainz::ListenBrainzCredentials::default();
    assert!(
        sources
            .recommendation_playlists(&empty_creds)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sources
            .recommended_recordings(&empty_creds)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sources
            .user_playlists(&empty_creds, RequestPriority::BackgroundSync)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sources
            .playlist("", &creds, RequestPriority::BackgroundSync)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        reads_today().await,
        1,
        "unsent empty username/playlist_id shortcuts must not spend ReadBudget"
    );

    // 5. An outbound HTTP error (503) on top_recording still meters 1 background read.
    const OUTAGE_ARTIST: &str = "22222222-2222-4222-8222-222222222222";
    wire.answer(
        &lb(&format!(
            "popularity/top-recordings-for-artist/{OUTAGE_ARTIST}"
        )),
        503,
        &[],
        "upstream overloaded",
    );
    let outage = sources.top_recording("u-ada", OUTAGE_ARTIST).await;
    assert!(outage.is_err(), "503 must propagate as error");
    assert_eq!(
        reads_today().await,
        2,
        "sent background top_recording call that returns 503 must still meter ReadBudget"
    );
    let _ = state;
}

#[tokio::test]
async fn waiting_reason_reports_settings_unreadable() {
    use droppedneedle_acquire::test_support::downloads_router;

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user(TRUSTED.0, TRUSTED.2, "trusted")
        .await
        .expect("trusted user");
    // Corrupt download_policy JSON before opening ConfigStore so WorkerSettings::readable() is false.
    db.db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "test.corrupt_download_policy",
            |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO config_sections (key, value_json, revision, updated_at) \
                     VALUES ('download_policy', '{\"max_concurrent_downloads\":\"not-a-number\"}', 99, 0)",
                    [],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .expect("corrupt config_sections");

    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        crate::common::auth::AuthRig::on(&platform).deps,
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    let quota = Arc::new(QuotaLedger::unlimited(acquire.db.clone()).expect("quota ledger"));
    let state = RequestsState {
        quota,
        ..acquire.requests.clone()
    };

    // Create an active album request (auto-approved for trusted -> queued task).
    let (status, created) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(TRUSTED),
        Some(json!({
            "musicbrainz_id": MBID_A,
            "artist": "Artist",
            "album": "Album",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");

    // With unreadable download_policy, active requests must report settings_unreadable.
    let (status, active) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(
        active["items"][0]["waiting_reason"], "settings_unreadable",
        "{active}"
    );

    // Download queue views must also report settings_unreadable.
    let dl_router = downloads_router(acquire.worker.clone()).expect("downloads router");
    let principal = test_principal(TRUSTED.0, TRUSTED.1, "sess-tris", SessionKind::Standard);
    let dl_resp = with_test_principal(dl_router, principal)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v3/downloads/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    let dl_bytes = axum::body::to_bytes(dl_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let dl_body: Value = serde_json::from_slice(&dl_bytes).unwrap();
    assert_eq!(
        dl_body["items"][0]["reason"]["code"], "settings_unreadable",
        "{dl_body}"
    );

    // Once download_policy is readable again (still with no download source configured),
    // active requests must report no_download_source.
    platform
        .settings
        .save_blocking(DownloadPolicy::default())
        .expect("restore valid download policy");
    let (status, active) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(
        active["items"][0]["waiting_reason"], "no_download_source",
        "{active}"
    );
}

/// Creating an awaiting-approval request emits `approvals.changed` to admins
/// only; approving or rejecting a single request emits `approvals.changed`
/// (admin-only) and `requests.changed` (to the requester only).
#[tokio::test]
async fn single_request_approval_and_rejection_emit_approvals_and_requests_changed() {
    let (state, _db, _downloads) = setup().await;
    let mut admin_sub = state.events.subscribe_for(ADMIN.0, true);
    let mut ada_sub = state.events.subscribe_for(ADA.0, false);
    let mut bob_sub = state.events.subscribe_for(BOB.0, false);

    async fn next_event(sub: &mut droppedneedle_kernel::events::Subscription) -> Option<String> {
        tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
            .await
            .ok()
            .flatten()
            .map(|f| f.name().to_owned())
    }
    fn drain_events(sub: &mut droppedneedle_kernel::events::Subscription) -> Vec<String> {
        let mut names = Vec::new();
        while let Some(Some(frame)) = futures_util::FutureExt::now_or_never(sub.next()) {
            names.push(frame.name().to_owned());
        }
        names
    }

    // 1) Plain user Ada files two album requests awaiting approval.
    for mbid in [MBID_A, MBID_B] {
        let (status, created) = call(
            &state,
            Method::POST,
            "/api/v3/requests/albums",
            Some(ADA),
            Some(json!({
                "musicbrainz_id": mbid,
                "artist": "Artist",
                "album": format!("Album {mbid}"),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        assert_eq!(created["status"], "awaiting_approval", "{created}");
    }
    assert_eq!(
        next_event(&mut admin_sub).await.as_deref(),
        Some("approvals.changed")
    );
    assert_eq!(
        next_event(&mut admin_sub).await.as_deref(),
        Some("approvals.changed")
    );
    assert!(
        drain_events(&mut ada_sub).is_empty(),
        "non-admin requester must not receive approvals.changed"
    );
    assert!(
        drain_events(&mut bob_sub).is_empty(),
        "unrelated user must not receive approvals.changed"
    );

    // 2) Admin approves first request -> admin sees approvals.changed, Ada sees requests.changed, Bob sees nothing.
    let (status, approved) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/approvals/{MBID_A}/approve"),
        Some(ADMIN),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(
        next_event(&mut admin_sub).await.as_deref(),
        Some("approvals.changed")
    );
    assert_eq!(
        next_event(&mut ada_sub).await.as_deref(),
        Some("requests.changed")
    );
    assert!(
        drain_events(&mut bob_sub).is_empty(),
        "unrelated user must not receive Ada's requests.changed"
    );

    // 3) Admin rejects second request -> admin sees approvals.changed, Ada sees requests.changed.
    let (status, rejected) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/approvals/{MBID_B}/reject"),
        Some(ADMIN),
        Some(json!({"reason": "not now"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(
        next_event(&mut admin_sub).await.as_deref(),
        Some("approvals.changed")
    );
    assert_eq!(
        next_event(&mut ada_sub).await.as_deref(),
        Some("requests.changed")
    );
    assert!(drain_events(&mut bob_sub).is_empty());
}

/// Future-dated album requests hold in `queued` with `scheduled_for` without
/// consuming quota or firing downloads; plain users await approval and remain
/// held until release day once approved; `start_waiting` never dispatches them
/// early; `dispatch-now` enforces 404/403/409/200; and `scheduled_tick` parks
/// when empty, sleeps until release day, and admits due rows on release day.
#[tokio::test]
async fn scheduled_requests_hold_until_release_day_approve_without_early_dispatch_and_override_safely()
 {
    use droppedneedle_acquire::flows::loops::{ScheduledDeps, scheduled_tick};
    use droppedneedle_kernel::jobs::Next;
    use droppedneedle_kernel::test_support::ManualClock;

    let (state, _db, _downloads) = setup().await;
    let service = Arc::new(RequestsService::new(&state));

    // Clock pinned to 2026-12-27T12:00:00Z -> future dates are 2030-10-16 and 2030-11.
    let before_release = time::Date::from_calendar_date(2026, time::Month::December, 27)
        .unwrap()
        .with_hms(12, 0, 0)
        .unwrap()
        .assume_utc()
        .unix_timestamp();
    let clock = Arc::new(ManualClock::at(before_release * 1_000));
    let sched_deps = ScheduledDeps {
        requests: Arc::clone(&service),
        clock: Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>,
    };

    // 1) Empty schedule -> Next::Continue (0 idle ticks/day).
    assert_eq!(scheduled_tick(&sched_deps).await.unwrap(), Next::Continue);

    // 2) Trusted user pre-requests an exact future album (2030-10-16) and a
    //    partial future month album (2030-11 -> 2030-11-01).
    let (status, exact) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(TRUSTED),
        Some(json!({
            "musicbrainz_id": MBID_A,
            "artist": "Future Artist",
            "album": "Exact Future Album",
            "release_date": "2030-10-16",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{exact}");
    assert_eq!(exact["status"], "queued", "{exact}");
    assert_eq!(exact["scheduled_for"], "2030-10-16", "{exact}");
    assert!(exact.get("task_id").is_none(), "must not dispatch early");

    let (status, partial) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(TRUSTED),
        Some(json!({
            "musicbrainz_id": MBID_B,
            "artist": "Future Artist",
            "album": "Month TBA Album",
            "release_date": "2030-11",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{partial}");
    assert_eq!(partial["status"], "queued", "{partial}");
    assert_eq!(partial["scheduled_for"], "2030-11-01", "{partial}");
    assert!(partial.get("task_id").is_none());

    // Active view exposes `waiting_reason: "scheduled_for_release"` and `scheduled_for`.
    let (status, active) = call(
        &state,
        Method::GET,
        "/api/v3/requests/active",
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    let item_a = active["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["musicbrainz_id"] == MBID_A)
        .expect("MBID_A active");
    assert_eq!(item_a["waiting_reason"], "scheduled_for_release");
    assert_eq!(item_a["scheduled_for"], "2030-10-16");

    // 3) Duplicate attach by Bob keeps scheduled_for and never dispatches early.
    let (status, dup) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(BOB),
        Some(json!({
            "musicbrainz_id": MBID_A,
            "artist": "Future Artist",
            "album": "Exact Future Album",
            "release_date": "2030-10-16",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{dup}");
    assert_eq!(dup["status"], "queued", "{dup}");
    assert_eq!(dup["scheduled_for"], "2030-10-16", "{dup}");
    assert!(dup.get("task_id").is_none());

    // 4) Plain user Ada pre-requests MBID_C -> awaiting_approval with scheduled_for.
    let (status, ada_req) = call(
        &state,
        Method::POST,
        "/api/v3/requests/albums",
        Some(ADA),
        Some(json!({
            "musicbrainz_id": MBID_C,
            "artist": "Future Artist",
            "album": "Approval Future Album",
            "release_date": "2030-10-16",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ada_req}");
    assert_eq!(ada_req["status"], "awaiting_approval", "{ada_req}");
    assert_eq!(ada_req["scheduled_for"], "2030-10-16", "{ada_req}");

    // Dispatch-now while awaiting approval returns 409 CONFLICT.
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/active/{MBID_C}/dispatch-now"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Admin approves MBID_C before release day -> moves to queued keeping scheduled_for (NO dispatch!).
    let (status, approved) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/approvals/{MBID_C}/approve"),
        Some(ADMIN),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert!(
        approved["message"]
            .as_str()
            .unwrap()
            .contains("scheduled for 2030-10-16"),
        "{approved}"
    );
    let row_c = state
        .store
        .get(RequestKind::Album, MBID_C)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row_c.status,
        droppedneedle_acquire::requests::ledger::RequestStatus::Queued
    );
    assert_eq!(row_c.scheduled_for.as_deref(), Some("2030-10-16"));
    assert_eq!(row_c.task_id, None, "early approval must NOT dispatch");

    // 5) follow_tick::start_waiting MUST NOT dispatch scheduled rows early!
    let started_by_waiting = service.start_waiting(before_release as u64).await.unwrap();
    assert!(started_by_waiting.is_empty());
    assert_eq!(
        state
            .store
            .get(RequestKind::Album, MBID_A)
            .await
            .unwrap()
            .unwrap()
            .task_id,
        None
    );

    // 6) dispatch-now auth matrix:
    //    - Non-member stranger Ada on MBID_A -> 404 NOT_FOUND
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/active/{MBID_A}/dispatch-now"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    //    - Co-requester Bob on MBID_A -> 403 FORBIDDEN
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/active/{MBID_A}/dispatch-now"),
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    //    - Owner Trusted on MBID_A -> 200 OK & dispatches immediately!
    let (status, dispatched) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/active/{MBID_A}/dispatch-now"),
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dispatched}");
    let row_a = state
        .store
        .get(RequestKind::Album, MBID_A)
        .await
        .unwrap()
        .unwrap();
    assert!(row_a.task_id.is_some(), "dispatch-now must link a task");
    assert_eq!(
        row_a.scheduled_for, None,
        "dispatch-now clears scheduled_for"
    );
    //    - Calling dispatch-now again on already-dispatched row -> 409 CONFLICT
    let (status, _) = call(
        &state,
        Method::POST,
        &format!("/api/v3/requests/active/{MBID_A}/dispatch-now"),
        Some(TRUSTED),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 7) scheduled_tick before release day returns Next::After(capped at 24h) and dispatches nothing.
    match scheduled_tick(&sched_deps).await.unwrap() {
        Next::After(delay) => assert_eq!(delay, std::time::Duration::from_secs(86_400)),
        other => panic!("expected Next::After(24h), got {other:?}"),
    }
    assert_eq!(
        state
            .store
            .get(RequestKind::Album, MBID_C)
            .await
            .unwrap()
            .unwrap()
            .task_id,
        None
    );

    // 8) Advance clock to 2030-10-16T00:00:05Z -> MBID_C becomes due & dispatches;
    //    MBID_B (2030-11-01) stays scheduled!
    let release_day = time::Date::from_calendar_date(2030, time::Month::October, 16)
        .unwrap()
        .with_hms(0, 0, 5)
        .unwrap()
        .assume_utc()
        .unix_timestamp();
    clock.advance((release_day - before_release) * 1_000);
    match scheduled_tick(&sched_deps).await.unwrap() {
        Next::After(delay) => assert_eq!(delay, std::time::Duration::from_secs(86_400)),
        other => panic!("expected Next::After(24h) for remaining 2030-11-01 row, got {other:?}"),
    }
    let row_c_due = state
        .store
        .get(RequestKind::Album, MBID_C)
        .await
        .unwrap()
        .unwrap();
    assert!(
        row_c_due.task_id.is_some(),
        "MBID_C must dispatch on release day"
    );
    assert_eq!(row_c_due.scheduled_for, None);
    let row_b_future = state
        .store
        .get(RequestKind::Album, MBID_B)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row_b_future.task_id, None,
        "MBID_B must stay held until 2030-11-01"
    );
    assert_eq!(row_b_future.scheduled_for.as_deref(), Some("2030-11-01"));
}
