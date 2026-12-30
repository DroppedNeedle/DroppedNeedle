//! What a person tells Discover, and the seeds their shelves grow from,
//! end to end over a real database. The scripted listening answers here
//! also stand behind the page, radio, pool and week tests of other files.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::{Router, http::StatusCode};
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::discover::listening::{
    AlbumRow, ArtistRow, ListenedAlbum, ListeningData, RankedAlbum, ScoredArtist, UserMusic,
};
use droppedneedle_kernel::db::Lane;
use droppedneedle_providers::Providers;
use serde_json::{Value, json};

use crate::common::auth::AuthRig;
pub(crate) use crate::discover_common::{Script, after_commits, discover_deps, discover_inputs};
use crate::discover_common::{
    call, discover_routes, insert, library_artist, plays, pool_of, seed_user,
};

const SEED: &str = "11111111-1111-4111-8111-111111111111";
const SIMILAR: &str = "22222222-2222-4222-8222-222222222222";

fn group(n: u8) -> String {
    format!("{n:08x}-aaaa-4aaa-8aaa-aaaaaaaaaaaa")
}

fn album(n: u8, artist: &str) -> AlbumRow {
    AlbumRow {
        release_group_mbid: group(n),
        title: format!("Album {n}"),
        artist_name: "Someone".to_owned(),
        artist_mbid: Some(artist.to_owned()),
        facts: Default::default(),
    }
}

/// ListenBrainz answers for one linked user: one seed artist, one similar
/// artist with five albums, and five trending albums. Everything else is
/// empty.
fn queue_script() -> Script {
    Script {
        user: UserMusic {
            listenbrainz: Some("listener".to_owned()),
            ..UserMusic::default()
        },
        user_artists: vec![ArtistRow {
            name: "Seed".to_owned(),
            mbid: Some(SEED.to_owned()),
            listen_count: Some(10),
        }],
        similar: HashMap::from([(
            SEED.to_owned(),
            vec![ScoredArtist {
                artist: ArtistRow {
                    name: "Similar".to_owned(),
                    mbid: Some(SIMILAR.to_owned()),
                    listen_count: Some(5),
                },
                score: 5.0,
            }],
        )]),
        artist_albums: HashMap::from([(
            SIMILAR.to_owned(),
            (1..=5)
                .map(|n| RankedAlbum {
                    album: album(n, SIMILAR),
                    listen_count: 0,
                })
                .collect(),
        )]),
        // Distinct artists each, so the per-artist cap never bites.
        sitewide_albums: (11..=15)
            .map(|n| {
                let row = album(n, &format!("{n:08x}-bbbb-4bbb-8bbb-bbbbbbbbbbbb"));
                ListenedAlbum {
                    release_group_mbid: Some(row.release_group_mbid),
                    title: row.title,
                    artist_name: row.artist_name,
                    artist_mbid: row.artist_mbid,
                    listen_count: 0,
                }
            })
            .collect(),
        ..Script::default()
    }
}

fn feedback_app(rig: &AuthRig, dir: &Path, script: Script) -> Router {
    discover_routes(discover_deps(rig, dir, Providers::closed(), |network| {
        *network = Arc::new(script);
    }))
}

/// Tell Discover `kind` about an album by the similar artist; answers the
/// row as stored.
async fn tell(app: &Router, kind: &str, release_group_mbid: &str) -> Value {
    let (status, body) = call(
        app,
        "POST",
        "/api/v3/discover/feedback",
        Some(json!({
            "kind": kind,
            "release_group_mbid": release_group_mbid,
            "artist_mbid": SIMILAR,
            "release_name": "Album",
            "artist_name": "Similar",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

const SEED_TWO: &str = "33333333-3333-4333-8333-333333333333";
const OTHER: &str = "44444444-4444-4444-8444-444444444444";

/// An answer is listed, and once undone it is off the list. An undo that
/// names no album or artist is refused.
#[tokio::test]
async fn an_answer_is_listed_until_it_is_undone() {
    let dir = crate::common::ScratchDir::new("discover-answers-undo");
    let rig = AuthRig::new("discover-answers-undo").await;
    seed_user(&rig.platform.db).await;
    let app = feedback_app(&rig, &dir, queue_script());
    let hidden = group(2);

    tell(&app, "no", &hidden).await;
    let (_, ledger) = call(&app, "GET", "/api/v3/discover/feedback", None).await;
    assert_eq!(ledger["items"][0]["target_mbid"], hidden.as_str());

    let (status, body) = call(
        &app,
        "DELETE",
        &format!("/api/v3/discover/feedback/album/{hidden}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, ledger) = call(&app, "GET", "/api/v3/discover/feedback", None).await;
    assert_eq!(ledger["items"], json!([]));

    for bad in ["album/not-an-mbid", &format!("label/{hidden}")] {
        let (status, body) = call(
            &app,
            "DELETE",
            &format!("/api/v3/discover/feedback/{bad}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
}

/// "Not now" hides an album for three months and then leaves the list;
/// "not this artist" takes their albums off radio shelves and playlist
/// suggestions at once, and must name the artist.
#[tokio::test]
async fn not_now_lapses_and_not_this_artist_clears_radio() {
    let dir = crate::common::ScratchDir::new("discover-answers-typed");
    let rig = AuthRig::new("discover-answers-typed").await;
    let db = rig.platform.db.clone();
    seed_user(&db).await;
    insert(
        &db,
        pool_of(
            "user-1",
            &[(SEED, "Seed"), (SEED_TWO, "Seed Two")],
            &[
                (group(1), SIMILAR.to_owned(), SEED),
                (group(11), OTHER.to_owned(), SEED_TWO),
            ],
        ),
    )
    .await;
    let app = feedback_app(&rig, &dir, queue_script());
    db.write(Lane::Foreground, "test.playlist", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
             VALUES ('pl1', 'Mine', 1, 1, 'user-1'); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, artist_id, source_type, created_at) \
             VALUES ('e1', 'pl1', 0, 'Song', 'Seed', 'Album', '{SEED}', 'jellyfin', 1);"
        ))?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .expect("a playlist of the seed");
    // The similar artist's albums on a radio shelf of the seed and in the
    // playlist's suggestions.
    let by_similar = |app: Router| async move {
        let (status, radio) = call(
            &app,
            "POST",
            "/api/v3/discover/radio",
            Some(json!({"seed_type": "artist", "seed_id": SEED})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{radio}");
        let (status, suggested) = call(
            &app,
            "POST",
            "/api/v3/discover/playlist-suggestions",
            Some(json!({"playlist_id": "pl1"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{suggested}");
        [&radio, &suggested["suggestions"]].map(|shelf| {
            shelf["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["artist_id"] == SIMILAR)
                .count()
        })
    };
    let shown = by_similar(app.clone()).await;
    assert!(shown.iter().all(|count| *count > 0), "{shown:?}");

    let now = rig.platform.clock.now_ms() / 1000;
    let told = tell(&app, "not_now", &group(11)).await;
    assert_eq!(told["target"], "album");
    let expires = told["expires_at"].as_i64().expect("not now lapses");
    let days = (expires - now) as f64 / 86_400.0;
    assert!((89.0..=92.0).contains(&days), "three months: {days} days");
    rig.clock().advance((expires - now + 60) * 1000);
    let (_, ledger) = call(&app, "GET", "/api/v3/discover/feedback", None).await;
    assert_eq!(ledger["items"], json!([]), "a lapsed answer is not listed");

    let (status, body) = call(
        &app,
        "POST",
        "/api/v3/discover/feedback",
        Some(json!({"kind": "not_artist", "artist_mbid": SIMILAR, "artist_name": "Similar"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["target"], "artist");
    assert_eq!(body["expires_at"], Value::Null);
    assert_eq!(
        by_similar(app.clone()).await,
        [0, 0],
        "nor on the radio shelf or among the suggestions"
    );

    let (status, body) = call(
        &app,
        "POST",
        "/api/v3/discover/feedback",
        Some(json!({"kind": "not_artist", "release_group_mbid": group(11)})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an artist answer names the artist: {body}"
    );
}

fn mbid_of(n: u8) -> String {
    format!("{n:08x}-cccc-4ccc-8ccc-cccccccccccc")
}

/// user-1's seed artists now, heaviest first, as a page build weighs them
/// from `script` and the database.
async fn seeds_of(rig: &AuthRig, script: Arc<Script>) -> Vec<String> {
    let listening = ListeningData::new(
        script,
        Providers::closed().cache,
        KeptFacts::new(rig.platform.db.clone(), rig.platform.clock.clone()),
    );
    droppedneedle_catalog::test_support::seed_artists(
        &listening,
        &rig.platform.db,
        "user-1",
        rig.platform.clock.now_ms(),
    )
    .await
}

/// A person with nothing linked is seeded from what they did in the app,
/// heaviest first: a heart and two plays outweigh a follow, which
/// outweighs three plays, which outweigh eight songs of a library artist
/// on their own playlist (filed under the artist's MusicBrainz id, not its
/// library id). One play is not enough, a one-star rating takes an artist
/// back below the line, Various Artists never counts however often it is
/// played or listed, and the Weekly Mix and the lists on rotation the app
/// made for them are not their taste.
#[tokio::test]
async fn local_seeds_come_heaviest_first() {
    let rig = AuthRig::new("discover-queue-local-seeds").await;
    let db = rig.platform.db.clone();
    seed_user(&db).await;
    let (hearted, followed, played, once, disliked, mixed) = (
        mbid_of(1),
        mbid_of(2),
        mbid_of(3),
        mbid_of(4),
        mbid_of(5),
        mbid_of(6),
    );
    let listed = mbid_of(7);
    let listed_id = "aaaaaaaa-0000-4000-8000-00000000000a";
    let at = rig.platform.clock.now_ms();
    let mut rows = [
        library_artist(listed_id, "Listed", &listed, "group"),
        library_artist("h", "Hearted", &hearted, "group"),
        library_artist("p", "Played", &played, "group"),
        library_artist("o", "Once", &once, "group"),
        library_artist("d", "Disliked", &disliked, "group"),
        library_artist(
            "va",
            "Various Artists",
            "89ad4ac3-39f7-470e-963a-56509c546377",
            "various_artists",
        ),
        plays("user-1", "h", 2, at),
        plays("user-1", "p", 3, at),
        plays("user-1", "o", 1, at),
        plays("user-1", "d", 2, at),
        plays("user-1", "va", 10, at),
    ]
    .concat();
    rows.push_str(&format!(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('user-1', 'artist', 'h', 1); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('user-1', 'artist', 'd', 1, 1); \
         INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
         artist_name, followed_at, updated_at) \
         VALUES ('user-1', '{followed}', '{followed}', 'Followed', 1, 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, source_ref, user_id) \
         VALUES ('mix', 'Your Weekly Mix', 1, 1, 'personal-mix:user-1', 'user-1'), \
         ('mine', 'Mine', 1, 1, NULL, 'user-1'), ('rot', 'On repeat', 1, 1, NULL, 'user-1'); \
         INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id) \
         VALUES ('user-1', 'on_repeat', 'rot');"
    ));
    let rotated = mbid_of(8);
    let entry = |id: &str, list: &str, at: usize, artist: &str| {
        format!(
            "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, artist_id, source_type, created_at) \
             VALUES ('{id}', '{list}', {at}, 'Song', 'Someone', 'Album', '{artist}', 'local', 1);"
        )
    };
    for n in 0..10 {
        rows.push_str(&entry(&format!("mix-{n}"), "mix", n, &mixed));
        rows.push_str(&entry(&format!("rot-{n}"), "rot", n, &rotated));
        // The library's own Various Artists row, which has no MusicBrainz id.
        rows.push_str(&entry(
            &format!("va-{n}"),
            "mine",
            n,
            "00000000-0000-4000-8000-000000000001",
        ));
    }
    for n in 0..8 {
        rows.push_str(&entry(&format!("mine-{n}"), "mine", 10 + n, listed_id));
    }
    insert(&db, rows).await;
    let script = Arc::new(Script {
        user: UserMusic::default(),
        ..queue_script()
    });
    assert_eq!(
        seeds_of(&rig, script).await,
        [hearted, followed, played, listed],
        "the seeds, heaviest first"
    );
}

/// One person's rows never seed another (R1): another user's plays,
/// hearts, ratings, follows, playlists and requests leave this person's
/// seeds as they were. The same rows, made this person's own, are seeds.
#[tokio::test]
async fn another_persons_rows_never_seed_this_one() {
    let rig = AuthRig::new("discover-queue-own-seeds").await;
    let db = rig.platform.db.clone();
    seed_user(&db).await;
    let (own, played, rated, followed, listed, asked) = (
        mbid_of(1),
        mbid_of(2),
        mbid_of(3),
        mbid_of(4),
        mbid_of(5),
        mbid_of(6),
    );
    let mut rows = [
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-2', 'Bea', 'user', 0);"
            .to_owned(),
        library_artist("p", "Played", &played, "group"),
        library_artist("r", "Rated", &rated, "group"),
        plays("user-2", "p", 5, 1_790_000_000_000),
    ]
    .concat();
    rows.push_str(&format!(
        "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
         artist_name, followed_at, updated_at) \
         VALUES ('user-1', '{own}', '{own}', 'Own', 1, 1), \
         ('user-2', '{followed}', '{followed}', 'Followed', 1, 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('user-2', 'artist', 'p', 1); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
         VALUES ('user-2', 'artist', 'r', 5, 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
         VALUES ('list', 'Mine', 1, 1, 'user-2'); \
         INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, artist_mbid, requested_at, status, user_id) \
         VALUES ('{album}', '{album}', 'Asked', 'Album', '{asked}', 1, 'imported', 'user-2'); \
         INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, requested_at) \
         VALUES ('user-2', '{album}', 1);",
        album = group(9),
    ));
    for n in 0..8 {
        rows.push_str(&format!(
            "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, artist_id, source_type, created_at) \
             VALUES ('list-{n}', 'list', {n}, 'Song', 'Listed', 'Album', '{listed}', \
             'youtube', 1);"
        ));
    }
    insert(&db, rows).await;
    let script = Arc::new(Script {
        user: UserMusic::default(),
        ..queue_script()
    });
    assert_eq!(
        seeds_of(&rig, Arc::clone(&script)).await,
        std::slice::from_ref(&own)
    );

    insert(
        &db,
        "UPDATE library_play_history SET user_id = 'user-1' WHERE user_id = 'user-2'; \
         UPDATE acquire_followed_artists SET user_id = 'user-1' WHERE user_id = 'user-2'; \
         UPDATE catalog_user_favorites SET user_id = 'user-1' WHERE user_id = 'user-2'; \
         UPDATE catalog_user_ratings SET user_id = 'user-1' WHERE user_id = 'user-2'; \
         UPDATE catalog_playlists SET user_id = 'user-1' WHERE user_id = 'user-2'; \
         UPDATE request_history_requesters SET user_id = 'user-1' WHERE user_id = 'user-2';"
            .to_owned(),
    )
    .await;
    let mut asked_for = seeds_of(&rig, script).await;
    asked_for.sort();
    let mut expected = vec![own, played, rated, followed, listed, asked];
    expected.sort();
    assert_eq!(asked_for, expected, "made their own, the rows are seeds");
}

/// Plays fade with time: thirty plays two years ago weigh less than an
/// artist the person's ListenBrainz names this year, so the heaviest seed
/// is the current one, and this year's listening, three artists, is enough
/// without reading all time.
#[tokio::test]
async fn years_old_plays_do_not_outweigh_current_listening() {
    let rig = AuthRig::new("discover-queue-old-plays").await;
    let db = rig.platform.db.clone();
    seed_user(&db).await;
    let two_years = 730 * 86_400_000;
    insert(
        &db,
        [
            library_artist("old", "Old", &mbid_of(1), "group"),
            plays("user-1", "old", 30, rig.platform.clock.now_ms() - two_years),
        ]
        .concat(),
    )
    .await;
    let current = mbid_of(2);
    let this_year = |name: &str, n: u8, listens: i64| ArtistRow {
        name: name.to_owned(),
        mbid: Some(mbid_of(n)),
        listen_count: Some(listens),
    };
    let script = Arc::new(Script {
        user_artists: vec![
            this_year("Current", 2, 20),
            this_year("Also", 3, 15),
            this_year("Third", 4, 10),
        ],
        ..queue_script()
    });

    let seeds = seeds_of(&rig, Arc::clone(&script)).await;
    assert_eq!(seeds.first(), Some(&current), "{seeds:?}");
    assert_eq!(script.all_time_reads.load(Ordering::SeqCst), 0);
}

/// Early in a year, when this year's ListenBrainz listening names too few
/// artists, the person's top artists of all time seed them.
#[tokio::test]
async fn too_little_listening_this_year_reads_all_time() {
    let rig = AuthRig::new("discover-queue-all-time").await;
    let db = rig.platform.db.clone();
    seed_user(&db).await;
    let longtime = mbid_of(3);
    let script = Arc::new(Script {
        user_artists: Vec::new(),
        user_artists_all_time: vec![ArtistRow {
            name: "Longtime".to_owned(),
            mbid: Some(longtime.clone()),
            listen_count: Some(500),
        }],
        ..queue_script()
    });
    assert_eq!(seeds_of(&rig, Arc::clone(&script)).await, [longtime]);
    assert_eq!(script.all_time_reads.load(Ordering::SeqCst), 1);
}
