//! Collections routes (playlists, favorites, follows, approvals, edition
//! pins) over a scratch SQLite database, signed in with the test principal
//! layer: private playlists redact for other users, rows never leak across
//! users, everything survives a restart, pins never write identity, and
//! store faults stay hidden.

use crate::common::Probe;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::follows::{self, Follows};
use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_catalog::collections::{self, CollectionsState, db::CollectionsDb};
use droppedneedle_kernel::db::{DbConfig, DbRuntime, LaneLimits, TEST_PATIENCE};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::auth::{test_principal, with_test_principal};
use crate::common::{ScratchDir, TestApp};

/// A signed-in caller: user id and role.
type Identity = (&'static str, Role);

const ADA: Identity = ("u-ada", Role::User);
const BOB: Identity = ("u-bob", Role::User);
const TRUSTED: Identity = ("u-tris", Role::Trusted);
const ADMIN: Identity = ("u-root", Role::Admin);

/// One-pixel PNG, base64.
const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// A migrated scratch database with the four test accounts.
struct Rig {
    dir: ScratchDir,
    runtime: DbRuntime,
}

impl Rig {
    async fn open() -> Self {
        let dir = ScratchDir::new("collections");
        crate::common::migrated_db(&dir.join("app.db"));
        let runtime = Self::boot(&dir).await;
        // Everyone chose their display name but Quiet, whom the user
        // directory does not list.
        let rows = [
            ("u-ada", "Ada", "user", 1),
            ("u-bob", "Bob", "user", 1),
            ("u-tris", "Tris", "trusted", 1),
            ("u-root", "Root", "admin", 1),
            ("u-quiet", "quiet", "user", 0),
        ];
        runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "seed users",
                move |tx| {
                    for (id, name, role, chosen) in rows {
                        tx.execute(
                            "INSERT INTO auth_users (id, display_name, role, created_at, \
                             display_name_chosen) VALUES (?1, ?2, ?3, 0, ?4)",
                            rusqlite::params![id, name, role, chosen],
                        )?;
                    }
                    Ok::<_, droppedneedle_kernel::db::DbError>(())
                },
            )
            .await
            .unwrap();
        Self { dir, runtime }
    }

    /// The library album `alb-1` and its track `trk-9`, which favourites
    /// need: a heart on an id no library item holds is refused.
    async fn seed_library(&self) {
        self.runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "seed library",
                |tx| {
                    tx.execute_batch(
                        "INSERT INTO local_artists (id, display_name, folded_name, kind, \
                         created_at, updated_at) VALUES ('art-1', 'Aurora', 'aurora', 'group', 1, 1); \
                         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                         album_artist_id, grouping_source, created_at, updated_at) VALUES \
                         ('alb-1', 'r1', 'g1', 'First Light', 'first light', 'art-1', 'automatic', 1, 1); \
                         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                         relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                         title, title_folded, album_title, album_title_folded, file_format, \
                         availability, ingest_source, imported_at, membership_source) VALUES \
                         ('trk-9', 'alb-1', 'r1', '/m/t9.flac', 't9.flac', 'h9', 1, 1, 's9', 'Opener', \
                         'opener', 'First Light', 'first light', 'flac', 'indexed', 'scan', 1, \
                         'automatic');",
                    )?;
                    Ok::<_, droppedneedle_kernel::db::DbError>(())
                },
            )
            .await
            .unwrap();
    }

    /// Open the database with patient limits, as `scratch_runtime` does:
    /// a loaded host slows a read or write instead of answering busy, which
    /// the fault test would read as a wrong status.
    async fn boot(dir: &ScratchDir) -> DbRuntime {
        let config = DbConfig::new(
            &dir.join("app.db"),
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
        .with_lane_limits(LaneLimits::patient())
        .with_read_wait(TEST_PATIENCE);
        crate::common::open_runtime_patient(&config).await
    }

    fn state(&self) -> CollectionsState {
        let settings = crate::common::config_store(&self.dir);
        CollectionsState::new(
            CollectionsDb::new(
                self.runtime.db().clone(),
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            droppedneedle_catalog::local::store::LocalCatalog::new(self.runtime.db().clone()),
            droppedneedle_kernel::jobs::queue::JobQueue::new(
                self.runtime.db().clone(),
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            settings.live(),
            settings.live(),
        )
    }

    /// The collections routes beside the follows' routes, as the app
    /// mounts them.
    fn app(&self) -> Router {
        let follows = Follows::new(
            AcquireDb::new(
                self.runtime.db().clone(),
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            droppedneedle_kernel::events::EventHub::new(),
        );
        collections::routes()
            .with_state(self.state())
            .into_router()
            .merge(follows::routes().with_state(follows).into_router())
    }

    /// Album `alb-a`, owning release group `group`, with two indexed tracks:
    /// Opener (`trk-a1`) and Second Song (`trk-a2`), as a landing leaves it.
    async fn seed_owned_album(&self, group: &str) {
        let group = group.to_owned();
        self.runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "seed owned album",
                move |tx| {
                    let mut sql = "INSERT INTO local_artists (id, display_name, folded_name, kind, \
                     created_at, updated_at) VALUES ('art-a', 'Aurora', 'aurora', 'group', 1, 1); \
                     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                     album_artist_id, grouping_source, created_at, updated_at) VALUES \
                     ('alb-a', 'r1', 'ga', 'First Light', 'first light', 'art-a', \
                     'automatic', 1, 1); \
                     INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, decision_source, selected_at) VALUES \
                     ('alb-a', 'musicbrainz', '"
                        .to_owned()
                        + &group + "', 'automatic', 1);";
                    for (n, title) in [(1, "Opener"), (2, "Second Song")] {
                        sql.push_str(&format!(
                            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                         relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                         title, title_folded, album_title, album_title_folded, disc_number, \
                         track_number, file_format, availability, ingest_source, imported_at, \
                         membership_source) VALUES ('trk-a{n}', 'alb-a', 'r1', '/m/a{n}.flac', \
                         'a{n}.flac', 'ha{n}', 1, 1, 'sa{n}', '{title}', '{title}', \
                         'First Light', 'first light', 1, {n}, 'flac', 'indexed', \
                         'scan', 1, 'automatic');"
                        ));
                    }
                    tx.execute_batch(&sql)?;
                    Ok::<_, droppedneedle_kernel::db::DbError>(())
                },
            )
            .await
            .unwrap();
    }

    /// Close the database and open it again, as a server restart does.
    async fn restart(self) -> Self {
        let Self { dir, runtime } = self;
        runtime.shutdown().await;
        let runtime = Self::boot(&dir).await;
        Self { dir, runtime }
    }
}

fn request(method: Method, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    builder.body(body).unwrap()
}

/// Send `req` to `app`, signed in as `identity` when there is one.
async fn send(
    app: &Router,
    identity: Option<Identity>,
    req: Request<Body>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let app = match identity {
        Some((user_id, role)) => with_test_principal(
            app.clone(),
            test_principal(user_id, role, "sess-test", SessionKind::Standard),
        ),
        None => app.clone(),
    };
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, bytes)
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    identity: Option<Identity>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, bytes) = send(app, identity, request(method, uri, body)).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn track(name: &str) -> Value {
    json!({"track_name": name, "artist_name": "Art", "album_name": "Alb"})
}

/// Others read a private playlist's list row redacted, admins included;
/// once public it opens to them in full and refuses their writes with the
/// `FORBIDDEN` code. The per-id statuses are rows of the ownership table.
#[tokio::test]
async fn playlist_auth_matrix() {
    let rig = Rig::open().await;
    let app = rig.app();

    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Secret", "source_ref": "plex:xyz"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let one = format!("/api/v3/playlists/{id}");

    for identity in [BOB, ADMIN] {
        let (_, list) = call(&app, Method::GET, "/api/v3/playlists", Some(identity), None).await;
        let row = &list["playlists"][0];
        assert_eq!(row["is_redacted"], true, "admins read redacted too");
        assert_eq!(row["owner_name"], "Ada");
        assert!(row.get("name").is_none() && row.get("source_ref").is_none());
    }

    let (_, visible) = call(
        &app,
        Method::PATCH,
        &format!("{one}/visibility"),
        Some(ADA),
        Some(json!({"is_public": true})),
    )
    .await;
    assert_eq!(visible["is_public"], true);
    let (status, full) = call(&app, Method::GET, &one, Some(BOB), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (full["name"].as_str(), full["is_owner"].as_bool()),
        (Some("Secret"), Some(false))
    );
    let (status, body) = call(
        &app,
        Method::PUT,
        &one,
        Some(BOB),
        Some(json!({"name": "X"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "public rows deny others openly"
    );
    assert_eq!(body["error"]["code"], "FORBIDDEN");
}

/// Anyone but the owner sees a playlist owner's display name only when the
/// owner chose it: on a locked list row, in the locked playlist's 403 and
/// on a public playlist. The owner still reads their own name.
#[tokio::test]
async fn others_see_an_owner_name_only_when_it_was_chosen() {
    const QUIET: Identity = ("u-quiet", Role::User);
    let rig = Rig::open().await;
    let app = rig.app();
    let create = |owner: Identity, name: &'static str| {
        let app = app.clone();
        async move {
            let (_, created) = call(
                &app,
                Method::POST,
                "/api/v3/playlists",
                Some(owner),
                Some(json!({"name": name})),
            )
            .await;
            created["id"].as_str().unwrap().to_owned()
        }
    };
    let quiet_private = create(QUIET, "Quiet private").await;
    let quiet_public = create(QUIET, "Quiet public").await;
    let ada_public = create(ADA, "Ada public").await;
    for id in [&quiet_public, &ada_public] {
        call(
            &app,
            Method::PATCH,
            &format!("/api/v3/playlists/{id}/visibility"),
            Some(if *id == ada_public { ADA } else { QUIET }),
            Some(json!({"is_public": true})),
        )
        .await;
    }

    let owner_names = |list: &Value| -> Vec<(String, Option<String>)> {
        list["playlists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let id = row["id"].as_str().unwrap().to_owned();
                (id, row["owner_name"].as_str().map(str::to_owned))
            })
            .collect()
    };
    let (_, list) = call(&app, Method::GET, "/api/v3/playlists", Some(BOB), None).await;
    let mut seen = owner_names(&list);
    seen.sort();
    let mut expected = vec![
        (quiet_private.clone(), None),
        (quiet_public.clone(), None),
        (ada_public.clone(), Some("Ada".to_owned())),
    ];
    expected.sort();
    assert_eq!(seen, expected, "only a chosen name reaches another user");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/v3/playlists/{quiet_private}"),
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "PLAYLIST_PRIVATE");
    assert_eq!(body["error"]["details"]["owner_name"], Value::Null);
    let (_, public) = call(
        &app,
        Method::GET,
        &format!("/api/v3/playlists/{quiet_public}"),
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(public["owner_name"], Value::Null);

    let (_, own) = call(&app, Method::GET, "/api/v3/playlists", Some(QUIET), None).await;
    let own = owner_names(&own);
    assert!(
        own.iter()
            .any(|(id, name)| *id == quiet_private && name.as_deref() == Some("quiet")),
        "the owner reads their own name: {own:?}"
    );
}

/// Sharing opens a private playlist to the chosen people and no one else.
/// A member reads it in full and changes nothing: its songs, name,
/// visibility and members stay the owner's. Only other users the user
/// directory lists can be chosen, and a member may leave.
#[tokio::test]
async fn sharing_opens_a_playlist_to_chosen_people_only() {
    let rig = Rig::open().await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Road Trip"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let one = format!("/api/v3/playlists/{id}");
    let members = format!("{one}/members");
    call(
        &app,
        Method::POST,
        &format!("{one}/tracks"),
        Some(ADA),
        Some(json!({"tracks": [track("One")]})),
    )
    .await;
    let (status, stub) = call(&app, Method::GET, &one, Some(BOB), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "private until shared");
    assert!(stub.get("tracks").is_none(), "{stub}");

    let (status, shared) = call(
        &app,
        Method::PUT,
        &members,
        Some(ADA),
        Some(json!({"user_ids": ["u-bob", "u-bob"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    assert_eq!(
        shared["members"],
        json!([{"user_id": "u-bob", "display_name": "Bob", "can_edit": false}])
    );

    let (status, full) = call(&app, Method::GET, &one, Some(BOB), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            full["is_owner"].as_bool(),
            full["is_shared"].as_bool(),
            full["tracks"].as_array().map(Vec::len)
        ),
        (Some(false), Some(false), Some(1)),
        "a member reads it in full, and not whom else it is shared with"
    );
    let (_, owned) = call(&app, Method::GET, &one, Some(ADA), None).await;
    assert_eq!(owned["is_shared"], true);
    let (_, list) = call(&app, Method::GET, "/api/v3/playlists", Some(BOB), None).await;
    assert_eq!(list["playlists"][0]["name"], "Road Trip", "listed in full");
    let (status, _) = call(&app, Method::GET, &one, Some(TRUSTED), None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "still private to everyone else"
    );

    for (method, uri, body) in [
        (Method::GET, members.clone(), None),
        (Method::PUT, members.clone(), Some(json!({"user_ids": []}))),
        (Method::PUT, one.clone(), Some(json!({"name": "Mine now"}))),
        (
            Method::PATCH,
            format!("{one}/visibility"),
            Some(json!({"is_public": true})),
        ),
        (
            Method::POST,
            format!("{one}/tracks"),
            Some(json!({"tracks": [track("Two")]})),
        ),
        (Method::DELETE, one.clone(), None),
    ] {
        let (status, _) = call(&app, method.clone(), &uri, Some(BOB), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    for user_ids in [
        json!(["u-ada"]),
        json!(["u-bob", "nobody"]),
        json!(["u-bob", "u-quiet"]),
    ] {
        let (status, _) = call(
            &app,
            Method::PUT,
            &members,
            Some(ADA),
            Some(json!({ "user_ids": user_ids })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{user_ids}");
    }
    let (_, kept) = call(&app, Method::GET, &members, Some(ADA), None).await;
    assert_eq!(
        kept["members"].as_array().map(Vec::len),
        Some(1),
        "unchanged"
    );
    let (_, unchanged) = call(&app, Method::GET, &one, Some(ADA), None).await;
    assert_eq!(
        (
            unchanged["name"].as_str(),
            unchanged["is_public"].as_bool(),
            unchanged["tracks"].as_array().map(Vec::len)
        ),
        (Some("Road Trip"), Some(false), Some(1))
    );

    let leave = format!("{members}/me");
    let (status, _) = call(&app, Method::DELETE, &leave, Some(BOB), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, Method::GET, &one, Some(BOB), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "private again once left");
    let (status, _) = call(&app, Method::DELETE, &leave, Some(BOB), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not shared any more");
}

/// Someone a playlist is already shared with stays on it, and their edit
/// right can change, even though they never chose a display name and so
/// can't be newly added.
#[tokio::test]
async fn a_member_with_no_chosen_name_stays_editable() {
    let rig = Rig::open().await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Road Trip"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let members = format!("/api/v3/playlists/{id}/members");
    let playlist = id.clone();
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed a member",
            move |tx| {
                tx.execute(
                    "INSERT INTO catalog_playlist_members (playlist_id, user_id, added_at, \
                     can_edit) VALUES (?1, 'u-quiet', 0, 0)",
                    rusqlite::params![playlist],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let save = |body: Value| call(&app, Method::PUT, &members, Some(ADA), Some(body));
    let (status, _) = save(json!({"user_ids": ["u-quiet"], "editor_ids": ["u-quiet"]})).await;
    assert_eq!(status, StatusCode::OK, "kept, and may now edit");
    let (_, kept) = call(&app, Method::GET, &members, Some(ADA), None).await;
    assert_eq!(kept["members"][0]["can_edit"], true);
    let (status, _) = save(json!({"user_ids": ["u-quiet", "u-bob"]})).await;
    assert_eq!(status, StatusCode::OK, "and someone listed can join them");

    let (status, _) = save(json!({"user_ids": []})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = save(json!({"user_ids": ["u-quiet"]})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "once gone, not listed to add again"
    );
}

/// A member the owner lets edit adds, reorders, re-sources and removes
/// songs; a member who may not edit changes nothing. Name, visibility,
/// cover, members and delete stay the owner's, though a name sent back as
/// it is (as apps do with every save) is no change. Taking the right away
/// takes the edits with it. Adding a song, the playlists the caller may
/// change that hold another copy of its verified recording are named, with
/// the library album of the copy: never the same file, a copy of a
/// detached album, a list only readable to them or one the app keeps.
#[tokio::test]
async fn editors_change_songs_and_only_songs() {
    let rig = Rig::open().await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Road Trip"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let one = format!("/api/v3/playlists/{id}");
    let members = format!("{one}/members");
    let tracks = format!("{one}/tracks");
    call(
        &app,
        Method::POST,
        &tracks,
        Some(ADA),
        Some(json!({"tracks": [track("One")]})),
    )
    .await;
    let (status, shared) = call(
        &app,
        Method::PUT,
        &members,
        Some(ADA),
        Some(json!({"user_ids": ["u-bob", "u-tris"], "editor_ids": ["u-bob"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    assert_eq!(
        shared["members"],
        json!([
            {"user_id": "u-bob", "display_name": "Bob", "can_edit": true},
            {"user_id": "u-tris", "display_name": "Tris", "can_edit": false}
        ])
    );
    for (who, can_edit) in [(BOB, true), (TRUSTED, false)] {
        let (_, read) = call(&app, Method::GET, &one, Some(who), None).await;
        assert_eq!(read["can_edit"], can_edit, "{}", who.0);
    }

    let (status, added) = call(
        &app,
        Method::POST,
        &tracks,
        Some(BOB),
        Some(json!({"tracks": [track("Two")]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let two = added["tracks"][0]["id"].as_str().unwrap().to_owned();
    for (method, uri, body) in [
        (
            Method::PATCH,
            format!("{tracks}/reorder"),
            Some(json!({"track_id": two, "new_position": 0})),
        ),
        (
            Method::PATCH,
            format!("{tracks}/{two}"),
            Some(json!({"source_type": "local"})),
        ),
        (Method::PUT, one.clone(), Some(json!({"name": "Road Trip"}))),
        (Method::DELETE, format!("{tracks}/{two}"), None),
    ] {
        let (status, body) = call(&app, method.clone(), &uri, Some(BOB), body).await;
        assert_eq!(status, StatusCode::OK, "{method} {uri}: {body}");
    }
    for (method, uri, body) in [
        (Method::PUT, one.clone(), Some(json!({"name": "Bob's now"}))),
        (
            Method::PATCH,
            format!("{one}/visibility"),
            Some(json!({"is_public": true})),
        ),
        (Method::PUT, members.clone(), Some(json!({"user_ids": []}))),
        (
            Method::POST,
            format!("{one}/cover"),
            Some(json!({"content_type": "image/png", "image_base64": PIXEL_PNG})),
        ),
        (Method::DELETE, one.clone(), None),
    ] {
        let (status, _) = call(&app, method.clone(), &uri, Some(BOB), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let (status, _) = call(
        &app,
        Method::POST,
        &tracks,
        Some(TRUSTED),
        Some(json!({"tracks": [track("Three")]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a member who may not edit");

    let (status, _) = call(
        &app,
        Method::PUT,
        &members,
        Some(ADA),
        Some(json!({"user_ids": ["u-bob"], "editor_ids": ["u-tris"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "editors are members");
    call(
        &app,
        Method::PUT,
        &members,
        Some(ADA),
        Some(json!({"user_ids": ["u-bob"]})),
    )
    .await;
    let (status, _) = call(
        &app,
        Method::POST,
        &tracks,
        Some(BOB),
        Some(json!({"tracks": [track("Four")]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the right went with it");
    let (_, after) = call(&app, Method::GET, &one, Some(ADA), None).await;
    assert_eq!(
        (
            after["name"].as_str(),
            after["is_public"].as_bool(),
            after["tracks"].as_array().map(Vec::len)
        ),
        (Some("Road Trip"), Some(false), Some(1))
    );

    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed copies",
            |tx| {
                tx.execute_batch(
                    "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES ('art-c', 'Copies', 'copies', 'group', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) VALUES \
              ('alb-x', 'r1', 'gx', 'Original', 'original', 'art-c', 'automatic', 1, 1), \
              ('alb-y', 'r1', 'gy', 'Remaster', 'remaster', 'art-c', 'automatic', 1, 1), \
              ('alb-d', 'r1', 'gd', 'Detached', 'detached', 'art-c', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, availability, ingest_source, imported_at, membership_source) VALUES \
              ('trk-x', 'alb-x', 'r1', '/m/x.flac', 'x.flac', 'hx', 1, 1, 'sx', 'Song', 'song', 'Original', 'original', 'flac', 'indexed', 'scan', 1, 'automatic'), \
              ('trk-old', 'alb-x', 'r1', '/m/old.flac', 'old.flac', 'hold', 1, 1, 'sold', 'Song', 'song', 'Original', 'original', 'flac', 'missing', 'scan', 1, 'automatic'), \
              ('trk-y', 'alb-y', 'r1', '/m/y.flac', 'y.flac', 'hy', 1, 1, 'sy', 'Song', 'song', 'Tagged Remaster', 'tagged remaster', 'flac', 'indexed', 'scan', 1, 'automatic'), \
              ('trk-d', 'alb-d', 'r1', '/m/d.flac', 'd.flac', 'hd', 1, 1, 'sd', 'Song', 'song', 'Detached', 'detached', 'flac', 'indexed', 'scan', 1, 'automatic'); \
             INSERT INTO local_track_aliases (alias, local_track_id, created_at) VALUES ('trk-old', 'trk-x', 1); \
             INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
              ('alb-x', 'musicbrainz', 'gx', 'rel-x', 'manual', 1), ('alb-y', 'musicbrainz', 'gy', 'rel-y', 'manual', 1), ('alb-d', 'musicbrainz', 'gd', 'rel-d', 'manual', 1); \
             INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at) VALUES ('alb-d', 'unmatched', 'DETACHED_BY_PERSON', 1); \
             INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
              ('trk-x', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-x', 'rt-x', 'manual', 1), \
              ('trk-y', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-y', 'rt-y', 'manual', 1), \
              ('trk-d', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-d', 'rt-d', 'manual', 1); \
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, source_ref, user_id, is_public) VALUES \
              ('pl-1', 'Linked', 1, 1, NULL, 'u-ada', 0), \
              ('pl-2', 'Unlinked', 1, 1, NULL, 'u-ada', 0), \
              ('pl-3', 'Stale', 1, 1, NULL, 'u-ada', 0), \
              ('pl-4', 'Same file', 1, 1, NULL, 'u-ada', 0), \
              ('pl-5', 'Shared to edit', 1, 1, NULL, 'u-bob', 0), \
              ('pl-6', 'Public', 1, 1, NULL, 'u-bob', 1), \
              ('pl-7', 'For apps', 1, 1, 'discover-list:week', 'u-ada', 0), \
              ('pl-8', 'On rotation', 1, 1, NULL, 'u-ada', 0); \
             INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) VALUES ('pl-5', 'u-ada', 1, 1); \
             INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id) VALUES ('u-ada', 'five_stars', 'pl-8'); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, album_name, source_type, created_at, library_file_id, recording_mbid) VALUES \
              ('e-1', 'pl-1', 0, 'Song', 'Copies', 'Remaster', 'local', 1, 'trk-y', NULL), \
              ('e-2', 'pl-2', 0, 'Song', 'Copies', 'Elsewhere', 'spotify', 1, NULL, 'CCCCCCCC-0000-4000-8000-000000000001'), \
              ('e-3', 'pl-3', 0, 'Song', 'Copies', 'Detached', 'local', 1, 'trk-d', 'cccccccc-0000-4000-8000-000000000001'), \
              ('e-4', 'pl-4', 0, 'Song', 'Copies', 'Original', 'local', 1, 'trk-x', NULL), \
              ('e-5', 'pl-5', 0, 'Song', 'Copies', 'Remaster', 'local', 1, 'trk-y', NULL), \
              ('e-6', 'pl-6', 0, 'Song', 'Copies', 'Remaster', 'local', 1, 'trk-y', NULL), \
              ('e-7', 'pl-7', 0, 'Song', 'Copies', 'Remaster', 'local', 1, 'trk-y', NULL), \
              ('e-8', 'pl-8', 0, 'Song', 'Copies', 'Remaster', 'local', 1, 'trk-y', NULL);",
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    let asked = |file: Option<&str>, recording: Option<&str>| {
        json!({"track_name": "Song", "artist_name": "Copies", "album_name": "Asked",
            "local_track_id": file, "recording_mbid": recording})
    };
    let (status, checked) = call(
        &app,
        Method::POST,
        "/api/v3/playlists/check-tracks",
        Some(ADA),
        Some(json!({"tracks": [
            // A missing track answers for the track it continued into.
            asked(Some("trk-old"), None),
            asked(None, Some("CCCCCCCC-0000-4000-8000-000000000001")),
            asked(Some("trk-d"), None),
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    let held = |id: &str, album: Option<&str>| json!({"playlist_id": id, "album_title": album});
    assert_eq!(
        checked["other_copies"],
        json!({
            "0": [held("pl-1", Some("Remaster")), held("pl-2", None), held("pl-5", Some("Remaster"))],
            "1": [
                held("pl-1", Some("Remaster")),
                held("pl-2", None),
                held("pl-4", Some("Original")),
                held("pl-5", Some("Remaster")),
            ],
        })
    );

    // Songs put in a person's own list join the owner's library, a
    // collaborator's included; one from an album they removed leaves it
    // out. Taking a song back out of the list keeps its album.
    let db = rig.runtime.db();
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "seed removal",
        |tx| {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES ('u-ada', 'alb-x', 'removed', 1)",
                [],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        },
    )
    .await
    .unwrap();
    let local = |file: &str| {
        json!({"track_name": "Song", "artist_name": "Copies", "album_name": "Any",
            "source_type": "local", "track_source_id": file})
    };
    let mut entries = Vec::new();
    for (list, file) in [
        (id.as_str(), "trk-x"),
        (id.as_str(), "trk-y"),
        ("pl-5", "trk-d"),
    ] {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/api/v3/playlists/{list}/tracks"),
            Some(ADA),
            Some(json!({"tracks": [local(file)]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{list} {file}: {body}");
        entries.push(
            body["tracks"][0]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
    }
    let holdings = || async {
        db.read("holdings", |conn| {
            let mut statement = conn.prepare(
                "SELECT user_id || ' ' || local_album_id || ' ' || state \
                 FROM library_user_albums ORDER BY user_id, local_album_id",
            )?;
            let rows = statement.query_map([], |row| row.get(0))?;
            Ok::<Vec<String>, droppedneedle_kernel::db::DbError>(rows.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
    };
    let held = [
        "u-ada alb-x removed",
        "u-ada alb-y added",
        "u-bob alb-d added",
    ];
    assert_eq!(holdings().await, held);
    let (status, body) = call(
        &app,
        Method::DELETE,
        &format!("{tracks}/{}", entries[1]),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        holdings().await,
        held,
        "the album stays once its song leaves"
    );
}

/// The store itself refuses a write to another user's playlist: Bob's
/// handle renames, publishes, adds to, reorders, re-sources, covers,
/// uncovers, empties and deletes Ada's playlist, and nothing changes.
#[tokio::test]
async fn cross_user_writes_are_refused_by_the_store() {
    use droppedneedle_catalog::collections::store::playlists::{
        CoverImage, NewEntry, PlaylistStore, Written,
    };

    let rig = Rig::open().await;
    let store = PlaylistStore::new(CollectionsDb::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let entry = |name: &str| NewEntry {
        track_name: name.to_owned(),
        artist_name: "Art".to_owned(),
        album_name: "Alb".to_owned(),
        ..NewEntry::default()
    };
    let cover = || CoverImage {
        content_type: "image/png".to_owned(),
        bytes: vec![1, 2, 3],
    };
    let ada = store.owned_by(ADA.0);
    let (id, _) = ada
        .create_with("Mine", vec![entry("One"), entry("Two")])
        .await
        .unwrap();
    assert_eq!(
        ada.set_cover(&id, cover()).await.unwrap(),
        Written::Done(())
    );
    let snapshot = || async {
        let entries = ada
            .tracks(&id)
            .await
            .unwrap()
            .into_iter()
            .map(|track| {
                (
                    track.id,
                    track.position,
                    track.track_name,
                    track.source_type,
                )
            })
            .collect::<Vec<_>>();
        (ada.get(&id).await.unwrap(), entries)
    };
    let before = snapshot().await;
    let first = before.1[0].0.clone();

    let bob = store.owned_by(BOB.0);
    let bob_songs = store.editable_by(BOB.0);
    assert_eq!(bob.rename(&id, "Taken").await.unwrap(), Written::Missing);
    assert_eq!(bob.set_public(&id, true).await.unwrap(), Written::Missing);
    assert_eq!(
        bob_songs
            .insert(&id, Some(0), vec![entry("Three")])
            .await
            .unwrap(),
        Written::Missing
    );
    assert_eq!(
        bob_songs.move_entry(&id, &first, 1).await.unwrap(),
        Written::Missing
    );
    assert_eq!(
        bob_songs
            .update_sources(&id, &first, Some("plex".to_owned()), None)
            .await
            .unwrap(),
        Written::Missing
    );
    assert_eq!(bob.set_cover(&id, cover()).await.unwrap(), Written::Missing);
    assert_eq!(bob.remove_cover(&id).await.unwrap(), Written::Missing);
    assert_eq!(
        bob_songs
            .remove(&id, std::slice::from_ref(&first))
            .await
            .unwrap(),
        Written::Missing
    );
    assert!(matches!(
        bob_songs
            .rewrite_served(&id, Vec::new(), vec![entry("Four")])
            .await
            .unwrap(),
        Written::Missing
    ));
    assert_eq!(bob.delete(&id).await.unwrap(), Written::Missing);
    assert_eq!(bob.get(&id).await.unwrap(), None);
    assert!(bob.tracks(&id).await.unwrap().is_empty());
    assert!(bob.cover(&id).await.unwrap().is_none());

    assert_eq!(
        snapshot().await,
        before,
        "nothing about the playlist changed"
    );
    assert_eq!(
        ada.cover(&id).await.unwrap().map(|cover| cover.bytes),
        Some(vec![1, 2, 3])
    );
}

#[tokio::test]
async fn playlists_favorites_and_follows_survive_a_restart() {
    let rig = Rig::open().await;
    rig.seed_library().await;
    let app = rig.app();

    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Trip"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let (_, added) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{id}/tracks"),
        Some(ADA),
        Some(json!({"tracks": [track("One"), track("Two"), track("Three")]})),
    )
    .await;
    let first = added["tracks"][0]["id"].as_str().unwrap().to_owned();
    let (_, moved) = call(
        &app,
        Method::PATCH,
        &format!("/api/v3/playlists/{id}/tracks/reorder"),
        Some(ADA),
        Some(json!({"track_id": first, "new_position": 9})),
    )
    .await;
    assert_eq!(moved["actual_position"], 2, "past-the-end clamps");
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{id}/cover"),
        Some(ADA),
        Some(json!({"image_base64": PIXEL_PNG, "content_type": "image/png"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    call(
        &app,
        Method::PUT,
        "/api/v3/favorites/album/alb-1",
        Some(ADA),
        Some(json!({"favorited": true, "name": "First"})),
    )
    .await;
    call(
        &app,
        Method::PUT,
        "/api/v3/artists/MB-Followed/follow",
        Some(ADA),
        Some(json!({"followed": true, "artist_name": "Followed"})),
    )
    .await;

    let rig = rig.restart().await;
    let app = rig.app();

    let (_, detail) = call(
        &app,
        Method::GET,
        &format!("/api/v3/playlists/{id}"),
        Some(ADA),
        None,
    )
    .await;
    let names = detail["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["track_name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Two", "Three", "One"]);
    assert_eq!(
        detail["custom_cover_url"],
        format!("/api/v3/playlists/{id}/cover")
    );
    let (status, headers, bytes) = send(
        &app,
        Some(ADA),
        request(Method::GET, &format!("/api/v3/playlists/{id}/cover"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "image/png");
    assert_eq!(headers.get("cache-control").unwrap(), "private");
    assert!(!bytes.is_empty());

    let kept: Vec<String> = rig.runtime.db().column(
        "SELECT item_id FROM catalog_user_favorites WHERE user_id = 'u-ada'",
        [],
    );
    assert_eq!(kept, ["alb-1"]);
    let (_, follow) = call(
        &app,
        Method::GET,
        "/api/v3/artists/mb-followed/follow-status",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(
        follow["followed"], true,
        "follows key on the lowercased MBID"
    );
}

#[tokio::test]
async fn playlist_input_validation() {
    let rig = Rig::open().await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Mix"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();

    let bad = [
        ("/api/v3/playlists".to_owned(), json!({"name": "  "})),
        (
            "/api/v3/playlists".to_owned(),
            json!({"name": "x".repeat(201)}),
        ),
        (
            format!("/api/v3/playlists/{id}/tracks"),
            json!({"tracks": [{"track_name": "", "artist_name": "A", "album_name": "B"}]}),
        ),
        (
            format!("/api/v3/playlists/{id}/tracks"),
            json!({"tracks": [{"track_name": "T", "artist_name": "A", "album_name": "B", "source_type": "napster"}]}),
        ),
        (
            format!("/api/v3/playlists/{id}/cover"),
            json!({"image_base64": PIXEL_PNG, "content_type": "image/gif"}),
        ),
        (
            format!("/api/v3/playlists/{id}/cover"),
            json!({"image_base64": "!!!", "content_type": "image/png"}),
        ),
    ];
    for (uri, body) in bad {
        let (status, body) = call(&app, Method::POST, &uri, Some(ADA), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(body["error"]["code"], "INVALID_INPUT");
    }

    // A cover between the server's default body cap and the 5 MiB the
    // service takes is accepted.
    let three_mb = json!({"image_base64": "A".repeat(4_000_000), "content_type": "image/png"});
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{id}/cover"),
        Some(ADA),
        Some(three_mb),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a 3 MB cover is taken");

    let oversized = json!({"image_base64": "A".repeat(7_000_000), "content_type": "image/png"});
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{id}/cover"),
        Some(ADA),
        Some(oversized),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"]["code"], "PAYLOAD_TOO_LARGE");
}

/// Readers of a public playlist load only covers from DroppedNeedle's own
/// routes or known art hosts: any other address is dropped as the entry is
/// added, and a stored one reads as none.
#[tokio::test]
async fn playlist_entry_covers_only_from_known_addresses() {
    const TRACKER: &str = "https://tracker.example/pixel.png?viewer=1";
    let mbid = "8a7b6c5d-1234-4abc-9def-0123456789ab";
    let rig = Rig::open().await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Covers"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let one = format!("/api/v3/playlists/{id}");
    let (status, _) = call(
        &app,
        Method::PATCH,
        &format!("{one}/visibility"),
        Some(ADA),
        Some(json!({"is_public": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let seeded = id.clone();
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed old entry",
            move |tx| {
                tx.execute(
                    "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, \
                     track_name, artist_name, album_name, cover_url, source_type, created_at) \
                     VALUES ('old-entry', ?1, 0, 'Old', 'A', 'B', ?2, 'local', 0)",
                    rusqlite::params![seeded, TRACKER],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let tracks: Vec<Value> = [
        TRACKER.to_owned(),
        format!("/music/api/v3/covers/release-group/{mbid}?size=250"),
        "https://i.scdn.co/image/ab".to_owned(),
    ]
    .into_iter()
    .map(|cover| json!({"track_name": "T", "artist_name": "A", "album_name": "B", "cover_url": cover}))
    .collect();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("{one}/tracks"),
        Some(ADA),
        Some(json!({"tracks": tracks})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let kept = [
        format!("/api/v3/covers/release-group/{mbid}?size=250"),
        "https://i.scdn.co/image/ab".to_owned(),
    ];
    let (status, detail) = call(&app, Method::GET, &one, Some(BOB), None).await;
    assert_eq!(status, StatusCode::OK);
    let covers: Vec<Value> = detail["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["cover_url"].clone())
        .collect();
    assert_eq!(
        covers,
        vec![Value::Null, Value::Null, json!(kept[0]), json!(kept[1])]
    );
    assert_eq!(detail["cover_urls"], json!(kept));
    let (_, list) = call(&app, Method::GET, "/api/v3/playlists", Some(BOB), None).await;
    assert_eq!(list["playlists"][0]["cover_urls"], json!(kept));
}

/// A playlist and its mosaic use the current album for linked tracks,
/// including entries that already have a saved cover, and fall back to the
/// saved cover when the linked track goes missing or its album is retired.
#[tokio::test]
async fn linked_playlist_entries_and_mosaics_use_preferred_album_cover() {
    let kept = "/api/v3/covers/release-group/0f1e2d3c-1234-4abc-9def-0123456789ab?size=250";
    let linked = "/api/v3/covers/album/alb-a?size=250";
    let rig = Rig::open().await;
    rig.seed_library().await;
    rig.seed_owned_album("8A7B6C5D-1234-4ABC-9DEF-0123456789AB")
        .await;
    let (db, app) = (rig.runtime.db(), rig.app());
    let seed = |sql: String| {
        db.write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed",
            move |tx| {
                tx.execute_batch(&sql)?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
    };
    let covers = || async {
        let (_, detail) = call(
            &app,
            Method::GET,
            "/api/v3/playlists/pl-old",
            Some(ADA),
            None,
        )
        .await;
        let tracks = detail["tracks"].as_array().cloned().unwrap_or_default();
        assert_eq!(detail["cover_urls"][0], tracks[0]["cover_url"]);
        let (_, list) = call(&app, Method::GET, "/api/v3/playlists", Some(ADA), None).await;
        assert_eq!(list["playlists"][0]["cover_urls"], detail["cover_urls"]);
        tracks
            .iter()
            .map(|track| track["cover_url"].clone())
            .collect::<Vec<_>>()
    };
    seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
         VALUES ('pl-old', 'Old import', 1, 1, 'u-ada'); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
         artist_name, album_name, album_id, library_file_id, cover_url, source_type, \
         created_at) VALUES ('e-kept', 'pl-old', 0, 'T', 'A', 'B', 'alb-a', 'trk-a1', \
         '{kept}', 'local', 1), ('e-own', 'pl-old', 1, 'T', 'A', 'B', 'alb-a', 'trk-a2', \
         '', 'local', 1), ('e-none', 'pl-old', 2, 'T', 'A', 'B', 'alb-1', 'trk-9', NULL, \
         'local', 1), ('e-away', 'pl-old', 3, 'T', 'A', 'B', 'alb-a', NULL, '{kept}', 'local', 1);"
    ))
    .await
    .unwrap();
    assert_eq!(
        covers().await,
        [json!(linked), json!(linked), Value::Null, json!(kept)]
    );

    seed(
        "INSERT INTO local_album_artwork (local_album_id, source, version, updated_at) \
         VALUES ('alb-a', 'folder', 3, 1);"
            .to_owned(),
    )
    .await
    .unwrap();
    let own = json!("/api/v3/covers/album/alb-a?size=250&v=3");
    assert_eq!(
        covers().await,
        [own.clone(), own.clone(), Value::Null, json!(kept)]
    );

    // When a linked track goes missing, fall back to its saved cover_url
    // rather than pointing at the dead local copy.
    seed("UPDATE local_tracks SET availability = 'missing' WHERE id = 'trk-a1';".to_owned())
        .await
        .unwrap();
    assert_eq!(covers().await, [json!(kept), own, Value::Null, json!(kept)]);

    // When the album itself is retired, fall back to the saved cover_url (or
    // null when empty) instead of emitting a broken /api/v3/covers/album/... URL.
    seed("UPDATE local_albums SET retired_into_album_id = 'alb-1' WHERE id = 'alb-a';".to_owned())
        .await
        .unwrap();
    assert_eq!(
        covers().await,
        [json!(kept), Value::Null, Value::Null, json!(kept)]
    );
}

/// Hearts and ratings are each person's own. Rating every copy writes the
/// caller's rating to each playable copy of the track's verified recording
/// at once, and clears them the same way: never a missing copy, another
/// recording or another person's rating. An unverified track rates only
/// itself; an album or artist cannot ask for copies. Sharing ratings across
/// copies is a switch of the caller's own: on, it converges their rated
/// copies and every later rating reaches each verified copy; off keeps
/// their stars.
#[tokio::test]
async fn favorites_and_ratings_stay_per_user() {
    let rig = Rig::open().await;
    rig.seed_library().await;
    let app = rig.app();
    for (kind, item) in [("album", "alb-1"), ("track", "trk-9")] {
        let (status, body) = call(
            &app,
            Method::PUT,
            &format!("/api/v3/favorites/{kind}/{item}"),
            Some(ADA),
            Some(json!({"favorited": true})),
        )
        .await;
        assert_eq!(
            (status, body["favorited"].as_bool()),
            (StatusCode::OK, Some(true))
        );
    }
    let bobs: i64 = rig.runtime.db().one(
        "SELECT COUNT(*) FROM catalog_user_favorites WHERE user_id = 'u-bob'",
        [],
    );
    assert_eq!(bobs, 0, "favorites never leak across users");
    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/v3/favorites/genre/rock",
        Some(ADA),
        Some(json!({"favorited": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Song on Original and Remaster, the same recording; a missing copy on
    // Remaster; Other, another recording.
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed copies",
            |tx| {
                tx.execute_batch(
                    "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) VALUES \
              ('alb-x', 'r1', 'gx', 'Original', 'original', 'art-1', 'automatic', 1, 1), \
              ('alb-y', 'r1', 'gy', 'Remaster', 'remaster', 'art-1', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, availability, ingest_source, imported_at, membership_source) VALUES \
              ('trk-x', 'alb-x', 'r1', '/m/x.flac', 'x.flac', 'hx', 1, 1, 'sx', 'Song', 'song', 'Original', 'original', 'flac', 'indexed', 'scan', 1, 'automatic'), \
              ('trk-o', 'alb-x', 'r1', '/m/o.flac', 'o.flac', 'ho', 1, 1, 'so', 'Other', 'other', 'Original', 'original', 'flac', 'indexed', 'scan', 1, 'automatic'), \
              ('trk-y', 'alb-y', 'r1', '/m/y.flac', 'y.flac', 'hy', 1, 1, 'sy', 'Song', 'song', 'Remaster', 'remaster', 'flac', 'indexed', 'scan', 1, 'automatic'), \
              ('trk-gone', 'alb-y', 'r1', '/m/g.flac', 'g.flac', 'hg', 1, 1, 'sg', 'Song', 'song', 'Remaster', 'remaster', 'flac', 'missing', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
              ('alb-x', 'musicbrainz', 'gx', 'rel-x', 'manual', 1), ('alb-y', 'musicbrainz', 'gy', 'rel-y', 'manual', 1); \
             INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
              ('trk-x', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-x', 'rt-x', 'manual', 1), \
              ('trk-o', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000002', 'rel-x', 'rt-o', 'manual', 1), \
              ('trk-y', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-y', 'rt-y', 'manual', 1), \
              ('trk-gone', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-y', 'rt-g', 'manual', 1);",
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    let rate = |who: Identity, kind: &str, item: &str, body: Value| {
        let app = app.clone();
        let uri = format!("/api/v3/ratings/{kind}/{item}");
        async move { call(&app, Method::PUT, &uri, Some(who), Some(body)).await }
    };
    let ratings = || -> Vec<(String, String, i64)> {
        rig.runtime.db().rows(
            "SELECT user_id, item_id, rating FROM catalog_user_ratings ORDER BY user_id, item_id",
            [],
        )
    };
    let row = |user: &str, item: &str, rating: i64| (user.to_owned(), item.to_owned(), rating);
    for (who, item, rating) in [(BOB, "trk-y", 3), (ADA, "trk-o", 2)] {
        let (status, body) = rate(who, "track", item, json!({"rating": rating})).await;
        assert_eq!(
            (status, body["recording_copy_ids"].clone()),
            (StatusCode::OK, json!([]))
        );
    }
    let (status, body) = rate(
        ADA,
        "track",
        "trk-x",
        json!({"rating": 4, "include_recording_copies": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["recording_copy_ids"], json!(["trk-x", "trk-y"]));
    assert_eq!(
        ratings(),
        [
            row("u-ada", "trk-o", 2),
            row("u-ada", "trk-x", 4),
            row("u-ada", "trk-y", 4),
            row("u-bob", "trk-y", 3),
        ]
    );
    let (status, body) = rate(
        ADA,
        "track",
        "trk-y",
        json!({"rating": 0, "include_recording_copies": true}),
    )
    .await;
    assert_eq!(
        (status, body["recording_copy_ids"].clone()),
        (StatusCode::OK, json!(["trk-x", "trk-y"]))
    );
    assert_eq!(
        ratings(),
        [row("u-ada", "trk-o", 2), row("u-bob", "trk-y", 3)]
    );
    let (status, body) = rate(
        ADA,
        "track",
        "trk-9",
        json!({"rating": 5, "include_recording_copies": true}),
    )
    .await;
    assert_eq!(
        (status, body["recording_copy_ids"].clone()),
        (StatusCode::OK, json!([]))
    );
    assert_eq!(
        ratings(),
        [
            row("u-ada", "trk-9", 5),
            row("u-ada", "trk-o", 2),
            row("u-bob", "trk-y", 3),
        ]
    );
    for (kind, item) in [("album", "alb-x"), ("artist", "art-1")] {
        let (status, _) = rate(
            ADA,
            kind,
            item,
            json!({"rating": 5, "include_recording_copies": true}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}");
    }

    // Sharing ratings across copies: the switch is each person's own and
    // idempotent; turning it on reads the copies that disagree first and
    // queues one job, which converges them to the most recently rated copy.
    let sharing = |method: Method, body: Option<Value>| {
        let app = app.clone();
        async move { call(&app, method, "/api/v3/me/rating-sharing", Some(ADA), body).await }
    };
    let conflicts = || {
        let app = app.clone();
        async move {
            call(
                &app,
                Method::GET,
                "/api/v3/me/rating-sharing/conflicts",
                Some(ADA),
                None,
            )
            .await
        }
    };
    let shared = || -> Vec<(String, i64, i64)> {
        rig.runtime.db().rows(
            "SELECT item_id, rating, shared FROM catalog_user_ratings \
             WHERE user_id = 'u-ada' AND item_kind = 'track' ORDER BY item_id",
            [],
        )
    };
    let jobs = || -> Vec<String> {
        rig.runtime.db().column(
            "SELECT idempotency_key FROM durable_jobs WHERE kind = 'ratings.share' \
             AND state = 'queued' ORDER BY id",
            [],
        )
    };
    assert_eq!(
        sharing(Method::GET, None).await,
        (StatusCode::OK, json!({"enabled": false}))
    );
    rate(ADA, "track", "trk-x", json!({"rating": 2})).await;
    rate(ADA, "track", "trk-y", json!({"rating": 5})).await;
    assert_eq!(conflicts().await, (StatusCode::OK, json!({"conflicts": 1})));
    for _ in 0..2 {
        assert_eq!(
            sharing(Method::PUT, Some(json!({"enabled": true}))).await,
            (StatusCode::OK, json!({"enabled": true}))
        );
    }
    let enabled_at: i64 = rig.runtime.db().one(
        "SELECT enabled_at FROM catalog_rating_sharing WHERE user_id = 'u-ada'",
        [],
    );
    assert_eq!(
        jobs(),
        [format!("u-ada:{enabled_at}")],
        "one job per switch-on"
    );
    let state = rig.state();
    let job = collections::rating_sharing::job::ShareJob {
        user_id: "u-ada".to_owned(),
        enabled_at,
    };
    let never = droppedneedle_kernel::db::CancelFlag::never();
    for _ in 0..2 {
        collections::rating_sharing::job::converge(&state, &job, &never)
            .await
            .expect("the converge runs");
        assert_eq!(
            shared(),
            [
                ("trk-9".to_owned(), 5, 0),
                ("trk-gone".to_owned(), 5, 1),
                ("trk-o".to_owned(), 2, 0),
                ("trk-x".to_owned(), 5, 1),
                ("trk-y".to_owned(), 5, 0),
            ],
            "the newest copy wins, again and again"
        );
    }
    assert_eq!(conflicts().await, (StatusCode::OK, json!({"conflicts": 0})));

    // While sharing, rating one copy rates them all and that file keeps the
    // stars as its own; the copies flag answers the playable copies; a clear
    // clears every copy. Bob's rating is his own throughout.
    let (status, body) = rate(ADA, "track", "trk-x", json!({"rating": 3})).await;
    assert_eq!(
        (status, body["recording_copy_ids"].clone()),
        (StatusCode::OK, json!([]))
    );
    assert_eq!(
        shared()[1..],
        [
            ("trk-gone".to_owned(), 3, 1),
            ("trk-o".to_owned(), 2, 0),
            ("trk-x".to_owned(), 3, 0),
            ("trk-y".to_owned(), 3, 1),
        ]
    );
    let (status, body) = rate(
        ADA,
        "track",
        "trk-y",
        json!({"rating": 4, "include_recording_copies": true}),
    )
    .await;
    assert_eq!(
        (status, body["recording_copy_ids"].clone()),
        (StatusCode::OK, json!(["trk-x", "trk-y"]))
    );
    assert_eq!(
        shared()[1..],
        [
            ("trk-gone".to_owned(), 4, 1),
            ("trk-o".to_owned(), 2, 0),
            ("trk-x".to_owned(), 4, 1),
            ("trk-y".to_owned(), 4, 0),
        ]
    );
    rate(ADA, "track", "trk-x", json!({"rating": 0})).await;
    assert_eq!(
        shared(),
        [("trk-9".to_owned(), 5, 0), ("trk-o".to_owned(), 2, 0)]
    );
    let saved: i64 = rig.runtime.db().one(
        "SELECT COUNT(*) FROM catalog_recording_ratings WHERE user_id = 'u-ada'",
        [],
    );
    assert_eq!(
        saved, 1,
        "the cleared recording's rating goes; Other's stays"
    );
    assert!(ratings().contains(&row("u-bob", "trk-y", 3)));

    // Off keeps every copy's stars as its own and drops the job; a job from
    // an earlier switch-on writes nothing after the next one.
    rate(ADA, "track", "trk-y", json!({"rating": 1})).await;
    for _ in 0..2 {
        assert_eq!(
            sharing(Method::PUT, Some(json!({"enabled": false}))).await,
            (StatusCode::OK, json!({"enabled": false}))
        );
    }
    assert_eq!(
        shared(),
        [
            ("trk-9".to_owned(), 5, 0),
            ("trk-gone".to_owned(), 1, 0),
            ("trk-o".to_owned(), 2, 0),
            ("trk-x".to_owned(), 1, 0),
            ("trk-y".to_owned(), 1, 0),
        ]
    );
    assert!(jobs().is_empty(), "turning off cancels the job");
    rate(ADA, "track", "trk-x", json!({"rating": 2})).await;
    sharing(Method::PUT, Some(json!({"enabled": true}))).await;
    collections::rating_sharing::job::converge(&state, &job, &never)
        .await
        .expect("the stale converge runs");
    let saved: i64 = rig.runtime.db().one(
        "SELECT COUNT(*) FROM catalog_recording_ratings WHERE user_id = 'u-ada'",
        [],
    );
    assert_eq!(saved, 0, "a job from an earlier switch-on writes nothing");
}

#[tokio::test]
async fn follow_auto_download_states_and_admin_reads() {
    let rig = Rig::open().await;
    let app = rig.app();

    let (status, _) = call(
        &app,
        Method::PUT,
        "/api/v3/artists/mb-x/auto-download",
        Some(ADA),
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "auto-download needs a follow");

    for (identity, mbid) in [
        (ADA, "mb-a"),
        (BOB, "mb-b1"),
        (BOB, "mb-b2"),
        (TRUSTED, "mb-a"),
    ] {
        call(
            &app,
            Method::PUT,
            &format!("/api/v3/artists/{mbid}/follow"),
            Some(identity),
            Some(json!({"followed": true, "artist_name": mbid})),
        )
        .await;
        let (_, body) = call(
            &app,
            Method::PUT,
            &format!("/api/v3/artists/{mbid}/auto-download"),
            Some(identity),
            Some(json!({"enabled": true})),
        )
        .await;
        let want = if identity == TRUSTED {
            "approved"
        } else {
            "pending"
        };
        assert_eq!(body["auto_download_state"], want, "{identity:?} {mbid}");
    }

    for uri in [
        "/api/v3/requests/auto-download-approvals",
        "/api/v3/requests/auto-download-approval-batches",
    ] {
        let (status, _) = call(&app, Method::GET, uri, Some(ADA), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (_, approvals) = call(
        &app,
        Method::GET,
        "/api/v3/requests/auto-download-approvals",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(approvals["count"], 3, "self-approving roles never queue");
    let (_, batches) = call(
        &app,
        Method::GET,
        "/api/v3/requests/auto-download-approval-batches",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(batches["count"], 0, "single asks are not import batches");

    let (_, off) = call(
        &app,
        Method::PUT,
        "/api/v3/artists/mb-a/auto-download",
        Some(ADA),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(off["auto_download_state"], "none");
    let (_, approvals) = call(
        &app,
        Method::GET,
        "/api/v3/requests/auto-download-approvals",
        Some(ADMIN),
        None,
    )
    .await;
    assert_eq!(approvals["count"], 2, "turning it off withdraws the ask");
    let (_, list) = call(
        &app,
        Method::GET,
        "/api/v3/following/artists",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(
        list["artists"].as_array().unwrap().len(),
        2,
        "follows stay per user"
    );
}

#[tokio::test]
async fn remote_playlist_import_lands_in_the_users_playlists() {
    use droppedneedle_catalog::collections::remote_import::PlaylistImportSink;
    use droppedneedle_media::remotes::models::{SourceName, TrackView};
    use droppedneedle_media::remotes::source::ImportSink as _;

    let rig = Rig::open().await;
    let sink = PlaylistImportSink::new(rig.state());
    let track = |id: &str, part: Option<&str>| TrackView {
        source: SourceName::Plex,
        id: id.to_owned(),
        title: format!("Song {id}"),
        album_name: "Album".to_owned(),
        album_id: None,
        artist_name: "Artist".to_owned(),
        artist_id: None,
        track_number: Some(1),
        disc_number: Some(1),
        duration_secs: Some(200),
        year: None,
        recording_mbid: None,
        image_url: None,
        part_key: part.map(str::to_owned),
        format: None,
        bit_depth: None,
    };
    let tracks = vec![track("1", Some("/library/parts/1")), track("2", None)];

    let first = sink
        .import(
            "u-ada",
            SourceName::Plex,
            "pl9",
            "Road Trip",
            tracks.clone(),
        )
        .await
        .unwrap();
    assert_eq!((first.tracks_imported, first.tracks_failed), (1, 1));
    let again = sink
        .import("u-ada", SourceName::Plex, "pl9", "Road Trip", tracks)
        .await
        .unwrap();
    assert!(again.already_imported);
    assert_eq!(again.local_playlist_id, first.local_playlist_id);

    let (_, detail) = call(
        &rig.app(),
        Method::GET,
        &format!("/api/v3/playlists/{}", first.local_playlist_id),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(detail["source_ref"], "plex:pl9");
    assert_eq!(detail["tracks"][0]["track_source_id"], "/library/parts/1");
    assert_eq!(detail["tracks"][0]["plex_rating_key"], "1");
}

/// An album landing links the entries every playlist has for it, whoever
/// owns the playlist, with no one opening it first: what apps read, as
/// they never resolve sources themselves (#788). A playlist whose only
/// such entry names a source it does not list (a YouTube radio save) is
/// found too. The albums join each owner's library, and an approved Spotify
/// sync approves only the songs it took: one added to the same list by hand
/// waits for an admin.
#[tokio::test]
async fn a_landing_links_every_playlist_without_a_visit() {
    use droppedneedle_catalog::collections::service::CollectionsService;
    use droppedneedle_catalog::collections::store::playlists::{
        NewEntry, PlaylistStore, SourceAlbum, SourceEntry, SourcePlace, Written,
    };
    const GROUP: &str = "0a0b0c0d-0001-4000-8000-000000000001";
    const MISSING: &str = "0a0b0c0d-0001-4000-8000-000000000002";
    const SYNCED: &str = "0a0b0c0d-0001-4000-8000-000000000003";
    let rig = Rig::open().await;
    let app = rig.app();
    let entry = |name: &str, album_id: &str, track_number: i32| {
        json!({"track_name": name, "artist_name": "Aurora", "album_name": "First Light",
               "album_id": album_id, "source_type": "", "track_number": track_number})
    };
    let radio_save = |name: &str, album_id: &str, track_number: i32| {
        let mut saved = entry(name, album_id, track_number);
        saved["source_type"] = json!("youtube");
        saved["track_source_id"] = json!("yt-2");
        saved
    };
    let mut playlists = Vec::new();
    for (user, tracks) in [
        (
            ADA,
            json!([entry("Opener", GROUP, 1), entry("Opener", MISSING, 1)]),
        ),
        (
            BOB,
            json!([
                radio_save("Second Song", GROUP, 2),
                entry("Harbour", SYNCED, 1)
            ]),
        ),
    ] {
        let (_, created) = call(
            &app,
            Method::POST,
            "/api/v3/playlists",
            Some(user),
            Some(json!({"name": "Road Trip"})),
        )
        .await;
        let one = format!("/api/v3/playlists/{}", created["id"].as_str().unwrap());
        call(
            &app,
            Method::POST,
            &format!("{one}/tracks"),
            Some(user),
            Some(json!({ "tracks": tracks })),
        )
        .await;
        playlists.push((user, one));
    }
    let state = rig.state();
    let pass = || async {
        CollectionsService::new(&state)
            .link_library_everywhere()
            .await
            .unwrap()
    };
    assert_eq!(pass().await, 0, "nothing to link before the album lands");

    // Both owners keep their own library and their adds wait for an admin,
    // who approved the Spotify sync of both lists. Ada's takes a song she
    // had already added by hand under the same name; Bob's takes one on the
    // album his own "Harbour" is on.
    let ids: Vec<String> = playlists
        .iter()
        .map(|(_, one)| one.rsplit('/').next().unwrap_or_default().to_owned())
        .collect();
    let (adas, bobs) = (ids[0].clone(), ids[1].clone());
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed restricted owners",
            move |tx| {
                tx.execute(
                    "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
                     WHERE id IN ('u-ada', 'u-bob')",
                    [],
                )?;
                for id in ids {
                    tx.execute(
                        "INSERT INTO acquire_playlist_syncs (playlist_id, enabled, enabled_at, \
                         next_check_at, grant_state) VALUES (?1, 1, 1, 1, 'approved')",
                        [id],
                    )?;
                }
                let mut sql = format!(
                    "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                     updated_at) VALUES ('art-s', 'Aurora', 'aurora', 'group', 1, 1); \
                     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                     album_artist_id, grouping_source, created_at, updated_at) VALUES \
                     ('alb-s', 'r1', 'gs', 'S', 's', 'art-s', 'automatic', 1, 1), \
                     ('alb-i', 'r1', 'gi', 'I', 'i', 'art-s', 'automatic', 1, 1), \
                     ('alb-h', 'r1', 'gh', 'H', 'h', 'art-s', 'automatic', 1, 1), \
                     ('alb-o', 'r1', 'go', 'O', 'o', 'art-s', 'automatic', 1, 1); \
                     INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, decision_source, selected_at) VALUES \
                     ('alb-s', 'musicbrainz', '{SYNCED}', 'automatic', 1);"
                );
                for (id, album, title, number) in [
                    ("trk-s1", "alb-s", "Harbour", 1),
                    ("trk-s2", "alb-s", "Lanterns", 2),
                    ("trk-i", "alb-i", "Inlet", 1),
                    ("trk-h", "alb-h", "Hollow", 1),
                    ("trk-o", "alb-o", "Outro", 1),
                ] {
                    sql.push_str(&format!(
                        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                         relative_path, path_hash, file_size_bytes, file_mtime_ns, \
                         stat_revision, title, title_folded, album_title, album_title_folded, \
                         disc_number, track_number, file_format, availability, ingest_source, \
                         imported_at, membership_source) VALUES ('{id}', '{album}', 'r1', \
                         '/m/{id}.flac', '{id}.flac', 'h-{id}', 1, 1, 's-{id}', '{title}', \
                         '{title}', 'T', 't', 1, {number}, 'flac', 'indexed', 'scan', 1, \
                         'automatic');"
                    ));
                }
                tx.execute_batch(&sql)?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    let store = PlaylistStore::new(CollectionsDb::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    // A song the sync takes: waiting for its album, or with its file known.
    let take = |owner: &'static str, list: String, title: &str, album: &str, file: Option<&str>| {
        let song = SourceEntry {
            song_id: format!("sp-{title}"),
            album: SourceAlbum::default(),
            entry: NewEntry {
                track_name: title.to_owned(),
                artist_name: "Aurora".to_owned(),
                album_name: "First Light".to_owned(),
                album_id: Some(album.to_owned()),
                source_type: file.map_or("", |_| "local").to_owned(),
                track_source_id: file.map(str::to_owned),
                library_file_id: file.map(str::to_owned),
                ..NewEntry::default()
            },
            album_pick: None,
        };
        let store = store.clone();
        async move {
            match store
                .owned_by(owner)
                .append_from_source(&list, vec![song], SourcePlace::End)
                .await
                .unwrap()
            {
                Written::Done(taken) => (taken.added.len(), taken.seeded),
                Written::Missing | Written::Refused => panic!("the list is {owner}'s"),
            }
        }
    };
    assert_eq!(
        take("u-ada", adas, "Opener", GROUP, None).await,
        (0, 1),
        "paired with the entry she added"
    );
    assert_eq!(
        take("u-bob", bobs.clone(), "Lanterns", SYNCED, None).await,
        (1, 0)
    );
    rig.seed_owned_album(GROUP).await;
    assert_eq!(pass().await, 4);
    let holding = || async {
        rig.runtime
            .db()
            .read("holding", |conn| {
                let mut statement = conn.prepare(
                    "SELECT user_id || ' ' || local_album_id || ' ' || state \
                     FROM library_user_albums ORDER BY user_id, local_album_id",
                )?;
                let rows = statement.query_map([], |row| row.get(0))?;
                Ok::<Vec<String>, droppedneedle_kernel::db::DbError>(
                    rows.collect::<Result<_, _>>()?,
                )
            })
            .await
            .unwrap()
    };
    assert_eq!(
        holding().await,
        [
            "u-ada alb-a asked",
            "u-bob alb-a asked",
            "u-bob alb-s added"
        ],
        "linked: the sync's own song is approved, hand-added ones wait"
    );
    let mut files = Vec::new();
    for (user, one) in &playlists {
        let (_, detail) = call(&app, Method::GET, one, Some(*user), None).await;
        for track in detail["tracks"].as_array().unwrap() {
            files.push(track["library_file_id"].as_str().map(str::to_owned));
        }
    }
    assert_eq!(
        files,
        [
            Some("trk-a1".to_owned()),
            None,
            Some("trk-a2".to_owned()),
            Some("trk-s1".to_owned()),
            Some("trk-s2".to_owned()),
        ],
        "both owners' entries for the albums, and only those"
    );
    assert_eq!(pass().await, 0, "a second pass finds nothing left to link");

    // The same holds for songs whose file is known as they are written.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{}/tracks", playlists[1].1),
        Some(BOB),
        Some(
            json!({"tracks": [{"track_name": "Hollow", "artist_name": "Aurora",
                "album_name": "H", "source_type": "local", "track_source_id": "trk-h"}]}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        take("u-bob", bobs.clone(), "Inlet", MISSING, Some("trk-i")).await,
        (1, 0)
    );
    assert_eq!(
        holding().await,
        [
            "u-ada alb-a asked",
            "u-bob alb-a asked",
            "u-bob alb-h asked",
            "u-bob alb-i added",
            "u-bob alb-s added",
        ],
        "inserted: the sync's own song is approved, a hand-added one waits"
    );

    // With the sync turned off its approval covers nothing more.
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "sync off",
            |tx| {
                tx.execute("UPDATE acquire_playlist_syncs SET enabled = 0", [])?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    take("u-bob", bobs, "Outro", MISSING, Some("trk-o")).await;
    assert!(holding().await.contains(&"u-bob alb-o asked".to_owned()));
}

/// An imported entry with no source yet links to the library's copy once
/// its album is in (#759): resolving sources points it at the indexed track
/// at its disc and track number on an album owning its release group, when
/// the titles agree, else at the track titled the same elsewhere on that
/// album. An entry whose source lists none it plays from links the same
/// way: one with an id to play it by keeps that source after the library,
/// one without becomes the library's. Entries with a source they list, a
/// local entry that names its file (as v2 left some, with no link), a
/// disagreeing title or an album the library lacks stay as they are, and a
/// reader of a public playlist links nothing.
#[tokio::test]
async fn resolving_sources_links_imported_entries_to_the_library() {
    const GROUP: &str = "0a0b0c0d-0001-4000-8000-000000000001";
    const MISSING: &str = "0a0b0c0d-0001-4000-8000-000000000002";
    let rig = Rig::open().await;
    rig.seed_owned_album(GROUP).await;
    let app = rig.app();
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Road Trip"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let entry = |name: &str, album_id: &str, track_number: i32| {
        json!({"track_name": name, "artist_name": "Aurora", "album_name": "First Light",
               "album_id": album_id, "source_type": "", "track_number": track_number})
    };
    let mut sourced = entry("Opener", GROUP, 1);
    sourced["source_type"] = json!("youtube");
    sourced["track_source_id"] = json!("yt-1");
    sourced["available_sources"] = json!(["youtube"]);
    let mut unlisted = entry("Second Song", GROUP, 7);
    unlisted["source_type"] = json!("youtube");
    unlisted["track_source_id"] = json!("yt-2");
    let mut unplayable = entry("Opener", GROUP, 1);
    unplayable["source_type"] = json!("youtube");
    unplayable["available_sources"] = json!([]);
    let mut carried = entry("Opener", GROUP, 1);
    carried["source_type"] = json!("local");
    carried["track_source_id"] = json!("v2-file");
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{id}/tracks"),
        Some(ADA),
        Some(json!({"tracks": [
            entry("Opener", GROUP, 1),
            entry("Nightfall", GROUP, 2),
            sourced,
            entry("Opener", MISSING, 1),
            entry("Second Song", GROUP, 7),
            unlisted,
            unplayable,
            carried,
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "unlink the carried entry",
            |tx| {
                tx.execute(
                    "UPDATE catalog_playlist_tracks SET library_file_id = NULL \
                     WHERE track_source_id = 'v2-file'",
                    [],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    let resolve = format!("/api/v3/playlists/{id}/resolve-sources");
    let one = format!("/api/v3/playlists/{id}");
    let linked = |detail: &Value| {
        detail["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|track| {
                (
                    track["source_type"].as_str().unwrap().to_owned(),
                    track["library_file_id"].as_str().map(str::to_owned),
                )
            })
            .collect::<Vec<_>>()
    };

    call(
        &app,
        Method::PATCH,
        &format!("{one}/visibility"),
        Some(ADA),
        Some(json!({"is_public": true})),
    )
    .await;
    let (status, _) = call(&app, Method::POST, &resolve, Some(BOB), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, detail) = call(&app, Method::GET, &one, Some(ADA), None).await;
    assert!(
        linked(&detail).iter().all(|(_, file)| file.is_none()),
        "a reader links nothing"
    );

    let (status, answer) = call(&app, Method::POST, &resolve, Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, detail) = call(&app, Method::GET, &one, Some(ADA), None).await;
    let first = detail["tracks"][0]["id"].as_str().unwrap();
    assert_eq!(answer["sources"][first], json!(["local"]));
    assert_eq!(detail["tracks"][0]["track_source_id"], "trk-a1");
    assert_eq!(
        linked(&detail),
        [
            ("local".to_owned(), Some("trk-a1".to_owned())),
            (String::new(), None),
            ("youtube".to_owned(), None),
            (String::new(), None),
            ("local".to_owned(), Some("trk-a2".to_owned())),
            ("youtube".to_owned(), Some("trk-a2".to_owned())),
            ("local".to_owned(), Some("trk-a1".to_owned())),
            ("local".to_owned(), None),
        ]
    );
    assert_eq!(detail["tracks"][7]["track_source_id"], "v2-file");
    let kept = &detail["tracks"][5];
    assert_eq!(kept["track_source_id"], "yt-2", "{kept}");
    assert_eq!(kept["available_sources"], json!(["local", "youtube"]));
    let replaced = &detail["tracks"][6];
    assert_eq!(replaced["track_source_id"], "trk-a1", "{replaced}");
    assert_eq!(replaced["available_sources"], json!(["local"]));
}

/// A song whose own album the library lacks still links when the library
/// holds its exact recording on another album: the entry plays that copy.
/// A recording held only under a guessed match is not held, so its entry
/// stays unlinked.
#[tokio::test]
async fn a_recording_held_on_another_album_links_its_song() {
    use droppedneedle_catalog::collections::service::CollectionsService;
    const GROUP: &str = "0a0b0c0d-0001-4000-8000-000000000001";
    const ELSEWHERE: &str = "0a0b0c0d-0001-4000-8000-0000000000f1";
    const HELD: &str = "0a0b0c0d-0001-4000-8000-0000000000a1";
    const GUESSED: &str = "0a0b0c0d-0001-4000-8000-0000000000a2";
    let rig = Rig::open().await;
    let app = rig.app();
    let entry = |name: &str, recording: &str| {
        json!({"track_name": name, "artist_name": "Aurora", "album_name": "Elsewhere",
               "album_id": ELSEWHERE, "source_type": "", "track_number": 1,
               "recording_mbid": recording})
    };
    let (_, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Road Trip"})),
    )
    .await;
    let one = format!("/api/v3/playlists/{}", created["id"].as_str().unwrap());
    call(
        &app,
        Method::POST,
        &format!("{one}/tracks"),
        Some(ADA),
        Some(json!({"tracks": [entry("Opener", HELD), entry("Aurora", GUESSED)]})),
    )
    .await;

    rig.seed_owned_album(GROUP).await;
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed other albums' recordings",
            |tx| {
                tx.execute_batch(&format!(
                    "UPDATE local_album_external_identities SET release_mbid = 'rel-a' \
                     WHERE local_album_id = 'alb-a'; \
                     INSERT INTO local_track_external_identities (local_track_id, provider, \
                     recording_mbid, decision_source, selected_at) \
                     VALUES ('trk-a1', 'musicbrainz', '{HELD}', 'automatic', 1); \
                     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                     album_artist_id, grouping_source, created_at, updated_at) VALUES \
                     ('alb-g', 'r1', 'gg', 'Elsewhere', 'elsewhere', 'art-a', 'automatic', 1, 1); \
                     INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                     ('alb-g', 'musicbrainz', '{GROUP}', 'rel-g', 'automatic', 1); \
                     INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     title, title_folded, album_title, album_title_folded, file_format, \
                     availability, ingest_source, imported_at, membership_source) VALUES \
                     ('trk-g1', 'alb-g', 'r1', '/m/g1.flac', 'g1.flac', 'hg1', 1, 1, 'sg1', \
                     'Aurora', 'aurora', 'Elsewhere', 'elsewhere', 'flac', 'indexed', \
                     'scan', 1, 'automatic'); \
                     INSERT INTO local_track_external_identities (local_track_id, provider, \
                     recording_mbid, decision_source, selected_at) \
                     VALUES ('trk-g1', 'musicbrainz', '{GUESSED}', 'automatic', 1); \
                     INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                     updated_at) VALUES ('alb-g', 'unconfirmed', 'LOW_CONFIDENCE', 1);"
                ))?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let state = rig.state();
    let pass = || async {
        CollectionsService::new(&state)
            .link_library_everywhere()
            .await
            .unwrap()
    };
    assert_eq!(pass().await, 1, "the held recording links its entry");
    let (_, detail) = call(&app, Method::GET, &one, Some(ADA), None).await;
    assert_eq!(detail["tracks"][0]["library_file_id"], "trk-a1");
    assert!(
        detail["tracks"][1]["library_file_id"].is_null(),
        "a guess holds nothing: {detail}"
    );
    assert_eq!(pass().await, 0, "a second pass finds nothing left to link");
}

#[tokio::test]
async fn recent_releases_and_unseen_count_exclude_future_releases() {
    use droppedneedle_kernel::test_support::ManualClock;
    use std::sync::Arc;

    let ms = |year: i32, month: u8, day: u8| -> i64 {
        let month = time::Month::try_from(month).unwrap();
        time::Date::from_calendar_date(year, month, day)
            .unwrap()
            .with_hms(12, 0, 0)
            .unwrap()
            .assume_utc()
            .unix_timestamp()
            * 1_000
    };

    let rig = Rig::open().await;
    let clock = Arc::new(ManualClock::at(ms(2026, 12, 1)));
    let state = CollectionsState::new(
        CollectionsDb::new(rig.runtime.db().clone(), clock.clone()),
        droppedneedle_catalog::local::store::LocalCatalog::new(rig.runtime.db().clone()),
        droppedneedle_kernel::jobs::queue::JobQueue::new(rig.runtime.db().clone(), clock.clone()),
        crate::common::config_store(&rig.dir).live(),
        crate::common::config_store(&rig.dir).live(),
    );
    let app = collections::routes().with_state(state).into_router();

    let artist = "11111111-1111-4111-8111-111111111111";
    let disc_old = ms(2026, 10, 2);
    let disc_past = ms(2026, 11, 20);
    let disc_undated = ms(2026, 11, 25);
    let disc_future = ms(2026, 11, 30);
    let disc_today = ms(2026, 12, 1);

    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed follow releases",
            move |tx| {
                tx.execute(
                    "INSERT INTO acquire_followed_artists \
                     (user_id, artist_mbid, artist_mbid_lower, artist_name, auto_download, \
                      followed_at, updated_at) \
                     VALUES ('u-ada', ?1, ?1, 'Aurora', 0, 1, 1)",
                    rusqlite::params![artist],
                )?;
                let rows: &[(&str, &str, Option<&str>, i64)] = &[
                    ("rg-old", "Old Record", Some("2026-10-01"), disc_old),
                    ("rg-past", "Recent Record", Some("2026-11-20"), disc_past),
                    ("rg-today", "Today Record", Some("2026-12-01"), disc_today),
                    ("rg-undated", "Undated Record", None, disc_undated),
                    (
                        "rg-future",
                        "Future Record",
                        Some("2026-12-15"),
                        disc_future,
                    ),
                ];
                for &(rg, title, date, discovered_at) in rows {
                    tx.execute(
                        "INSERT INTO acquire_new_release_feed \
                         (release_group_mbid_lower, release_group_mbid, artist_mbid_lower, \
                          artist_name, title, first_release_date, discovered_at) \
                         VALUES (?1, ?1, ?2, 'Aurora', ?3, ?4, ?5)",
                        rusqlite::params![rg, artist, title, date, discovered_at],
                    )?;
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let item_ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["release_group_mbid"].as_str().unwrap().to_owned())
            .collect()
    };

    // On 2026-12-01: Last 30 days keeps today, past-in-window and undated,
    // and leaves out both future-dated and older-than-window releases.
    let (status, recent) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/recent?days=30&limit=50",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    assert_eq!(recent["total"], 3, "{recent}");
    assert_eq!(item_ids(&recent), ["rg-today", "rg-past", "rg-undated"]);

    // Unseen count counts the 4 released rows, not the unreleased future one.
    let (status, unseen) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/unseen-count",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unseen}");
    assert_eq!(unseen["count"], 4, "{unseen}");

    // Visiting on 2026-12-05 clears the badge while rg-future is still unreleased.
    clock.set(ms(2026, 12, 5));
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v3/following/new-releases/seen",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, unseen) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/unseen-count",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(unseen["count"], 0, "{unseen}");

    // On release day (2026-12-15), rg-future enters Last 30 days and becomes unseen.
    clock.set(ms(2026, 12, 15));
    let (_, recent) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/recent?days=30&limit=50",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(recent["total"], 4, "{recent}");
    assert_eq!(
        item_ids(&recent),
        ["rg-future", "rg-today", "rg-past", "rg-undated"]
    );
    let (_, unseen) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/unseen-count",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(unseen["count"], 1, "{unseen}");

    // Marking seen on release day clears it back to zero.
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/v3/following/new-releases/seen",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, unseen) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/unseen-count",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(unseen["count"], 0, "{unseen}");
}

#[tokio::test]
async fn store_faults_render_fixed_500_envelopes() {
    let rig = Rig::open().await;
    // Every read below fails inside SQLite on a table that is not there.
    crate::common::break_schema(
        rig.runtime.db(),
        "ALTER TABLE catalog_playlists RENAME TO gone_playlists; \
         ALTER TABLE catalog_user_favorites RENAME TO gone_favorites; \
         ALTER TABLE acquire_followed_artists RENAME TO gone_follows;",
    )
    .await;
    let scope = TestApp::start("reads-collections-faults").await;
    let app = scope.request_scope(collections::routes().with_state(rig.state()).into_router());
    for uri in ["/api/v3/playlists", "/api/v3/following/artists"] {
        let (status, headers, bytes) =
            send(&app, Some(ADMIN), request(Method::GET, uri, None)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}");
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["message"], "Internal server error");
        assert_eq!(
            body["error"]["details"]["error_id"],
            headers["x-request-id"].to_str().unwrap()
        );
        let raw = String::from_utf8(bytes).unwrap();
        assert!(!raw.contains("table"), "{raw}");
    }
}

/// Folders are each person's own. A person files any playlist they may
/// read, theirs or another's, and nobody else sees their folders or can
/// use them: another's folder and a playlist they may not read are not
/// found. A folder can't go inside itself, however deep; a rename leaves
/// it in place and a `null` parent moves it to the top. Deleting one moves
/// its folders up a level, puts its playlists back at the top and touches
/// no playlist. Two folders may hold one playlist, and a move keeps one. A
/// placement of a playlist that stops being readable is no longer shown.
#[tokio::test]
async fn playlist_folders_are_each_persons_own() {
    let rig = Rig::open().await;
    let app = rig.app();
    let make = |name: &'static str, who: Identity| {
        let app = app.clone();
        async move {
            let (_, made) = call(
                &app,
                Method::POST,
                "/api/v3/playlists",
                Some(who),
                Some(json!({"name": name})),
            )
            .await;
            made["id"].as_str().unwrap().to_owned()
        }
    };
    let road = make("Road Trip", ADA).await;
    let bobs = make("Bob's Mix", BOB).await;
    let folder = |made: &Value, name: &str| -> String {
        made["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|folder| folder["name"] == name)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (status, made) = call(
        &app,
        Method::POST,
        "/api/v3/playlist-folders",
        Some(ADA),
        Some(json!({"name": " Trips "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let trips = folder(&made, "Trips");
    let (_, made) = call(
        &app,
        Method::POST,
        "/api/v3/playlist-folders",
        Some(ADA),
        Some(json!({"name": "Summer", "parent_id": trips})),
    )
    .await;
    let summer = folder(&made, "Summer");
    let (status, filed) = call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{road}/folder"),
        Some(ADA),
        Some(json!({"folder_id": summer})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filed}");
    assert_eq!(
        filed["placements"],
        json!([{"playlist_id": road, "folder_id": summer, "sort_order": 1}])
    );
    // A playlist sits in one folder: filing it in another moves it.
    let (status, moved) = call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{road}/folder"),
        Some(ADA),
        Some(json!({"folder_id": trips})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        moved["placements"],
        json!([{"playlist_id": road, "folder_id": trips, "sort_order": 2}])
    );
    let (status, filed) = call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{road}/folder"),
        Some(ADA),
        Some(json!({"folder_id": summer})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filed}");

    let (_, theirs) = call(
        &app,
        Method::GET,
        "/api/v3/playlist-folders",
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(
        theirs,
        json!({"folders": [], "placements": []}),
        "unseen by others"
    );
    for (method, uri, body) in [
        (
            Method::PATCH,
            format!("/api/v3/playlist-folders/{trips}"),
            Some(json!({"name": "Mine"})),
        ),
        (
            Method::DELETE,
            format!("/api/v3/playlist-folders/{trips}"),
            None,
        ),
        (
            Method::PUT,
            format!("/api/v3/playlists/{bobs}/folder"),
            Some(json!({"folder_id": trips})),
        ),
        (
            Method::PUT,
            format!("/api/v3/playlists/{road}/folder"),
            Some(json!({"folder_id": null})),
        ),
        (
            Method::POST,
            "/api/v3/playlist-folders".to_owned(),
            Some(json!({"name": "In", "parent_id": trips})),
        ),
    ] {
        let (status, _) = call(&app, method.clone(), &uri, Some(BOB), body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
    }

    let (status, _) = call(
        &app,
        Method::PATCH,
        &format!("/api/v3/playlist-folders/{trips}"),
        Some(ADA),
        Some(json!({"parent_id": summer})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "not inside itself");

    call(
        &app,
        Method::PATCH,
        &format!("/api/v3/playlists/{bobs}/visibility"),
        Some(BOB),
        Some(json!({"is_public": true})),
    )
    .await;
    let (status, _) = call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{bobs}/folder"),
        Some(ADA),
        Some(json!({"folder_id": trips})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "another's public playlist files");

    let (status, left) = call(
        &app,
        Method::DELETE,
        &format!("/api/v3/playlist-folders/{trips}"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(
        left["folders"],
        json!([{"id": summer, "name": "Summer", "parent_id": null, "sort_order": 1}]),
        "its folder moves up a level"
    );
    assert_eq!(
        left["placements"],
        json!([{"playlist_id": road, "folder_id": summer, "sort_order": 1}]),
        "the playlist filed only there shows at the top"
    );
    assert_eq!(left["folders"].as_array().unwrap().len(), 1);
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/v3/playlists/{bobs}"),
        Some(BOB),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "no playlist is touched");

    call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{bobs}/folder"),
        Some(ADA),
        Some(json!({"folder_id": summer})),
    )
    .await;
    call(
        &app,
        Method::PATCH,
        &format!("/api/v3/playlists/{bobs}/visibility"),
        Some(BOB),
        Some(json!({"is_public": false})),
    )
    .await;
    let (_, now) = call(
        &app,
        Method::GET,
        "/api/v3/playlist-folders",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(
        now["placements"],
        json!([{"playlist_id": road, "folder_id": summer, "sort_order": 1}]),
        "a playlist she may no longer read is not shown"
    );

    // A folder can't go into a folder it holds, however deep.
    let folders_now = |made: &Value| -> Vec<(String, String, Value)> {
        made["folders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|folder| {
                (
                    folder["id"].as_str().unwrap().to_owned(),
                    folder["name"].as_str().unwrap().to_owned(),
                    folder["parent_id"].clone(),
                )
            })
            .collect()
    };
    let parent_of = |made: &Value, id: &str| -> Value {
        folders_now(made)
            .into_iter()
            .find(|(folder, _, _)| folder == id)
            .unwrap()
            .2
    };
    let make_folder = |name: &'static str, parent: Option<String>| {
        let app = app.clone();
        async move {
            let (status, made) = call(
                &app,
                Method::POST,
                "/api/v3/playlist-folders",
                Some(ADA),
                Some(json!({"name": name, "parent_id": parent})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{made}");
            folder(&made, name)
        }
    };
    let outer = make_folder("Outer", None).await;
    let middle = make_folder("Middle", Some(outer.clone())).await;
    let inner = make_folder("Inner", Some(middle.clone())).await;
    let patch = |id: String, body: Value| {
        let app = app.clone();
        async move {
            call(
                &app,
                Method::PATCH,
                &format!("/api/v3/playlist-folders/{id}"),
                Some(ADA),
                Some(body),
            )
            .await
        }
    };
    let (status, _) = patch(outer.clone(), json!({"parent_id": inner})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "not inside its own grandchild"
    );

    // A rename leaves the folder where it is; `null` moves it to the top.
    let (status, renamed) = patch(inner.clone(), json!({"name": "Deepest"})).await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(
        parent_of(&renamed, &inner),
        json!(middle),
        "rename keeps it"
    );
    let (status, lifted) = patch(inner.clone(), json!({"parent_id": null})).await;
    assert_eq!(status, StatusCode::OK, "{lifted}");
    assert_eq!(parent_of(&lifted, &inner), Value::Null, "null is the top");
    assert!(
        folders_now(&lifted)
            .iter()
            .any(|(id, name, _)| *id == inner && name == "Deepest"),
        "a move keeps its name"
    );
    let (status, _) = patch(inner.clone(), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "nothing to change");
    let (status, _) = patch(inner.clone(), json!({"parent_id": middle})).await;
    assert_eq!(status, StatusCode::OK);

    // Deleting a folder that holds a folder and a playlist moves the
    // folder up one level and puts the playlist back at the top.
    call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{road}/folder"),
        Some(ADA),
        Some(json!({"folder_id": middle})),
    )
    .await;
    let (status, left) = call(
        &app,
        Method::DELETE,
        &format!("/api/v3/playlist-folders/{middle}"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(parent_of(&left, &inner), json!(outer), "up one level");
    assert_eq!(left["placements"], json!([]), "the playlist is at the top");

    // A placement is one per person, playlist and folder, so two folders
    // may hold the same playlist; the web UI's move keeps one.
    let place = |folder: Option<String>, sort_order: i64| {
        let (road, folder) = (road.clone(), folder.clone());
        rig.runtime.db().write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed placement",
            move |tx| {
                tx.execute(
                    "INSERT INTO catalog_playlist_placements \
                     (user_id, playlist_id, folder_id, sort_order, placed_at) \
                     VALUES ('u-ada', ?1, ?2, ?3, 1)",
                    rusqlite::params![road, folder, sort_order],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
    };
    place(Some(summer.clone()), 7).await.unwrap();
    place(Some(outer.clone()), 8).await.unwrap();
    place(None, 9).await.unwrap();
    assert!(
        place(Some(summer.clone()), 10).await.is_err(),
        "once a folder"
    );
    assert!(place(None, 11).await.is_err(), "once at the top");
    let (_, both) = call(
        &app,
        Method::GET,
        "/api/v3/playlist-folders",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(
        both["placements"],
        json!([
            {"playlist_id": road, "folder_id": summer, "sort_order": 7},
            {"playlist_id": road, "folder_id": outer, "sort_order": 8},
            {"playlist_id": road, "folder_id": null, "sort_order": 9},
        ])
    );
    let (status, moved) = call(
        &app,
        Method::PUT,
        &format!("/api/v3/playlists/{road}/folder"),
        Some(ADA),
        Some(json!({"folder_id": inner})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        moved["placements"],
        json!([{"playlist_id": road, "folder_id": inner, "sort_order": 1}]),
        "a move takes it out of every other place"
    );
}

/// `PlaylistSummary.sync_attention` is populated in one batched read for the
/// owner's enabled Spotify and ListenBrainz playlists that need attention
/// (stopped or held), omitted for healthy or disabled syncs, and strictly never
/// leaked to non-owners (including admins) viewing the same public playlists.
#[tokio::test]
async fn playlist_summary_sync_attention_is_owner_only() {
    let rig = Rig::open().await;
    // Enable Spotify credentials so `spotify_off` does not mask specific failure/hold kinds.
    let settings = crate::common::config_store(&rig.dir);
    settings
        .save_secret_blocking(
            droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings {
                client_id: "cid".to_owned(),
                client_secret: droppedneedle_kernel::runtime_config::Secret::new("csec"),
                enabled: true,
                spotify_redirect_origin: String::new(),
            },
        )
        .expect("spotify settings save");
    let app = rig.app();

    let create_public = |name: &'static str, source_ref: Option<&'static str>| {
        let app = app.clone();
        async move {
            let mut body = json!({"name": name});
            if let Some(sr) = source_ref {
                body["source_ref"] = json!(sr);
            }
            let (status, created) = call(
                &app,
                Method::POST,
                "/api/v3/playlists",
                Some(ADA),
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            let id = created["id"].as_str().unwrap().to_owned();
            let (status, _) = call(
                &app,
                Method::PATCH,
                &format!("/api/v3/playlists/{id}/visibility"),
                Some(ADA),
                Some(json!({"is_public": true})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            id
        }
    };

    let pl_failed = create_public("Failed Sync", Some("spotify:pl-failed")).await;
    let pl_held = create_public("Held Sync", Some("spotify:pl-held")).await;
    let pl_pending_held =
        create_public("Pending Grant Held", Some("spotify:pl-pending-held")).await;
    let pl_ok = create_public("Healthy Sync", Some("spotify:pl-ok")).await;
    let pl_off = create_public("Off Sync", Some("spotify:pl-off")).await;
    let pl_lb_failed = create_public("LB Failed Sync", Some("listenbrainz:pl-lb-failed")).await;
    let pl_lb_ok = create_public("LB Healthy Sync", Some("listenbrainz:pl-lb-ok")).await;
    let pl_local = create_public("Local List", None).await;

    let (f_id, h_id, ph_id, ok_id, off_id, lb_f_id, lb_ok_id) = (
        pl_failed.clone(),
        pl_held.clone(),
        pl_pending_held.clone(),
        pl_ok.clone(),
        pl_off.clone(),
        pl_lb_failed.clone(),
        pl_lb_ok.clone(),
    );
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed sync rows",
            move |tx| {
                tx.execute(
                    "INSERT INTO acquire_playlist_syncs \
                     (playlist_id, enabled, whole_albums, enabled_at, next_check_at, \
                      grant_state, hold, failure) \
                     VALUES (?1, 1, 0, 100, 200, 'approved', NULL, 'not_linked'), \
                            (?2, 1, 0, 100, 200, 'approved', 'quota', NULL), \
                            (?3, 1, 0, 100, 200, 'pending', 'quota', NULL), \
                            (?4, 1, 0, 100, 200, 'approved', NULL, NULL), \
                            (?5, 0, 0, 100, 200, 'approved', NULL, 'not_linked'), \
                            (?6, 1, 0, 100, 200, 'approved', NULL, 'not_linked'), \
                            (?7, 1, 0, 100, 200, 'approved', NULL, NULL)",
                    rusqlite::params![f_id, h_id, ph_id, ok_id, off_id, lb_f_id, lb_ok_id],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let by_id = |list: &Value, id: &str| -> Value {
        list["playlists"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("playlist {id} missing from {list}"))
    };

    // Owner sees exact inline sync_attention only for enabled playlists needing attention.
    let (status, ada_list) = call(&app, Method::GET, "/api/v3/playlists", Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK, "{ada_list}");
    assert_eq!(
        by_id(&ada_list, &pl_failed)["sync_attention"],
        json!({"kind": "not_linked", "stopped": true})
    );
    assert_eq!(
        by_id(&ada_list, &pl_lb_failed)["sync_attention"],
        json!({"kind": "not_linked", "stopped": true})
    );
    assert_eq!(
        by_id(&ada_list, &pl_held)["sync_attention"],
        json!({"kind": "hold_quota", "stopped": false})
    );
    for clean in [&pl_pending_held, &pl_ok, &pl_off, &pl_lb_ok, &pl_local] {
        assert!(
            by_id(&ada_list, clean).get("sync_attention").is_none(),
            "clean/pending-grant/disabled/local playlist {clean} must omit sync_attention"
        );
    }

    // Non-owners (regular user and admin) NEVER receive sync_attention on Ada's public playlists.
    for viewer in [BOB, ADMIN] {
        let (status, viewer_list) =
            call(&app, Method::GET, "/api/v3/playlists", Some(viewer), None).await;
        assert_eq!(status, StatusCode::OK, "{viewer_list}");
        for id in [
            &pl_failed,
            &pl_held,
            &pl_pending_held,
            &pl_ok,
            &pl_off,
            &pl_lb_failed,
            &pl_lb_ok,
            &pl_local,
        ] {
            assert!(
                by_id(&viewer_list, id).get("sync_attention").is_none(),
                "non-owner {:?} must never see sync_attention on {id}: {viewer_list}",
                viewer.0
            );
        }
    }

    // Turning Spotify off marks Spotify playlists as source_off without masking ListenBrainz.
    settings
        .save_secret_blocking(
            droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings {
                client_id: "cid".to_owned(),
                client_secret: droppedneedle_kernel::runtime_config::Secret::new("csec"),
                enabled: false,
                spotify_redirect_origin: String::new(),
            },
        )
        .expect("spotify settings disable");
    let app = rig.app();
    let (status, sp_off_list) = call(&app, Method::GET, "/api/v3/playlists", Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK, "{sp_off_list}");
    assert_eq!(
        by_id(&sp_off_list, &pl_failed)["sync_attention"],
        json!({"kind": "source_off", "stopped": true})
    );
    assert_eq!(
        by_id(&sp_off_list, &pl_ok)["sync_attention"],
        json!({"kind": "source_off", "stopped": true})
    );
    assert_eq!(
        by_id(&sp_off_list, &pl_lb_failed)["sync_attention"],
        json!({"kind": "not_linked", "stopped": true})
    );
    assert!(
        by_id(&sp_off_list, &pl_lb_ok)
            .get("sync_attention")
            .is_none(),
        "spotify off must not mark healthy ListenBrainz playlist"
    );

    // Turning Spotify back on and ListenBrainz off marks only ListenBrainz playlists as source_off.
    settings
        .save_secret_blocking(
            droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings {
                client_id: "cid".to_owned(),
                client_secret: droppedneedle_kernel::runtime_config::Secret::new("csec"),
                enabled: true,
                spotify_redirect_origin: String::new(),
            },
        )
        .expect("spotify settings re-enable");
    settings
        .save_blocking(
            droppedneedle_kernel::runtime_config::sections::ListenBrainzSettings {
                reads_enabled: false,
            },
        )
        .expect("listenbrainz settings disable");
    let app = rig.app();
    let (status, lb_off_list) = call(&app, Method::GET, "/api/v3/playlists", Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK, "{lb_off_list}");
    assert_eq!(
        by_id(&lb_off_list, &pl_lb_failed)["sync_attention"],
        json!({"kind": "source_off", "stopped": true})
    );
    assert_eq!(
        by_id(&lb_off_list, &pl_lb_ok)["sync_attention"],
        json!({"kind": "source_off", "stopped": true})
    );
    assert_eq!(
        by_id(&lb_off_list, &pl_failed)["sync_attention"],
        json!({"kind": "not_linked", "stopped": true})
    );
    assert!(
        by_id(&lb_off_list, &pl_ok).get("sync_attention").is_none(),
        "listenbrainz off must not mark healthy Spotify playlist"
    );
}

#[tokio::test]
async fn playlist_mosaic_covers_dedupe_repeated_albums_by_earliest_position() {
    let rig = Rig::open().await;
    let app = rig.app();
    let (status, created) = call(
        &app,
        Method::POST,
        "/api/v3/playlists",
        Some(ADA),
        Some(json!({"name": "Mosaic Mix"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let pl_id = created["id"].as_str().unwrap().to_owned();

    // 3 tracks share cover A, followed by distinct covers B, C, D, and E.
    let tracks = vec![
        json!({"track_name": "A1", "artist_name": "Art A", "album_name": "Alb A", "cover_url": "/api/v3/covers/album/alb-a?size=250"}),
        json!({"track_name": "A2", "artist_name": "Art A", "album_name": "Alb A", "cover_url": "/api/v3/covers/album/alb-a?size=250"}),
        json!({"track_name": "A3", "artist_name": "Art A", "album_name": "Alb A", "cover_url": "/api/v3/covers/album/alb-a?size=250"}),
        json!({"track_name": "B1", "artist_name": "Art B", "album_name": "Alb B", "cover_url": "/api/v3/covers/album/alb-b?size=250"}),
        json!({"track_name": "C1", "artist_name": "Art C", "album_name": "Alb C", "cover_url": "/api/v3/covers/album/alb-c?size=250"}),
        json!({"track_name": "D1", "artist_name": "Art D", "album_name": "Alb D", "cover_url": "/api/v3/covers/album/alb-d?size=250"}),
        json!({"track_name": "E1", "artist_name": "Art E", "album_name": "Alb E", "cover_url": "/api/v3/covers/album/alb-e?size=250"}),
    ];
    let (status, added) = call(
        &app,
        Method::POST,
        &format!("/api/v3/playlists/{pl_id}/tracks"),
        Some(ADA),
        Some(json!({"tracks": tracks})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");

    let expected = json!([
        "/api/v3/covers/album/alb-a?size=250",
        "/api/v3/covers/album/alb-b?size=250",
        "/api/v3/covers/album/alb-c?size=250",
        "/api/v3/covers/album/alb-d?size=250",
    ]);

    let (status, list) = call(&app, Method::GET, "/api/v3/playlists", Some(ADA), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = list["playlists"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == pl_id)
        .expect("playlist listed");
    assert_eq!(
        row["cover_urls"], expected,
        "LIST_COVERS dedupes to 4 distinct tiles"
    );

    let (status, detail) = call(
        &app,
        Method::GET,
        &format!("/api/v3/playlists/{pl_id}"),
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["cover_urls"], expected,
        "PLAYLIST_COVERS dedupes to 4 distinct tiles"
    );
}

#[tokio::test]
async fn upcoming_releases_window_returns_future_soonest_first_and_keeps_recent_and_unseen_unchanged()
 {
    let rig = Rig::open().await;
    let app = rig.app();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let day = |offset_days: i64| -> String {
        let d = time::OffsetDateTime::from_unix_timestamp(now_secs + offset_days * 86_400)
            .unwrap()
            .date();
        format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
    };
    let past_date = day(-5);
    let near_future = day(10);
    let far_future = day(45);
    let owned_future = day(20);
    let now_ms = now_secs * 1_000;

    rig.seed_owned_album("rg-owned-future").await;
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed upcoming feed",
            move |tx| {
                tx.execute(
                    "INSERT INTO acquire_followed_artists (
                       user_id, artist_mbid_lower, artist_mbid, artist_name,
                       auto_download, followed_at, updated_at
                     ) VALUES ('u-ada', 'art-1', 'art-1', 'Aurora', 0, ?1, ?1)",
                    rusqlite::params![now_ms],
                )?;
                for (rg, title, date) in [
                    ("rg-past", "Past Release", Some(past_date.as_str())),
                    ("rg-undated", "Undated Release", None),
                    ("rg-far", "Far Future", Some(far_future.as_str())),
                    ("rg-near", "Near Future", Some(near_future.as_str())),
                    (
                        "rg-owned-future",
                        "Owned Future",
                        Some(owned_future.as_str()),
                    ),
                ] {
                    tx.execute(
                        "INSERT INTO acquire_new_release_feed (
                           release_group_mbid_lower, release_group_mbid, artist_mbid_lower,
                           artist_name, title, primary_type, first_release_date, discovered_at
                         ) VALUES (?1, ?1, 'art-1', 'Aurora', ?2, 'Album', ?3, ?4)",
                        rusqlite::params![rg, title, date, now_ms],
                    )?;
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    // window=upcoming returns strictly future rows ordered soonest-first (ASC).
    let (status, upcoming_all) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/recent?window=upcoming&limit=20",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upcoming_all}");
    let ids: Vec<&str> = upcoming_all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["release_group_mbid"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["rg-near", "rg-owned-future", "rg-far"],
        "upcoming must return strictly future rows soonest-first: {upcoming_all}"
    );
    assert_eq!(upcoming_all["total"], 3);

    // include_owned=false hides owned future albums.
    let (status, upcoming_unowned) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/recent?window=upcoming&include_owned=false&limit=20",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upcoming_unowned}");
    let unowned_ids: Vec<&str> = upcoming_unowned["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["release_group_mbid"].as_str().unwrap())
        .collect();
    assert_eq!(unowned_ids, vec!["rg-near", "rg-far"]);
    assert_eq!(upcoming_unowned["total"], 2);

    // Default / window=recent excludes future rows; unseen-count excludes future rows too.
    let (status, recent) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/recent?days=30&limit=20",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    let recent_ids: Vec<&str> = recent["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["release_group_mbid"].as_str().unwrap())
        .collect();
    assert!(recent_ids.contains(&"rg-past"));
    assert!(recent_ids.contains(&"rg-undated"));
    assert!(!recent_ids.contains(&"rg-near"));
    assert!(!recent_ids.contains(&"rg-far"));

    let (status, unseen) = call(
        &app,
        Method::GET,
        "/api/v3/following/new-releases/unseen-count",
        Some(ADA),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unseen}");
    assert_eq!(
        unseen["count"], 2,
        "only past + undated rows count as unseen, never future releases"
    );
}

#[tokio::test]
async fn placed_albums_include_automatic_and_kept_spotify_but_exclude_own_and_manual() {
    let rig = Rig::open().await;
    rig.runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed placed albums",
            |tx| {
                tx.execute_batch(
                    "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
                     VALUES ('p-placed', 'Placed', 1, 1, 'u-ada'); \
                     INSERT INTO catalog_playlist_tracks \
                     (id, playlist_id, position, track_name, artist_name, album_name, album_id, \
                      source_type, created_at) \
                     VALUES \
                     ('e-auto', 'p-placed', 0, 'Auto', 'Artist', 'Auto Album', \
                      '11111111-1111-4111-8111-111111111111', '', 1), \
                     ('e-kept', 'p-placed', 1, 'Kept', 'Artist', 'Kept Album', \
                      '22222222-2222-4222-8222-222222222222', '', 1), \
                     ('e-own', 'p-placed', 2, 'Own', 'Artist', 'Own Album', \
                      '33333333-3333-4333-8333-333333333333', '', 1), \
                     ('e-manual', 'p-placed', 3, 'Manual', 'Artist', 'Manual Album', \
                      '44444444-4444-4444-8444-444444444444', '', 1); \
                     INSERT INTO catalog_playlist_source_songs \
                     (playlist_id, source_song_id, entry_id, seen_at, album_source_id, \
                      album_title, album_artist, album_kind, album_tracks, album_pick, \
                      followed_up_at, filed_kind, filed_key, look_again_at, looks) \
                     VALUES \
                     ('p-placed', 's-auto', 'e-auto', 1, 'spAuto', 'Auto Album', 'Artist', \
                      'album', 2, NULL, NULL, NULL, NULL, NULL, 0), \
                     ('p-placed', 's-kept', 'e-kept', 1, 'spKept', 'Kept Album', 'Artist', \
                      'album', 2, 'kept_spotify', NULL, NULL, NULL, NULL, 0), \
                     ('p-placed', 's-own', 'e-own', 1, 'spOwn', 'Own Album', 'Artist', \
                      'album', 2, 'own_album', NULL, NULL, NULL, NULL, 0), \
                     ('p-placed', 's-manual', 'e-manual', 1, 'spManual', 'Manual Album', \
                      'Artist', 'album', 2, 'manual', NULL, NULL, NULL, NULL, 0);",
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();
    let store = droppedneedle_catalog::collections::store::PlaylistStore::new(CollectionsDb::new(
        rig.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let placed = store.placed_albums("p-placed").await.unwrap();
    assert_eq!(
        placed.get("spAuto").map(String::as_str),
        Some("11111111-1111-4111-8111-111111111111"),
        "album_pick IS NULL stays placed"
    );
    assert_eq!(
        placed.get("spKept").map(String::as_str),
        Some("22222222-2222-4222-8222-222222222222"),
        "kept_spotify stays placed"
    );
    assert!(
        !placed.contains_key("spOwn"),
        "own_album moved entries are not placed"
    );
    assert!(
        !placed.contains_key("spManual"),
        "manual entries are not automatic placements"
    );
    assert_eq!(placed.len(), 2);
}
