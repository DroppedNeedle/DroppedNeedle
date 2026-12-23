//! Playlist songs the library lacks: a file import keeps them, the
//! identify job finds their album by proof, and the link pass points them
//! at the library once that album lands. Request missing asks for their
//! albums in one press, and a plain user's press waits as one approval
//! card.

use axum::http::StatusCode;
use droppedneedle_testkit::musicbrainz::MockMusicBrainz;
use serde_json::{Value, json};

use crate::common::{Login, TestApp, closed_outbound};

/// The release group the MusicBrainz mock proves _Harbour Lights_ is.
const HARBOUR_LIGHTS: &str = "5907a1b0-0000-4000-8000-000000001001";
/// The recording of _Paper Lanterns_ on it.
const PAPER_LANTERNS: &str = "5907a1b0-0000-4000-8000-000000001101";

/// The app with the MusicBrainz mock as its MusicBrainz source.
async fn app_with_musicbrainz(tag: &str) -> (TestApp, MockMusicBrainz) {
    let musicbrainz = MockMusicBrainz::start().await.expect("the mock serves");
    let app = TestApp::start_with(
        tag,
        droppedneedle::bootstrap::Outbound {
            brainzmash: musicbrainz.base_url(),
            ..closed_outbound()
        },
    )
    .await;
    (app, musicbrainz)
}

/// Import `content` as a CSV playlist named `name` as `who`.
async fn import_csv(app: &TestApp, who: &Login, name: &str, content: &str) -> Value {
    let (status, report) = app
        .call(
            "POST",
            "/api/v3/playlists/import",
            &[("authorization", who.authorization.as_str())],
            Some(json!({"name": name, "format": "csv", "content": content})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{report}");
    report
}

/// The playlist's entries as `(title, album, cover, recording, file)`.
fn entries(app: &TestApp, playlist_id: &str) -> Vec<[Option<String>; 5]> {
    app.db()
        .prepare(
            "SELECT track_name, album_id, cover_url, recording_mbid, library_file_id \
             FROM catalog_playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
        )
        .unwrap()
        .query_map([playlist_id], |row| {
            Ok([
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ])
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A library copy of _Harbour Lights_ with its two songs, as a scan of a
/// matched album leaves it.
async fn land_harbour_lights(app: &TestApp) {
    app.seed(format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a-wf', 'Willow Fen', 'willow fen', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-hl', 'r1', 'alb-hl', 'Harbour Lights', 'harbour lights', 'a-wf', \
         'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
         decision_source, selected_at) VALUES ('alb-hl', '{HARBOUR_LIGHTS}', 'manual', 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, disc_number, track_number, \
         title, title_folded, artist_name, artist_name_folded, album_title, album_title_folded, \
         duration_seconds, availability, file_format, ingest_source, imported_at, \
         membership_source) VALUES \
         ('t-pl', 'alb-hl', 'r1', '/m/hl/01.flac', 'hl/01.flac', 'h-pl', 1, 1, 's', 1, 1, \
         'Paper Lanterns', 'paper lanterns', 'Willow Fen', 'willow fen', 'Harbour Lights', \
         'harbour lights', 200.0, 'indexed', 'flac', 'scan', 1, 'automatic'), \
         ('t-sr', 'alb-hl', 'r1', '/m/hl/02.flac', 'hl/02.flac', 'h-sr', 1, 1, 's', 1, 2, \
         'Salt Road', 'salt road', 'Willow Fen', 'willow fen', 'Harbour Lights', \
         'harbour lights', 210.0, 'indexed', 'flac', 'scan', 1, 'automatic'); \
         UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1;"
    ))
    .await;
}

/// A release group for the journeys, numbered.
fn group(n: u32) -> String {
    format!("a0000000-0000-4000-8000-{n:012}")
}

/// `who` calls `uri` and expects `status`, answering the body.
async fn expect(
    app: &TestApp,
    who: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
    status: StatusCode,
) -> Value {
    let (got, answer) = app.call(method, uri, &[("authorization", who)], body).await;
    assert_eq!(got, status, "{method} {uri}: {answer}");
    answer
}

/// A plain user's ask for album `group`, waiting for approval.
async fn ask_album(app: &TestApp, who: &Login, group: &str) {
    let asked = expect(
        app,
        &who.authorization,
        "POST",
        "/api/v3/requests/albums",
        Some(json!({"musicbrainz_id": group, "artist": "Someone", "album": "Asked"})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(asked["status"], "awaiting_approval", "{asked}");
}

/// Playlist `id` of `owner`, its songs all without a source: each a title
/// and the album found for it, if any.
async fn seed_playlist(app: &TestApp, id: &str, owner: &str, songs: &[(&str, Option<String>)]) {
    let mut sql = format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('{id}', 'Road Trip', 1, 1, '{owner}', 0);"
    );
    for (position, (title, album)) in songs.iter().enumerate() {
        let album = album
            .as_ref()
            .map_or("NULL".to_owned(), |group| format!("'{group}'"));
        sql.push_str(&format!(
            "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, album_id, source_type, created_at) \
             VALUES ('{id}-{position}', '{id}', {position}, '{title}', 'Someone', \
             'Album {position}', {album}, '', 1);"
        ));
    }
    app.seed(sql).await;
}

/// A matched library copy of album `group`, whole: its one file sits on
/// the one track of its edition on file.
async fn hold_album(app: &TestApp, group: &str) {
    app.seed(format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a-held', 'Someone', 'someone', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-held', 'r1', 'alb-held', 'Held', 'held', 'a-held', 'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
         release_mbid, decision_source, selected_at) \
         VALUES ('alb-held', '{group}', 'rel-held', 'manual', 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, disc_number, track_number, \
         title, title_folded, artist_name, artist_name_folded, album_title, album_title_folded, \
         duration_seconds, availability, file_format, ingest_source, imported_at, \
         membership_source) VALUES ('t-held', 'alb-held', 'r1', '/m/held/01.flac', \
         'held/01.flac', 'h-held', 1, 1, 's', 1, 1, 'Held Song', 'held song', 'Someone', \
         'someone', 'Held', 'held', 200.0, 'indexed', 'flac', 'scan', 1, 'automatic'); \
         INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
         release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t-held', 'rec-held', 'rel-held', 'rel-held-1', 'manual', 1);"
    ))
    .await;
    let release = droppedneedle_library::matching::model::Release {
        id: "rel-held".into(),
        release_group_id: group.into(),
        title: "Held".into(),
        tracks: vec![droppedneedle_library::matching::model::ReleaseTrack {
            id: "rel-held-1".into(),
            recording_id: "rec-held".into(),
            title: "Held Song".into(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..Default::default()
        }],
        ..Default::default()
    };
    droppedneedle_library::identify::sqlite::SqliteIdentifyStore::new(
        app.state().acquire.requests.library.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1)),
    )
    .save_release(&release, droppedneedle_kernel::db::Lane::Foreground)
    .expect("edition on file");
}

/// A press of playlist `id` as `who`, under a fresh idempotency key.
async fn press(app: &TestApp, who: &str, id: &str, status: StatusCode) -> Value {
    expect(
        app,
        who,
        "POST",
        &format!("/api/v3/playlists/{id}/request-missing"),
        Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()})),
        status,
    )
    .await
}

/// The status of album `group`'s request.
fn request_status(app: &TestApp, group: &str) -> String {
    app.db()
        .query_row(
            "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
            [group],
            |row| row.get(0),
        )
        .unwrap()
}

/// A plain user's press files, as one batch, the albums of the playlist's
/// missing songs that are new or whose last request was cancelled; owned,
/// live and rejected ones are counted and left alone. It waits as one
/// approval card, counted once, whose albums leave the single approvals
/// list and never show in Discover's batches. One decide approves the
/// ticked albums and rejects the rest in one write, and an album it
/// rejected that someone asks for again is theirs alone. A second press
/// files nothing new; an editor may press and a reader may not; a trusted
/// user's press makes no card; a user near their quota files what fits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_playlist_press_waits_as_one_approval_card() {
    let app = TestApp::start("playlist-press-card").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;
    let (owned, live, rejected, cancelled, first, second) =
        (group(1), group(2), group(3), group(4), group(5), group(6));
    ask_album(&app, &bob, &live).await;
    ask_album(&app, &bob, &rejected).await;
    expect(
        &app,
        &admin,
        "POST",
        &format!("/api/v3/requests/approvals/{rejected}/reject"),
        None,
        StatusCode::OK,
    )
    .await;
    ask_album(&app, &bob, &cancelled).await;
    expect(
        &app,
        &bob.authorization,
        "DELETE",
        &format!("/api/v3/requests/active/{cancelled}"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(request_status(&app, &cancelled), "cancelled");
    hold_album(&app, &owned).await;
    seed_playlist(
        &app,
        "pl-ada",
        &ada.user_id,
        &[
            ("Owned", Some(owned.clone())),
            ("Live", Some(live.clone())),
            ("Rejected", Some(rejected.clone())),
            ("Cancelled", Some(cancelled.clone())),
            ("First A", Some(first.clone())),
            ("First B", Some(first.clone())),
            ("Second", Some(second.clone())),
            ("Unknown", None),
        ],
    )
    .await;

    let pressed = press(&app, &ada.authorization, "pl-ada", StatusCode::ACCEPTED).await;
    let batch_id = pressed["batch_id"].as_str().expect("a batch").to_owned();
    assert_eq!(
        pressed,
        json!({
            "batch_id": batch_id, "requested": 3, "in_library": 1, "already_requested": 1,
            "rejected_before": 1, "over_cap": 0, "over_quota": 0, "needs_approval": true,
        })
    );
    let cards = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/batches",
        None,
        StatusCode::OK,
    )
    .await;
    let card = &cards["cards"][0];
    assert_eq!(cards["cards"].as_array().unwrap().len(), 1, "{cards}");
    assert_eq!(card["id"], batch_id.as_str());
    assert_eq!(card["source"], "playlist");
    assert_eq!(card["name"], "Road Trip");
    assert_eq!(card["waiting"], 3);
    let items: Vec<(&str, u64)> = card["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["musicbrainz_id"].as_str().unwrap(),
                item["song_count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        items,
        [
            (cancelled.as_str(), 1),
            (first.as_str(), 2),
            (second.as_str(), 1)
        ]
    );
    let singles = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals",
        None,
        StatusCode::OK,
    )
    .await;
    let single_ids: Vec<&str> = singles["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["musicbrainz_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        single_ids,
        [live.as_str()],
        "a card's albums are not listed alone"
    );
    let count = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/count",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(count["count"], 2, "one single ask and one card");
    let discover = expect(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/discover/batches",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        discover["batches"],
        json!([]),
        "a press is not a Discover batch"
    );
    expect(
        &app,
        &ada.authorization,
        "GET",
        &format!("/api/v3/discover/batches/{batch_id}"),
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    let state = expect(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/playlists/pl-ada/request-state",
        None,
        StatusCode::OK,
    )
    .await;
    let states: Vec<&str> = state["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["state"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        [
            "album_in_library",
            "awaiting_approval",
            "rejected",
            "awaiting_approval",
            "awaiting_approval",
            "awaiting_approval",
            "awaiting_approval",
            "no_album_yet",
        ]
    );

    let again = press(&app, &ada.authorization, "pl-ada", StatusCode::ACCEPTED).await;
    assert_eq!(again["requested"], 0, "{again}");
    assert_eq!(again["already_requested"], 4, "{again}");
    assert_eq!(again["batch_id"], Value::Null);

    let decided = expect(
        &app,
        &admin,
        "POST",
        &format!("/api/v3/requests/approvals/batches/{batch_id}/decide"),
        Some(json!({"approve": [first, group(99)]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(decided, json!({"approved": 1, "rejected": 2, "skipped": 1}));
    let first_status = request_status(&app, &first);
    assert!(
        !["awaiting_approval", "rejected"].contains(&first_status.as_str()),
        "the ticked album is on its way: {first_status}"
    );
    assert_eq!(request_status(&app, &second), "rejected");
    assert_eq!(request_status(&app, &cancelled), "rejected");
    let cards = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/batches",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cards["cards"], json!([]), "a decided card goes");

    // An album the card rejected, asked for again by someone else, is their
    // own ask: listed alone, and the old card stays gone.
    ask_album(&app, &bob, &second).await;
    let cards = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/batches",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        cards["cards"],
        json!([]),
        "a later ask never revives a card"
    );
    let singles = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals",
        None,
        StatusCode::OK,
    )
    .await;
    let single_ids: Vec<&str> = singles["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["musicbrainz_id"].as_str().unwrap())
        .collect();
    assert_eq!(single_ids, [live.as_str(), second.as_str()], "{singles}");

    // Bob may edit Ada's playlist and Cyra may only read it.
    let cy = app.login_user("cyra").await;
    app.seed(format!(
        "INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) \
         VALUES ('pl-ada', '{}', 1, 1), ('pl-ada', '{}', 0, 1);",
        bob.user_id, cy.user_id
    ))
    .await;
    let edited = press(&app, &bob.authorization, "pl-ada", StatusCode::ACCEPTED).await;
    assert_eq!(edited["requested"], 0, "{edited}");
    press(&app, &cy.authorization, "pl-ada", StatusCode::NOT_FOUND).await;
    expect(
        &app,
        &cy.authorization,
        "GET",
        "/api/v3/playlists/pl-ada/request-state",
        None,
        StatusCode::NOT_FOUND,
    )
    .await;

    // A trusted user's press needs no approval.
    let tess = app.login_user("tess").await;
    expect(
        &app,
        &admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", tess.user_id),
        Some(json!({"role": "trusted"})),
        StatusCode::OK,
    )
    .await;
    seed_playlist(
        &app,
        "pl-tess",
        &tess.user_id,
        &[("Trusted", Some(group(7)))],
    )
    .await;
    let trusted = press(&app, &tess.authorization, "pl-tess", StatusCode::ACCEPTED).await;
    assert_eq!(trusted["requested"], 1, "{trusted}");
    assert_eq!(trusted["needs_approval"], false, "{trusted}");
    let cards = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/batches",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cards["cards"], json!([]), "a trusted press makes no card");

    // A user with room for one more ask files one and counts the other.
    let quin = app.login_user("quin").await;
    expect(
        &app,
        &admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/quota", quin.user_id),
        Some(json!({"request_quota_count": 1, "request_quota_days": 7})),
        StatusCode::OK,
    )
    .await;
    seed_playlist(
        &app,
        "pl-quin",
        &quin.user_id,
        &[("One", Some(group(8))), ("Two", Some(group(9)))],
    )
    .await;
    let near = press(&app, &quin.authorization, "pl-quin", StatusCode::ACCEPTED).await;
    assert_eq!(near["requested"], 1, "{near}");
    assert_eq!(near["over_quota"], 1, "{near}");
    app.stop().await;
}

/// A CSV import keeps the two songs the library lacks. The identify job
/// proves their album by its listing and writes it, with its cover and the
/// one recording of each title, onto both songs; once a copy of that album
/// lands, the link pass points each song at its track.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_songs_link_once_their_album_lands() {
    let (app, _musicbrainz) = app_with_musicbrainz("playlist-kept-link").await;
    let listener = app.login_user("listener").await;
    let report = import_csv(
        &app,
        &listener,
        "Road Trip",
        "title,artist,album\n\
         Paper Lanterns,Willow Fen,Harbour Lights\n\
         Salt Road,Willow Fen,Harbour Lights\n",
    )
    .await;
    assert_eq!(report["kept"], 2, "{report}");
    let playlist_id = report["playlist_id"].as_str().unwrap().to_owned();

    let found = app
        .until("the identify job finds the album", || {
            let rows = entries(&app, &playlist_id);
            async move { rows.iter().all(|row| row[1].is_some()).then_some(rows) }
        })
        .await;
    let cover = format!("/api/v3/covers/release-group/{HARBOUR_LIGHTS}?size=250");
    let recording = |title: &str| match title {
        "Paper Lanterns" => Some(PAPER_LANTERNS.to_owned()),
        _ => Some("5907a1b0-0000-4000-8000-000000001110".to_owned()),
    };
    for row in &found {
        let title = row[0].as_deref().unwrap();
        assert_eq!(row[1].as_deref(), Some(HARBOUR_LIGHTS), "{title}");
        assert_eq!(row[2].as_deref(), Some(cover.as_str()), "{title}");
        assert_eq!(row[3], recording(title), "{title}");
        assert_eq!(row[4], None, "{title} waits for its album");
    }

    land_harbour_lights(&app).await;
    let linked = app
        .until("the link pass links both songs", || {
            let rows = entries(&app, &playlist_id);
            async move { rows.iter().all(|row| row[4].is_some()).then_some(rows) }
        })
        .await;
    let files: Vec<Option<&str>> = linked.iter().map(|row| row[4].as_deref()).collect();
    assert_eq!(files, [Some("t-pl"), Some("t-sr")]);
    app.stop().await;
}

/// Bulk track requesting fast-path (0 MB calls when recordings are already
/// known): includes missing songs on partially owned albums (`album_in_library`),
/// routes songs already held on the server through the held door, groups a plain
/// user's song press into one approval card (`request_kind: "track"`, badge
/// count = 1, partial approve/reject, `release_group_mbid` + `album_title`),
/// supports `entry_ids` selection, enforces 1:1 request quota, replays
/// idempotently even when `requested == 0`, and isolates keys across album and
/// track presses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_tracks_fast_path_partial_album_and_grouped_approval_card() {
    let app = TestApp::start("playlist-request-tracks-fast").await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;

    let rg_partial = group(10);
    let rg_unowned = group(11);
    let rec_held = "b0000000-0000-4000-8000-000000000001";
    let rec_partial_missing = "b0000000-0000-4000-8000-000000000002";
    let rec_one = "b0000000-0000-4000-8000-000000000003";
    let rec_two = "b0000000-0000-4000-8000-000000000004";
    let rec_live = "b0000000-0000-4000-8000-000000000005";
    let rec_rejected = "b0000000-0000-4000-8000-000000000006";

    // Partially owned album: server holds `rec_held` on `rg_partial`, not `rec_partial_missing`.
    app.seed(format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a-part', 'Willow Fen', 'willow fen', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-part', 'r1', 'alb-part', 'Partial Album', 'partial album', 'a-part', \
         'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
         release_mbid, decision_source, selected_at) \
         VALUES ('alb-part', '{rg_partial}', 'rel-part', 'manual', 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, disc_number, track_number, \
         title, title_folded, artist_name, artist_name_folded, album_title, album_title_folded, \
         duration_seconds, availability, file_format, ingest_source, imported_at, membership_source) \
         VALUES ('t-part', 'alb-part', 'r1', '/m/part/01.flac', 'part/01.flac', 'h-part', 1, 1, \
         's', 1, 1, 'Held Cut', 'held cut', 'Willow Fen', 'willow fen', 'Partial Album', \
         'partial album', 200.0, 'indexed', 'flac', 'scan', 1, 'automatic'); \
         INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
         release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t-part', '{rec_held}', 'rel-part', 'rt-part-1', 'manual', 1);"
    ))
    .await;

    // Bob already asked for `rec_live`, and asked for + had rejected `rec_rejected`.
    for (rec, title) in [(rec_live, "Live Cut"), (rec_rejected, "Rejected Cut")] {
        expect(
            &app,
            &bob.authorization,
            "POST",
            "/api/v3/requests/tracks",
            Some(json!({
                "recording_mbid": rec,
                "artist_name": "Willow Fen",
                "track_title": title,
                "album_title": "Unowned Album",
                "release_group_mbid": rg_unowned,
            })),
            StatusCode::ACCEPTED,
        )
        .await;
    }
    expect(
        &app,
        &admin,
        "POST",
        &format!("/api/v3/requests/approvals/{rec_rejected}/reject?kind=track"),
        None,
        StatusCode::OK,
    )
    .await;

    // Seed Ada's playlist with pre-resolved recordings (fast-path: 0 MB calls).
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-songs', 'Late Night Drives', 1, 1, '{}', 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, source_type, created_at) VALUES \
         ('e-held', 'pl-songs', 0, 'Held Cut', 'Willow Fen', 'Partial Album', '{rg_partial}', '{rec_held}', '', 1), \
         ('e-part', 'pl-songs', 1, 'Missing Bonus', 'Willow Fen', 'Partial Album', '{rg_partial}', '{rec_partial_missing}', '', 1), \
         ('e-one',  'pl-songs', 2, 'Night Track One', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_one}', '', 1), \
         ('e-two',  'pl-songs', 3, 'Night Track Two', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_two}', '', 1), \
         ('e-live', 'pl-songs', 4, 'Live Cut', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_live}', '', 1), \
         ('e-rej',  'pl-songs', 5, 'Rejected Cut', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_rejected}', '', 1), \
         ('e-no',   'pl-songs', 6, 'Unknown Song', 'Willow Fen', '', NULL, NULL, '', 1);",
        ada.user_id
    ))
    .await;

    // Request state counts both requestable and partial-album (`album_in_library`) songs.
    let state = expect(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/playlists/pl-songs/request-state",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(state["requestable_albums"], 1, "{state}");
    assert_eq!(
        state["requestable_songs"], 4,
        "held + partial missing + two unowned songs: {state}"
    );
    assert_eq!(state["track_request_job"], Value::Null, "{state}");

    // Press "Request all songs" as Ada (plain user -> grouped track approval card).
    let key = uuid::Uuid::new_v4().to_string();
    let res = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-songs/request-tracks",
        Some(json!({"idempotency_key": key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(res["state"], "completed", "{res}");
    assert_eq!(res["batch_id"], key.as_str(), "{res}");
    assert_eq!(res["requested"], 3, "{res}");
    assert_eq!(res["in_library"], 1, "{res}");
    assert_eq!(res["already_requested"], 1, "{res}");
    assert_eq!(res["rejected_before"], 1, "{res}");
    assert_eq!(res["needs_approval"], true, "{res}");

    // Held door check: `add_held_tracks` recorded Ada's ask/add on `'alb-part'`.
    let held_place: Option<String> = app
        .db()
        .query_row(
            "SELECT state FROM library_user_albums WHERE user_id = ?1 AND local_album_id = 'alb-part'",
            [&ada.user_id],
            |row| row.get(0),
        )
        .ok();
    assert!(
        matches!(held_place.as_deref(), Some("added" | "asked")),
        "add_held_tracks must write library_user_albums for alb-part: {held_place:?}"
    );

    // Cross-kind idempotency key isolation: reusing `key` on album `request-missing` is refused.
    expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-songs/request-missing",
        Some(json!({"idempotency_key": key})),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Replay with same key returns the same batch idempotently.
    let replay = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-songs/request-tracks",
        Some(json!({"idempotency_key": key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(replay["state"], "completed", "{replay}");
    assert_eq!(replay["batch_id"], key.as_str(), "{replay}");
    assert_eq!(replay["requested"], 3, "{replay}");

    // Approvals card: one grouped track card with 3 items, release_group_mbid, album_title, badge = 2 (1 single + 1 card).
    let cards = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/batches",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cards["cards"].as_array().unwrap().len(), 1, "{cards}");
    let card = &cards["cards"][0];
    assert_eq!(card["id"], key.as_str());
    assert_eq!(card["source"], "playlist");
    assert_eq!(card["request_kind"], "track");
    assert_eq!(card["waiting"], 3);
    let card_items = card["items"].as_array().unwrap();
    assert_eq!(card_items.len(), 3);
    assert_eq!(card_items[0]["musicbrainz_id"], rec_partial_missing);
    assert_eq!(card_items[0]["release_group_mbid"], rg_partial);
    assert_eq!(card_items[0]["title"], "Missing Bonus");
    assert_eq!(card_items[0]["album_title"], "Partial Album");
    assert_eq!(card_items[1]["musicbrainz_id"], rec_one);
    assert_eq!(card_items[1]["release_group_mbid"], rg_unowned);
    assert_eq!(card_items[2]["musicbrainz_id"], rec_two);
    assert_eq!(card_items[2]["release_group_mbid"], rg_unowned);

    let singles = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals",
        None,
        StatusCode::OK,
    )
    .await;
    let single_ids: Vec<&str> = singles["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["musicbrainz_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        single_ids,
        [rec_live],
        "card tracks stay off the single approvals list"
    );

    let badge = expect(
        &app,
        &admin,
        "GET",
        "/api/v3/requests/approvals/count",
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        badge["count"], 2,
        "1 single live track + 1 grouped song card"
    );

    // Partial approve/reject on the song card.
    let decided = expect(
        &app,
        &admin,
        "POST",
        &format!("/api/v3/requests/approvals/batches/{key}/decide"),
        Some(json!({"approve": [rec_partial_missing, rec_one]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(decided, json!({"approved": 2, "rejected": 1, "skipped": 0}));
    let rec_two_status: String = app
        .db()
        .query_row(
            "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
            [format!("track:{rec_two}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rec_two_status, "rejected");

    // Zero-requested replay: pressing again with a fresh key when nothing new is requestable
    // persists a batch row so replaying that key returns the same 0-requested Completed reply.
    let zero_key = uuid::Uuid::new_v4().to_string();
    let zero = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-songs/request-tracks",
        Some(json!({"idempotency_key": zero_key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(zero["state"], "completed", "{zero}");
    assert_eq!(zero["requested"], 0, "{zero}");
    let zero_replay = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-songs/request-tracks",
        Some(json!({"idempotency_key": zero_key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(zero_replay["state"], "completed", "{zero_replay}");
    assert_eq!(zero_replay["requested"], 0, "{zero_replay}");

    // entry_ids selection + 1:1 request quota.
    let quin = app.login_user("quin").await;
    expect(
        &app,
        &admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/quota", quin.user_id),
        Some(json!({"request_quota_count": 1, "request_quota_days": 7})),
        StatusCode::OK,
    )
    .await;
    let rec_q1 = "b0000000-0000-4000-8000-000000000011";
    let rec_q2 = "b0000000-0000-4000-8000-000000000012";
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-quin-t', 'Quin Songs', 1, 1, '{}', 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, source_type, created_at) VALUES \
         ('q1', 'pl-quin-t', 0, 'Q One', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_q1}', '', 1), \
         ('q2', 'pl-quin-t', 1, 'Q Two', 'Willow Fen', 'Unowned Album', '{rg_unowned}', '{rec_q2}', '', 1);",
        quin.user_id
    ))
    .await;
    let q_res = expect(
        &app,
        &quin.authorization,
        "POST",
        "/api/v3/playlists/pl-quin-t/request-tracks",
        Some(json!({
            "idempotency_key": uuid::Uuid::new_v4().to_string(),
            "entry_ids": ["q1", "q2", "q1"]
        })),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(q_res["state"], "completed", "{q_res}");
    assert_eq!(q_res["requested"], 1, "1:1 quota admits 1 track: {q_res}");
    assert_eq!(q_res["over_quota"], 1, "{q_res}");

    // Unknown-only entry_ids returns 404.
    expect(
        &app,
        &quin.authorization,
        "POST",
        "/api/v3/playlists/pl-quin-t/request-tracks",
        Some(json!({
            "idempotency_key": uuid::Uuid::new_v4().to_string(),
            "entry_ids": ["does-not-exist"]
        })),
        StatusCode::NOT_FOUND,
    )
    .await;

    // Active whole-album request (`RequestKind::Album`) suppresses duplicate track requests on fast-path.
    let rg_album_live = "b0000000-0000-4000-8000-000000000099";
    let rec_on_live_album = "b0000000-0000-4000-8000-00000000009a";
    app.seed(format!(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, requested_at, status, user_id, request_kind, dispatch_authorized, generation, origin) \
         VALUES ('{rg_album_live}', '{rg_album_live}', 'Willow Fen', 'Live Whole Album', 1, \
         'awaiting_approval', '{}', 'album', 0, 0, 'user'); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-alb-live', 'Album Live', 1, 1, '{}', 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, source_type, created_at) VALUES \
         ('al-1', 'pl-alb-live', 0, 'Already Covered', 'Willow Fen', 'Live Whole Album', \
         '{rg_album_live}', '{rec_on_live_album}', '', 1);",
        ada.user_id, ada.user_id
    ))
    .await;
    let covered = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-alb-live/request-tracks",
        Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(covered["state"], "completed", "{covered}");
    assert_eq!(covered["requested"], 0, "{covered}");
    assert_eq!(covered["already_requested"], 1, "{covered}");
    let dup_track_rows: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM request_history WHERE musicbrainz_id_lower = ?1",
            [format!("track:{rec_on_live_album}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        dup_track_rows, 0,
        "track covered by active album request must not file a duplicate track request"
    );

    app.stop().await;
}

/// Bulk track requesting slow-path background job: resolves unresolved entries
/// via cached ISRC lookup and deduplicated per-album tracklist lookup, writes
/// resolved `recording_mbid`s back onto `catalog_playlist_tracks` (guarded by
/// `album_id` + `source_type = ''`), rejects concurrent requests with 409 while
/// allowing same-user same-key replay, and makes repeat presses hit the 0-MB
/// fast-path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_tracks_background_job_resolves_and_writes_back_recordings() {
    const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";
    const AIRBAG_REC: &str = "8d3e9f0c-7b2a-4ef5-8a0b-2e3f5c9d1b87";
    const PARANOID_REC: &str = "9e4f0a1d-8c3b-4fa6-9b1c-3f4a6d0e2c98";

    let (app, musicbrainz) = app_with_musicbrainz("playlist-request-tracks-job").await;
    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;

    let isrc_rg = droppedneedle_testkit::musicbrainz::sync_group(1);
    let isrc_rec = droppedneedle_testkit::musicbrainz::sync_recording(1);

    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-job', 'Cold Lookups', 1, 1, '{}', 0); \
         INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) \
         VALUES ('pl-job', '{}', 1, 1); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, isrc, source_type, created_at) VALUES \
         ('e-airbag', 'pl-job', 0, 'Airbag', 'Radiohead', 'OK Computer', '{OK_COMPUTER}', NULL, NULL, '', 1), \
         ('e-para',   'pl-job', 1, 'Paranoid Android', 'Radiohead', 'OK Computer', '{OK_COMPUTER}', NULL, NULL, '', 1), \
         ('e-isrc',   'pl-job', 2, 'Song 1', 'Aurora Current', 'Album 1', '{isrc_rg}', NULL, 'QZSYN2600001', '', 1);",
        ada.user_id, bob.user_id
    ))
    .await;

    let key = uuid::Uuid::new_v4().to_string();
    let queued = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-job/request-tracks",
        Some(json!({"idempotency_key": key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(queued["state"], "queued", "{queued}");
    assert_eq!(queued["total"], 3, "{queued}");

    // Wait for the background job to resolve all 3 entries, write back recording_mbids,
    // and file the batch.
    app.until("background job resolves and writes back recordings", || {
        let rows = entries(&app, "pl-job");
        async move { rows.iter().all(|row| row[3].is_some()).then_some(rows) }
    })
    .await;

    let recs: Vec<Option<String>> = entries(&app, "pl-job")
        .into_iter()
        .map(|row| row[3].clone())
        .collect();
    assert_eq!(
        recs,
        vec![
            Some(AIRBAG_REC.to_owned()),
            Some(PARANOID_REC.to_owned()),
            Some(isrc_rec.clone()),
        ],
        "resolved recording_mbids written back onto playlist entries"
    );

    // Write-back must stamp `catalog_playlists.updated_at`.
    let stamped_at: i64 = app
        .db()
        .query_row(
            "SELECT updated_at FROM catalog_playlists WHERE id = 'pl-job'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        stamped_at > 1,
        "recording_mbid write-back must stamp catalog_playlists.updated_at (got {stamped_at})"
    );

    // Guard check on `SET_ENTRY_RECORDING`: rows with mismatched `album_id`,
    // non-empty `source_type`, or non-null `library_file_id` are never overwritten
    // and leave `updated_at` untouched.
    let other_rg = "c0000000-0000-4000-8000-000000000099";
    let held_rec_q = "c0000000-0000-4000-8000-000000000081";
    let held_rg_q = "c0000000-0000-4000-8000-000000000080";
    app.seed(format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('ar-g', 'Guard Artist', 'guard artist', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('alb-g', 'r1', 'alb-g', 'Held Album', 'held album', 'ar-g', 'automatic', 1, 1); \
         INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
         release_mbid, decision_source, selected_at) \
         VALUES ('alb-g', '{held_rg_q}', 'c0000000-0000-4000-8000-000000000082', 'manual', 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, disc_number, track_number, \
         title, title_folded, artist_name, artist_name_folded, album_title, album_title_folded, \
         duration_seconds, availability, file_format, ingest_source, imported_at, membership_source) \
         VALUES ('lt-g', 'alb-g', 'r1', '/music-g/01.flac', '01.flac', 'hg1', 100, 1, 's1', \
         1, 1, 'Held Song', 'held song', 'Guard Artist', 'guard artist', 'Held Album', 'held album', \
         180.0, 'indexed', 'flac', 'scan', 1, 'automatic'); \
         INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
         release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('lt-g', '{held_rec_q}', 'c0000000-0000-4000-8000-000000000082', 'rt-g-1', 'manual', 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-guard', 'Guard List', 1, 10, '{}', 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, source_type, library_file_id, created_at) VALUES \
         ('g-album',  'pl-guard', 0, 'Wrong Album', 'Radiohead', 'Other', '{other_rg}', NULL, '', NULL, 1), \
         ('g-source', 'pl-guard', 1, 'YouTube Row', 'Radiohead', 'OK Computer', '{OK_COMPUTER}', NULL, 'youtube', NULL, 1), \
         ('g-file',   'pl-guard', 2, 'Linked Row',  'Radiohead', 'OK Computer', '{OK_COMPUTER}', NULL, '', 'lt-g', 1);",
        ada.user_id
    ))
    .await;
    let collections_db = droppedneedle_catalog::collections::db::CollectionsDb::new(
        app.state().acquire.db.db().clone(),
        app.state().acquire.db.clock().clone(),
    );
    let guard_changed =
        droppedneedle_catalog::collections::store::entry_recordings::set_entries_recordings(
            &collections_db,
            "pl-guard",
            vec![
                (
                    "g-album".to_owned(),
                    OK_COMPUTER.to_owned(),
                    AIRBAG_REC.to_owned(),
                ),
                (
                    "g-source".to_owned(),
                    OK_COMPUTER.to_owned(),
                    AIRBAG_REC.to_owned(),
                ),
                (
                    "g-file".to_owned(),
                    OK_COMPUTER.to_owned(),
                    AIRBAG_REC.to_owned(),
                ),
            ],
        )
        .await
        .expect("guard write-back");
    assert_eq!(guard_changed, 0, "guarded rows must not be overwritten");
    let guard_recs: Vec<Option<String>> = entries(&app, "pl-guard")
        .into_iter()
        .map(|row| row[3].clone())
        .collect();
    assert_eq!(guard_recs, vec![None, None, None]);
    let guard_updated: i64 = app
        .db()
        .query_row(
            "SELECT updated_at FROM catalog_playlists WHERE id = 'pl-guard'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        guard_updated, 10,
        "0-change write-back must not stamp updated_at"
    );

    // Wait for the batch row to finish writing.
    let batch_filed = app
        .until("batch row persisted", || {
            let found: i64 = app
                .db()
                .query_row(
                    "SELECT COUNT(*) FROM acquire_discovery_batches WHERE id = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .unwrap();
            async move { (found == 1).then_some(()) }
        })
        .await;
    let () = batch_filed;

    // Deduplication check: OK Computer release-group lookup ran at most once for 2 tracks.
    let calls_before_repeat = musicbrainz.calls().len();
    let rg_calls = musicbrainz
        .calls()
        .into_iter()
        .filter(|uri| uri.contains(OK_COMPUTER))
        .count();
    assert_eq!(
        rg_calls, 1,
        "OK Computer tracklist fetched once for two songs"
    );

    // Repeat press with a fresh key hits the 0-MB fast-path (all recordings now stored).
    let repeat = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-job/request-tracks",
        Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(repeat["state"], "completed", "{repeat}");
    assert_eq!(repeat["requested"], 0, "{repeat}");
    assert_eq!(repeat["already_requested"], 3, "{repeat}");
    assert_eq!(
        musicbrainz.calls().len(),
        calls_before_repeat,
        "repeat press makes 0 MusicBrainz calls"
    );

    // Active-job mutual exclusion: seed an active durable job for `pl-job` with Ada's key
    // and verify same-user same-key replays 202 Queued, while another key or Bob gets 409
    // TRACK_REQUEST_RUNNING even when all recordings are already known (fast-path excluded).
    let active_key = uuid::Uuid::new_v4().to_string();
    let payload = json!({
        "playlist_id": "pl-job",
        "user_id": ada.user_id,
        "idempotency_key": active_key,
        "entry_ids": null,
        "total": 3
    })
    .to_string();
    app.seed(format!(
        "INSERT INTO durable_jobs (kind, idempotency_key, state, attempts, not_before_at, \
         lease_owner, lease_expires_at, payload_json, created_at, updated_at) VALUES \
         ('playlist.request_tracks', 'playlist_request_tracks:pl-job', 'running', 1, 0, \
         'worker-test', 9999999999999, '{payload}', 1, 1);"
    ))
    .await;

    let same = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-job/request-tracks",
        Some(json!({"idempotency_key": active_key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(same["state"], "queued", "{same}");

    let conflict_key = expect(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/playlists/pl-job/request-tracks",
        Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        conflict_key["error"]["code"], "TRACK_REQUEST_RUNNING",
        "{conflict_key}"
    );

    let conflict_bob = expect(
        &app,
        &bob.authorization,
        "POST",
        "/api/v3/playlists/pl-job/request-tracks",
        Some(json!({"idempotency_key": active_key})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        conflict_bob["error"]["code"], "TRACK_REQUEST_RUNNING",
        "{conflict_bob}"
    );

    // Blocker 1 + Major 2 (slow-path): ineligible pre-resolved entries (held, active track,
    // rejected track) and unresolved entries on an active whole-album request must NOT exhaust
    // `max_actionable` / quota room or trigger MusicBrainz lookups; the remaining eligible
    // unresolved song still resolves and files.
    let admin = app.login_admin().await;
    let quin = app.login_user("quin").await;
    expect(
        &app,
        &admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/quota", quin.user_id),
        Some(json!({"request_quota_count": 1, "request_quota_days": 7})),
        StatusCode::OK,
    )
    .await;
    let rec_live_q = "c0000000-0000-4000-8000-000000000083";
    let rec_rej_q = "c0000000-0000-4000-8000-000000000084";
    let rg_active_alb_q = "c0000000-0000-4000-8000-000000000085";
    let isrc_rg_2 = droppedneedle_testkit::musicbrainz::sync_group(2);
    let isrc_rec_2 = droppedneedle_testkit::musicbrainz::sync_recording(2);
    app.seed(format!(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, track_title, requested_at, status, user_id, request_kind, dispatch_authorized, \
         generation, origin) VALUES \
         ('track:{rec_live_q}', '{rec_live_q}', 'Guard Artist', 'Some Album', 'Live Song', 1, \
          'awaiting_approval', '{}', 'track', 0, 0, 'user'), \
         ('track:{rec_rej_q}', '{rec_rej_q}', 'Guard Artist', 'Some Album', 'Rej Song', 1, \
          'rejected', '{}', 'track', 0, 0, 'user'), \
         ('{rg_active_alb_q}', '{rg_active_alb_q}', 'Guard Artist', 'Covered Album', NULL, 1, \
          'awaiting_approval', '{}', 'album', 0, 0, 'user'); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('pl-cap-q', 'Cap Check', 1, 1, '{}', 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, recording_mbid, isrc, source_type, created_at) VALUES \
         ('q-held',   'pl-cap-q', 0, 'Held Song', 'Guard Artist', 'Held Album', '{held_rg_q}', '{held_rec_q}', NULL, '', 1), \
         ('q-live',   'pl-cap-q', 1, 'Live Song', 'Guard Artist', 'Some Album', '{other_rg}', '{rec_live_q}', NULL, '', 1), \
         ('q-rej',    'pl-cap-q', 2, 'Rej Song',  'Guard Artist', 'Some Album', '{other_rg}', '{rec_rej_q}', NULL, '', 1), \
         ('q-alb',    'pl-cap-q', 3, 'Covered Song', 'Guard Artist', 'Covered Album', '{rg_active_alb_q}', NULL, NULL, '', 1), \
         ('q-target', 'pl-cap-q', 4, 'Song 2', 'Aurora Current', 'Album 2', '{isrc_rg_2}', NULL, 'QZSYN2600002', '', 1);",
        ada.user_id, ada.user_id, ada.user_id, quin.user_id
    ))
    .await;

    let q_key = uuid::Uuid::new_v4().to_string();
    let q_queued = expect(
        &app,
        &quin.authorization,
        "POST",
        "/api/v3/playlists/pl-cap-q/request-tracks",
        Some(json!({"idempotency_key": q_key})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(q_queued["state"], "queued", "{q_queued}");
    assert_eq!(
        q_queued["total"], 1,
        "only the genuinely pending unresolved song counts toward job total: {q_queued}"
    );

    app.until("quin target song resolved and batch persisted", || {
        let found: i64 = app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM acquire_discovery_batches WHERE id = ?1",
                [&q_key],
                |row| row.get(0),
            )
            .unwrap();
        async move { (found == 1).then_some(()) }
    })
    .await;

    let target_status: String = app
        .db()
        .query_row(
            "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
            [format!("track:{isrc_rec_2}")],
            |row| row.get(0),
        )
        .expect("target song past ineligible pre-resolved rows must be requested");
    assert_eq!(target_status, "awaiting_approval");

    let active_alb_mb_calls = musicbrainz
        .calls()
        .into_iter()
        .filter(|uri| uri.contains(rg_active_alb_q))
        .count();
    assert_eq!(
        active_alb_mb_calls, 0,
        "track covered by active whole-album request must trigger 0 MusicBrainz calls"
    );

    app.stop().await;
}
