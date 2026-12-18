//! The Duplicates page on the production app: every group two albums own
//! is listed with only the albums that own it, a guess its files contradict
//! counts only under the group its tags name, a copy's release counts only
//! under its own group, a copy with fewer tracks marks the group, an album
//! that owns no group joins the group of an album with its names, one
//! recording on two albums is its own group, and the list pages by cursor.
//! The page is a curator's.

use axum::http::StatusCode;
use serde_json::Value;

use crate::common::TestApp;

const G1: &str = "0a0b0c0d-0001-4000-8000-000000000001";
const G2: &str = "0a0b0c0d-0001-4000-8000-000000000002";
const G3: &str = "0a0b0c0d-0001-4000-8000-000000000003";
const R1: &str = "0a0b0c0d-0002-4000-8000-000000000001";
const R3: &str = "0a0b0c0d-0002-4000-8000-000000000003";
const REC: &str = "0a0b0c0d-0004-4000-8000-000000000001";

/// Album `id` titled `title` with `tracks` indexed files whose tags name
/// `tag`, its match row `(group, release)` (`release` may be absent) and its
/// match flag reason.
fn album(
    id: &str,
    title: &str,
    created_at: u32,
    tracks: u32,
    tag: Option<&str>,
    row: Option<(&str, Option<&str>)>,
    flag: Option<&str>,
) -> String {
    let folded = title.to_lowercase();
    let mut sql = format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, grouping_source, \
         created_at, updated_at) VALUES ('{id}', 'r1', '{id}', '{title}', '{folded}', \
         'Aurora', 'aurora', 'a1', 1994, 'automatic', {created_at}, {created_at});"
    );
    let tag = tag.map_or("NULL".to_owned(), |tag| format!("'{tag}'"));
    for n in 1..=tracks {
        sql.push_str(&format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source, embedded_release_group_mbid) VALUES ('{id}-{n}', '{id}', 'r1', \
             '/m/{id}-{n}.flac', '{id}/{n}.flac', 'h-{id}-{n}', 1000, 1, 's', 'Song {n}', \
             'song {n}', 'Aurora', 'aurora', '{title}', '{folded}', 'Aurora', 'aurora', \
             1, {n}, 1994, 200.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic', {tag});"
        ));
    }
    if let Some((group, release)) = row {
        let release = release.map_or("NULL".to_owned(), |release| format!("'{release}'"));
        sql.push_str(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{id}', 'musicbrainz', '{group}', {release}, 'automatic', 1000);"
        ));
    }
    if let Some(reason) = flag {
        sql.push_str(&format!(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES ('{id}', 'unconfirmed', '{reason}', '[]', 1000);"
        ));
    }
    sql
}

fn copy_ids(group: &Value) -> Vec<&str> {
    group["copies"]
        .as_array()
        .expect("copies")
        .iter()
        .map(|copy| copy["album_id"].as_str().expect("album id"))
        .collect()
}

#[tokio::test]
async fn duplicates_list_every_owned_group_and_page_by_cursor() {
    let app = TestApp::start("library-duplicates").await;
    let admin = app.login_admin().await;
    let user = app.login_user("ada").await.authorization;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    // G1: two copies of one release, one with fewer tracks. G2: an
    // unmatched album its tags name and named like G1's, and a guess for G1
    // its tags contradict. G3: two copies with as many tracks, one matched
    // to no release, and a same-named album that owns no group. Two
    // same-named albums that own none.
    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album("al1", "Gold", 1000, 3, None, Some((G1, Some(R1))), None)
        + &album("al2", "Gold", 1100, 2, None, Some((G1, Some(R1))), None)
        + &album(
            "al3",
            "Title al3",
            1200,
            1,
            Some(G2),
            Some((G1, Some(R3))),
            Some("NAMED_GROUP_DIFFERS"),
        )
        + &album("al4", "Gold", 1300, 2, Some(G2), None, None)
        + &album("al5", "Face", 1400, 2, None, Some((G3, Some(R1))), None)
        + &album("al6", "Face", 1500, 2, None, Some((G3, None)), None)
        + &album("al7", "Face", 1600, 2, None, None, None)
        + &album("al8", "Demos", 1700, 1, None, None, None)
        + &album("al9", "Demos", 1800, 1, None, None, None);
    app.seed(&seed).await;

    let path = "/api/v3/library/duplicates?limit=1";
    let headers = [("authorization", admin.as_str())];
    let (status, first) = app.call("GET", path, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let items = first["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{first}");
    let g1 = &items[0];
    assert_eq!(g1["id"], G1);
    assert_eq!(
        copy_ids(g1),
        ["al1", "al2"],
        "the doubted guess is not a copy"
    );
    assert_eq!(
        g1["classes"],
        serde_json::json!(["same_release", "incomplete_copy"]),
        "{g1}"
    );
    assert_eq!(g1["copies"][1]["track_count"], 2);

    let cursor = first["next_cursor"].as_str().expect("a second page");
    let (status, second) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let g2 = &second["items"][0];
    assert_eq!(g2["id"], G2);
    assert_eq!(copy_ids(g2), ["al3", "al4"]);
    assert_eq!(
        g2["classes"],
        serde_json::json!(["incomplete_copy"]),
        "{g2}"
    );
    let guess = &g2["copies"][0];
    assert_eq!(guess["doubted"], true);
    assert_eq!(guess["evidence"], "file_tags");
    assert_eq!(
        guess["release_mbid"],
        Value::Null,
        "a release of another group is not shown"
    );

    let cursor = second["next_cursor"].as_str().expect("a third page");
    let (status, third) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{third}");
    let g3 = &third["items"][0];
    assert_eq!(g3["id"], G3, "a group two albums own is listed: {third}");
    assert_eq!(
        copy_ids(g3),
        ["al5", "al6", "al7"],
        "the unowned copy is listed once"
    );
    assert_eq!(g3["classes"], serde_json::json!([]), "{g3}");
    assert_eq!(g3["copies"][2]["evidence"], "same_names");

    let cursor = third["next_cursor"].as_str().expect("a fourth page");
    let (status, fourth) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{fourth}");
    assert_eq!(fourth["next_cursor"], Value::Null, "{fourth}");
    let local = &fourth["items"][0];
    assert_eq!(local["id"], "local:al8", "{fourth}");
    assert_eq!(copy_ids(local), ["al8", "al9"]);
    assert_eq!(local["copies"][1]["evidence"], "same_names");

    let (status, _) = app
        .call("GET", path, &[("authorization", user.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user is refused");
}

#[tokio::test]
async fn duplicates_list_repeated_recordings_across_albums() {
    let app = TestApp::start("library-duplicates-recordings").await;
    let admin = app.login_admin().await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album("al1", "Title al1", 1000, 2, None, None, None)
        + &album("al2", "Title al2", 1100, 2, None, None, None)
        + &format!(
            "UPDATE local_tracks SET embedded_recording_mbid = '{REC}' \
             WHERE local_album_id IN ('al1', 'al2') AND track_number = 1;"
        );
    app.seed(&seed).await;

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/duplicates?limit=10",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one group holds both albums: {body}");
    let group = &items[0];
    assert_eq!(group["id"], format!("recording:{REC}"), "{group}");
    assert_eq!(group["title"], "Song 1", "{group}");
    assert_eq!(group["artist"], "Aurora", "{group}");
    assert_eq!(
        group["classes"],
        serde_json::json!(["repeated_recording"]),
        "{group}"
    );
    assert_eq!(copy_ids(group), ["al1", "al2"], "{group}");
    for copy in group["copies"].as_array().expect("copies") {
        assert_eq!(copy["evidence"], "recording", "{copy}");
        assert_eq!(copy["release_mbid"], Value::Null, "{copy}");
        assert_eq!(copy["doubted"], false, "{copy}");
    }
}

#[tokio::test]
async fn duplicates_list_repeated_recordings_by_stored_track_identity() {
    let app = TestApp::start("library-duplicates-recordings-stored").await;
    let admin = app.login_admin().await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    // Two accepted albums on different release groups, each naming the same
    // recording for its first file.
    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album(
            "al1",
            "Title al1",
            1000,
            2,
            None,
            Some((G1, Some(R1))),
            None,
        )
        + &album(
            "al2",
            "Title al2",
            1100,
            2,
            None,
            Some((G2, Some(R3))),
            None,
        )
        + &format!(
            "INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('al1-1', 'musicbrainz', '{REC}', 'rel-1', NULL, 'automatic', 1000), \
             ('al2-1', 'musicbrainz', '{REC}', 'rel-2', NULL, 'automatic', 1000);"
        );
    app.seed(&seed).await;

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/duplicates?limit=10",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one group holds both albums: {body}");
    let group = &items[0];
    assert_eq!(group["id"], format!("recording:{REC}"), "{group}");
    assert_eq!(copy_ids(group), ["al1", "al2"], "{group}");
    assert_eq!(
        group["classes"],
        serde_json::json!(["repeated_recording"]),
        "{group}"
    );
    for copy in group["copies"].as_array().expect("copies") {
        assert_eq!(copy["evidence"], "recording", "{copy}");
    }
}

#[tokio::test]
async fn duplicates_leave_malformed_recordings_out() {
    let app = TestApp::start("library-duplicates-recordings-malformed").await;
    let admin = app.login_admin().await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    // al1 and al2 are tagged with a blank and a garbage recording id; al3 and
    // al4 carry the same on accepted stored track identities. None names a
    // well-formed MBID, so none holds a recording.
    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album("al1", "Title al1", 1000, 2, None, None, None)
        + &album("al2", "Title al2", 1100, 2, None, None, None)
        + &album(
            "al3",
            "Title al3",
            1200,
            2,
            None,
            Some((G1, Some(R1))),
            None,
        )
        + &album(
            "al4",
            "Title al4",
            1300,
            2,
            None,
            Some((G2, Some(R3))),
            None,
        )
        + "UPDATE local_tracks SET embedded_recording_mbid = '' \
           WHERE local_album_id = 'al1' AND track_number = 1; \
           UPDATE local_tracks SET embedded_recording_mbid = 'not-an-mbid' \
           WHERE local_album_id = 'al2' AND track_number = 1; \
           INSERT INTO local_track_external_identities (local_track_id, provider, \
           recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
           VALUES ('al3-1', 'musicbrainz', 'not-an-mbid', 'rel-3', NULL, 'automatic', 1000), \
           ('al4-1', 'musicbrainz', '', 'rel-4', NULL, 'automatic', 1000);";
    app.seed(&seed).await;

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/duplicates?limit=10",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn duplicates_leave_one_album_holding_a_recording_out() {
    let app = TestApp::start("library-duplicates-recording-one").await;
    let admin = app.login_admin().await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album("al1", "Title al1", 1000, 2, None, None, None)
        + "UPDATE local_tracks SET embedded_recording_mbid = '0a0b0c0d-0004-4000-8000-000000000001' \
           WHERE local_album_id = 'al1' AND track_number = 1;";
    app.seed(&seed).await;

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/duplicates?limit=10",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn duplicates_leave_one_album_holding_a_recording_twice_out() {
    let app = TestApp::start("library-duplicates-recording-twice").await;
    let admin = app.login_admin().await;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &album("al1", "Title al1", 1000, 2, None, None, None)
        + "UPDATE local_tracks SET embedded_recording_mbid = '0a0b0c0d-0004-4000-8000-000000000001' \
           WHERE local_album_id = 'al1';";
    app.seed(&seed).await;

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/library/duplicates?limit=10",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], serde_json::json!([]), "{body}");
}
