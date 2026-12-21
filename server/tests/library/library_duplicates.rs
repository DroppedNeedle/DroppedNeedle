//! The Duplicates page on the production app: every group two albums own
//! is listed with only the albums that own it, a guess its files contradict
//! counts only under the group its tags name, a copy's release counts only
//! under its own group, a copy with fewer tracks marks the group, an album
//! that owns no group joins the group of an album with its names, and the
//! list pages by cursor. The page is a curator's.

use axum::http::StatusCode;
use serde_json::Value;

use crate::common::TestApp;

const G1: &str = "0a0b0c0d-0001-4000-8000-000000000001";
const G2: &str = "0a0b0c0d-0001-4000-8000-000000000002";
const G3: &str = "0a0b0c0d-0001-4000-8000-000000000003";
const R1: &str = "0a0b0c0d-0002-4000-8000-000000000001";
const R2: &str = "0a0b0c0d-0002-4000-8000-000000000002";
const R3: &str = "0a0b0c0d-0002-4000-8000-000000000003";
const REC1: &str = "0a0b0c0d-0010-4000-8000-000000000001";
const REC2: &str = "0a0b0c0d-0010-4000-8000-000000000002";
const REC_SAME_RG: &str = "0a0b0c0d-0010-4000-8000-000000000003";
const REC_MISSING: &str = "0a0b0c0d-0010-4000-8000-000000000004";
const REC_DETACHED: &str = "0a0b0c0d-0010-4000-8000-000000000005";
const REC_UNDONE: &str = "0a0b0c0d-0010-4000-8000-000000000006";
const REC_CUSTOM: &str = "0a0b0c0d-0010-4000-8000-000000000007";
const REC_GUESS: &str = "0a0b0c0d-0010-4000-8000-000000000008";
const REC_EMBEDDED: &str = "0a0b0c0d-0010-4000-8000-000000000009";
const REC_WRONG_REL: &str = "0a0b0c0d-0010-4000-8000-00000000000a";
const REC_NO_TRACK_ID: &str = "0a0b0c0d-0010-4000-8000-00000000000b";
const REC_RETIRED: &str = "0a0b0c0d-0010-4000-8000-00000000000c";
const REC_SINGLE_ALBUM: &str = "0a0b0c0d-0010-4000-8000-00000000000d";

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
    assert_eq!(g1["kind"], "albums");
    assert_eq!(
        copy_ids(g1),
        ["al1", "al2"],
        "the doubted guess is not a copy"
    );
    assert_eq!(g1["copies"][0]["release_group_mbid"], G1);
    assert_eq!(g1["copies"][1]["release_group_mbid"], G1);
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
    assert_eq!(g2["kind"], "albums");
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
    assert_eq!(guess["release_group_mbid"], Value::Null);
    assert_eq!(g2["copies"][1]["release_group_mbid"], Value::Null);

    let cursor = second["next_cursor"].as_str().expect("a third page");
    let (status, third) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{third}");
    let g3 = &third["items"][0];
    assert_eq!(g3["id"], G3, "a group two albums own is listed: {third}");
    assert_eq!(g3["kind"], "albums");
    assert_eq!(
        copy_ids(g3),
        ["al5", "al6", "al7"],
        "the unowned copy is listed once"
    );
    assert_eq!(g3["classes"], serde_json::json!([]), "{g3}");
    assert_eq!(g3["copies"][0]["release_group_mbid"], G3);
    assert_eq!(g3["copies"][1]["release_group_mbid"], G3);
    assert_eq!(g3["copies"][2]["release_group_mbid"], Value::Null);
    assert_eq!(g3["copies"][2]["evidence"], "same_names");

    let cursor = third["next_cursor"].as_str().expect("a fourth page");
    let (status, fourth) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{fourth}");
    assert_eq!(fourth["next_cursor"], Value::Null, "{fourth}");
    let local = &fourth["items"][0];
    assert_eq!(local["id"], "local:al8", "{fourth}");
    assert_eq!(local["kind"], "albums");
    assert_eq!(copy_ids(local), ["al8", "al9"]);
    assert_eq!(local["copies"][0]["release_group_mbid"], Value::Null);
    assert_eq!(local["copies"][1]["release_group_mbid"], Value::Null);
    assert_eq!(local["copies"][1]["evidence"], "same_names");

    let (status, _) = app
        .call("GET", path, &[("authorization", user.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user is refused");
}

struct TrackSeed<'a> {
    id: &'a str,
    title: &'a str,
    artist: &'a str,
    availability: &'a str,
    format: &'a str,
    size: u64,
    embedded_rec: Option<&'a str>,
    verified: Option<(&'a str, &'a str, Option<&'a str>)>,
}

fn recording_album(
    id: &str,
    title: &str,
    created_at: u32,
    rg: &str,
    release: &str,
    source: &str,
    retired_into: Option<&str>,
    tracks: &[TrackSeed<'_>],
) -> String {
    let folded = title.to_lowercase();
    let retired = retired_into.map_or("NULL".to_owned(), |target| format!("'{target}'"));
    let mut sql = format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, grouping_source, \
         retired_into_album_id, created_at, updated_at) VALUES ('{id}', 'r1', '{id}', '{title}', \
         '{folded}', 'Aurora', 'aurora', 'a1', 1994, 'automatic', {retired}, {created_at}, \
         {created_at});"
    );
    sql.push_str(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) \
         VALUES ('{id}', 'musicbrainz', '{rg}', '{release}', '{source}', 1000);"
    ));
    for (index, track) in tracks.iter().enumerate() {
        let n = index + 1;
        let t_folded = track.title.to_lowercase();
        let a_folded = track.artist.to_lowercase();
        let embedded = track
            .embedded_rec
            .map_or("NULL".to_owned(), |rec| format!("'{rec}'"));
        sql.push_str(&format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source, embedded_recording_mbid) VALUES ('{}', '{id}', 'r1', \
             '/m/{}.{}', '{}/{}.{}', 'h-{}', {}, 1, 's', '{}', '{t_folded}', '{}', '{a_folded}', \
             '{title}', '{folded}', 'Aurora', 'aurora', 1, {n}, 1994, 200.0, '{}', '{}', \
             'scan', 1000.0, 'automatic', {embedded});",
            track.id,
            track.id,
            track.format,
            id,
            track.id,
            track.format,
            track.id,
            track.size,
            track.title,
            track.artist,
            track.format,
            track.availability,
        ));
        if let Some((rec, track_rel, release_track)) = track.verified {
            let rt = release_track.map_or("NULL".to_owned(), |val| format!("'{val}'"));
            sql.push_str(&format!(
                "INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
                 VALUES ('{}', 'musicbrainz', '{rec}', '{track_rel}', {rt}, '{source}', 1000);",
                track.id
            ));
        }
    }
    sql
}

#[tokio::test]
async fn repeated_recordings_require_verified_distinct_release_groups_and_page_by_cursor() {
    let app = TestApp::start("library-repeated-recordings").await;
    let admin = app.login_admin().await;
    let user = app.login_user("ada").await.authorization;
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music dir");
    app.add_library_folder("r1", &music).await;

    let rg = |n: u32| format!("0a0b0c0d-0020-4000-8000-{n:012x}");
    let seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        // REC1: verified across 2 distinct RGs; ra1 holds it twice so it must dedupe to 1 copy
        // while keeping album_stats for both tracks and coherent (title, artist) from ra1-1.
        + &recording_album(
            "ra1",
            "Studio Album",
            1000,
            &rg(1),
            R1,
            "automatic",
            None,
            &[
                TrackSeed {
                    id: "ra1-1",
                    title: "Signal Fire",
                    artist: "First Voice",
                    availability: "indexed",
                    format: "flac",
                    size: 2000,
                    embedded_rec: None,
                    verified: Some((REC1, R1, Some("rt-1"))),
                },
                TrackSeed {
                    id: "ra1-2",
                    title: "Signal Fire Reprise",
                    artist: "Second Voice",
                    availability: "indexed",
                    format: "flac",
                    size: 1500,
                    embedded_rec: None,
                    verified: Some((REC1, R1, Some("rt-2"))),
                },
            ],
        )
        + &recording_album(
            "ra2",
            "Compilation",
            1100,
            &rg(2),
            R2,
            "manual",
            None,
            &[TrackSeed {
                id: "ra2-1",
                title: "Signal Fire Comp",
                artist: "Comp Credit",
                availability: "indexed",
                format: "mp3",
                size: 800,
                embedded_rec: None,
                verified: Some((REC1, R2, Some("rt-3"))),
            }],
        )
        // REC2: earliest holding album track has blank artist -> falls back to album artist.
        + &recording_album(
            "rb1",
            "Debut",
            2000,
            &rg(3),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rb1-1",
                title: "Quiet Harbor",
                artist: "   ",
                availability: "indexed",
                format: "flac",
                size: 1200,
                embedded_rec: None,
                verified: Some((REC2, R1, Some("rt-4"))),
            }],
        )
        + &recording_album(
            "rb2",
            "Single",
            2100,
            &rg(4),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rb2-1",
                title: "Quiet Harbor Single",
                artist: "Other Credit",
                availability: "indexed",
                format: "flac",
                size: 900,
                embedded_rec: None,
                verified: Some((REC2, R2, Some("rt-5"))),
            }],
        )
        // Excluded: same release group across two different releases.
        + &recording_album(
            "rs1",
            "Twin RG",
            3000,
            &rg(5),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rs1-1",
                title: "Same Group",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_SAME_RG, R1, Some("rt-6"))),
            }],
        )
        + &recording_album(
            "rs2",
            "Twin RG Deluxe",
            3100,
            &rg(5),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rs2-1",
                title: "Same Group",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_SAME_RG, R2, Some("rt-7"))),
            }],
        )
        // Excluded: second copy is missing.
        + &recording_album(
            "rm1",
            "Live Indexed",
            3200,
            &rg(6),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rm1-1",
                title: "Missing Twin",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_MISSING, R1, Some("rt-8"))),
            }],
        )
        + &recording_album(
            "rm2",
            "Gone Copy",
            3300,
            &rg(7),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rm2-1",
                title: "Missing Twin",
                artist: "Aurora",
                availability: "missing",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_MISSING, R2, Some("rt-9"))),
            }],
        )
        // Excluded: detached by person.
        + &recording_album(
            "rd1",
            "Detached Ok",
            3400,
            &rg(8),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rd1-1",
                title: "Detached Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_DETACHED, R1, Some("rt-10"))),
            }],
        )
        + &recording_album(
            "rd2",
            "Detached Off",
            3500,
            &rg(9),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rd2-1",
                title: "Detached Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_DETACHED, R2, Some("rt-11"))),
            }],
        )
        + "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
           candidates_json, updated_at) VALUES ('rd2', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1000);"
        // Excluded: automatic edition undone.
        + &recording_album(
            "ru1",
            "Undone Ok",
            3600,
            &rg(10),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "ru1-1",
                title: "Undone Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_UNDONE, R1, Some("rt-12"))),
            }],
        )
        + &recording_album(
            "ru2",
            "Undone Off",
            3700,
            &rg(11),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "ru2-1",
                title: "Undone Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_UNDONE, R2, Some("rt-13"))),
            }],
        )
        + "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
           candidates_json, updated_at) VALUES ('ru2', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 1000);"
        // Excluded: active custom edition.
        + &recording_album(
            "rc1",
            "Custom Ok",
            3800,
            &rg(12),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rc1-1",
                title: "Custom Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_CUSTOM, R1, Some("rt-14"))),
            }],
        )
        + &recording_album(
            "rc2",
            "Custom Active",
            3900,
            &rg(13),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rc2-1",
                title: "Custom Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_CUSTOM, R2, Some("rt-15"))),
            }],
        )
        + &format!(
            "INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
             release_group_mbid, album_title, album_artist_name, source_album_revision, \
             input_revision, content_hash, sealed_by_user_id, sealed_at) VALUES ('cm-rc2', 'rc2', \
             1, '{}', 'Custom Active', 'Aurora', 1, 'in', 'ch-rc2', \
             (SELECT id FROM auth_users LIMIT 1), 1000);\
             INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) \
             VALUES ('rc2', 'cm-rc2', 1000);",
            rg(13)
        )
        // Excluded: unconfirmed guess.
        + &recording_album(
            "rg1",
            "Guess Ok",
            4000,
            &rg(14),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rg1-1",
                title: "Guess Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_GUESS, R1, Some("rt-16"))),
            }],
        )
        + &recording_album(
            "rg2",
            "Guess Flagged",
            4100,
            &rg(15),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rg2-1",
                title: "Guess Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_GUESS, R2, Some("rt-17"))),
            }],
        )
        + "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
           candidates_json, updated_at) VALUES ('rg2', 'unconfirmed', 'NAMED_GROUP_DIFFERS', '[]', 1000);"
        // Excluded: embedded recording tag only.
        + &recording_album(
            "re1",
            "Tag Only 1",
            4200,
            &rg(16),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "re1-1",
                title: "Tag Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: Some(REC_EMBEDDED),
                verified: None,
            }],
        )
        + &recording_album(
            "re2",
            "Tag Only 2",
            4300,
            &rg(17),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "re2-1",
                title: "Tag Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: Some(REC_EMBEDDED),
                verified: None,
            }],
        )
        // Excluded: track identity release differs from album release.
        + &recording_album(
            "rw1",
            "Wrong Rel Ok",
            4400,
            &rg(18),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rw1-1",
                title: "Wrong Rel",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_WRONG_REL, R1, Some("rt-18"))),
            }],
        )
        + &recording_album(
            "rw2",
            "Wrong Rel Bad",
            4500,
            &rg(19),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rw2-1",
                title: "Wrong Rel",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_WRONG_REL, R3, Some("rt-19"))),
            }],
        )
        // Excluded: missing release_track_mbid.
        + &recording_album(
            "rn1",
            "No Track Id Ok",
            4600,
            &rg(20),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rn1-1",
                title: "No Track Id",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_NO_TRACK_ID, R1, Some("rt-20"))),
            }],
        )
        + &recording_album(
            "rn2",
            "No Track Id Bad",
            4700,
            &rg(21),
            R2,
            "automatic",
            None,
            &[TrackSeed {
                id: "rn2-1",
                title: "No Track Id",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_NO_TRACK_ID, R2, None)),
            }],
        )
        // Excluded: retired album.
        + &recording_album(
            "rr1",
            "Retired Ok",
            4800,
            &rg(22),
            R1,
            "automatic",
            None,
            &[TrackSeed {
                id: "rr1-1",
                title: "Retired Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_RETIRED, R1, Some("rt-21"))),
            }],
        )
        + &recording_album(
            "rr2",
            "Retired Off",
            4900,
            &rg(23),
            R2,
            "automatic",
            Some("ra1"),
            &[TrackSeed {
                id: "rr2-1",
                title: "Retired Song",
                artist: "Aurora",
                availability: "indexed",
                format: "flac",
                size: 1000,
                embedded_rec: None,
                verified: Some((REC_RETIRED, R2, Some("rt-22"))),
            }],
        )
        // Excluded: two tracks on one single album.
        + &recording_album(
            "rt1",
            "Single Album Twice",
            5000,
            &rg(24),
            R1,
            "automatic",
            None,
            &[
                TrackSeed {
                    id: "rt1-1",
                    title: "Loop A",
                    artist: "Aurora",
                    availability: "indexed",
                    format: "flac",
                    size: 1000,
                    embedded_rec: None,
                    verified: Some((REC_SINGLE_ALBUM, R1, Some("rt-23"))),
                },
                TrackSeed {
                    id: "rt1-2",
                    title: "Loop B",
                    artist: "Aurora",
                    availability: "indexed",
                    format: "flac",
                    size: 1000,
                    embedded_rec: None,
                    verified: Some((REC_SINGLE_ALBUM, R1, Some("rt-24"))),
                },
            ],
        );
    app.seed(&seed).await;

    let path = "/api/v3/library/duplicates?kind=recordings&limit=1";
    let headers = [("authorization", admin.as_str())];
    let (status, first) = app.call("GET", path, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let items = first["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{first}");
    let rec1 = &items[0];
    assert_eq!(rec1["id"], format!("recording:{REC1}"), "{rec1}");
    assert_eq!(rec1["kind"], "recordings", "{rec1}");
    assert_eq!(rec1["title"], "Signal Fire", "{rec1}");
    assert_eq!(rec1["artist"], "First Voice", "{rec1}");
    assert_eq!(rec1["classes"], serde_json::json!([]), "{rec1}");
    assert_eq!(copy_ids(rec1), ["ra1", "ra2"], "{rec1}");
    let ra1 = &rec1["copies"][0];
    assert_eq!(ra1["track_count"], 2);
    assert_eq!(ra1["total_size_bytes"], 3500);
    assert_eq!(ra1["formats"], serde_json::json!(["flac"]));
    assert_eq!(ra1["release_group_mbid"], rg(1));
    assert_eq!(ra1["release_mbid"], R1);
    assert_eq!(ra1["decision_source"], "automatic");
    assert_eq!(ra1["evidence"], "recording");
    assert_eq!(ra1["doubted"], false);
    let ra2 = &rec1["copies"][1];
    assert_eq!(ra2["track_count"], 1);
    assert_eq!(ra2["total_size_bytes"], 800);
    assert_eq!(ra2["formats"], serde_json::json!(["mp3"]));
    assert_eq!(ra2["release_group_mbid"], rg(2));
    assert_eq!(ra2["release_mbid"], R2);
    assert_eq!(ra2["decision_source"], "manual");
    assert_eq!(ra2["evidence"], "recording");
    assert_eq!(ra2["doubted"], false);

    let cursor = first["next_cursor"].as_str().expect("second page cursor");
    let expected_cursor = droppedneedle_kernel::page::Page::<()>::new(Vec::new(), Some(REC1))
        .next_cursor
        .expect("encoded cursor");
    assert_eq!(cursor, expected_cursor, "cursor encodes raw recording mbid");
    let (status, second) = app
        .call("GET", &format!("{path}&cursor={cursor}"), &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["next_cursor"], Value::Null, "{second}");
    let items2 = second["items"].as_array().expect("items");
    assert_eq!(items2.len(), 1, "{second}");
    let rec2 = &items2[0];
    assert_eq!(rec2["id"], format!("recording:{REC2}"), "{rec2}");
    assert_eq!(rec2["kind"], "recordings", "{rec2}");
    assert_eq!(rec2["title"], "Quiet Harbor", "{rec2}");
    assert_eq!(
        rec2["artist"], "Aurora",
        "blank track artist falls back to album artist: {rec2}"
    );
    assert_eq!(rec2["classes"], serde_json::json!([]));
    assert_eq!(copy_ids(rec2), ["rb1", "rb2"], "{rec2}");
    assert_eq!(rec2["copies"][0]["release_group_mbid"], rg(3));
    assert_eq!(rec2["copies"][1]["release_group_mbid"], rg(4));

    let (status, _) = app
        .call("GET", path, &[("authorization", user.as_str())], None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user is refused");
}
