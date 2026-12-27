//! A person's year in review over the production builder: it counts only
//! their own plays here, in the calendar year of the zone they name, an
//! album by where its track is now and only while it is owned, a song once
//! however many copies were played, a genre from the track's tags else
//! its artist's, and an artist as new only when nothing before the year
//! says it was heard.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::TestApp;

/// Unix milliseconds of `y-m-d h:min` UTC.
fn at(y: i64, m: i64, d: i64, h: i64, min: i64) -> i64 {
    // Days from 1970-01-01 to the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    ((days * 24 + h) * 60 + min) * 60_000
}

fn artist(id: &str, name: &str) -> String {
    format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('{id}', '{name}', lower('{name}'), 'person', 0, 0);"
    )
}

fn artist_mbid(id: &str, mbid: &str) -> String {
    format!(
        "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('{id}', 'musicbrainz', '{mbid}', 'manual', 0);"
    )
}

fn album(id: &str, title: &str, artist: &str) -> String {
    format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('{id}', 'root-1', 'g-{id}', '{title}', lower('{title}'), '{artist}', \
         'manual', 0, 0);"
    )
}

/// A track of `seconds` on `album`, `indexed`, `excluded` or `missing`.
fn track(id: &str, album: &str, title: &str, seconds: f64, availability: &str) -> String {
    format!(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, ingest_source, imported_at, \
         membership_source, availability, duration_seconds) VALUES ('{id}', '{album}', \
         'root-1', '/music/{id}.flac', '{id}.flac', 'h-{id}', 4096, 0, 's', '{title}', \
         lower('{title}'), 'Album', 'album', 'flac', 'scan', 0, 'automatic', \
         '{availability}', {seconds});"
    )
}

/// One play of `user`'s at `at`, of `track` (else by name), filed under
/// `album` and `artist` as the play row says.
#[allow(clippy::too_many_arguments)]
fn play(
    id: &str,
    user: &str,
    track: Option<&str>,
    album: Option<&str>,
    artist: Option<&str>,
    names: (&str, &str),
    length: Option<i64>,
    at: i64,
) -> String {
    let text = |value: Option<&str>| value.map_or("NULL".to_owned(), |v| format!("'{v}'"));
    format!(
        "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         local_artist_id, track_name, artist_name, duration_ms, played_at) VALUES ('{id}', \
         '{user}', {track}, {album}, {artist}, '{song}', '{by}', {length}, {at});",
        track = text(track),
        album = text(album),
        artist = text(artist),
        song = names.0,
        by = names.1,
        length = length.map_or("NULL".to_owned(), |ms| ms.to_string()),
    )
}

async fn get(app: &TestApp, auth: &str, uri: &str) -> (StatusCode, Value) {
    app.call("GET", uri, &[("authorization", auth)], None).await
}

async fn review(app: &TestApp, auth: &str, uri: &str) -> Value {
    let (status, body) = get(app, auth, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn ids(list: &Value) -> Vec<Value> {
    list.as_array()
        .map(|items| items.iter().map(|item| item["id"].clone()).collect())
        .unwrap_or_default()
}

/// Clear seeded catalog, play, listen, and playback tables between phases on
/// the shared boot so every phase sees a clean database.
async fn clear_year_review_tables(app: &TestApp) {
    app.seed(
        "DELETE FROM library_play_history;
         DELETE FROM media_imported_listens;
         DELETE FROM media_playback_events;
         DELETE FROM local_track_genres;
         DELETE FROM local_track_artists;
         DELETE FROM local_track_external_identities;
         DELETE FROM local_tracks;
         DELETE FROM local_album_artwork;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_albums;
         DELETE FROM local_artist_external_identities;
         DELETE FROM local_artists;
         DELETE FROM catalog_artist_genres;"
            .to_owned(),
    )
    .await;
}

/// All year-in-review journeys share one boot configured with `Asia/Tokyo`
/// server timezone (phases that pin UTC pass `?zone=UTC` explicitly), using
/// distinct users and clearing seeded tables between phases.
#[tokio::test]
async fn year_in_review_counts_genres_zones_new_artists_and_listens() {
    let app = TestApp::start_configured("year-review", |mut config| {
        config.timezone = Some("Asia/Tokyo".to_owned());
        config
    })
    .await;

    phase_counts_callers_own_plays(&app).await;
    clear_year_review_tables(&app).await;
    phase_genres_uppercase_mbids_and_punctuation(&app).await;
    clear_year_review_tables(&app).await;
    phase_zones(&app).await;
    clear_year_review_tables(&app).await;
    phase_new_to_you(&app).await;
    clear_year_review_tables(&app).await;
    phase_listens_count_only_when_asked(&app).await;
    clear_year_review_tables(&app).await;
    phase_listens_hardened_and_stored_pref(&app).await;

    app.stop().await;
}

/// Only the caller's own plays here count: not an imported listen, not a
/// playback event, not another person's plays. A play counts for the album
/// its track is on now, a removed album's plays count in the totals but
/// it tops no list, a length falls back to the track's, and under 30 plays
/// the lists are empty. A top song shows a copy that plays over a missing
/// one with more plays; one whose only copy is missing says so and keeps its
/// album, one whose only copy is excluded is not in the library, and
/// neither has a track to queue.
async fn phase_counts_callers_own_plays(app: &TestApp) {
    const GROUP: &str = "1f9e3a5c-7b2d-4c8e-9a6f-0d1e2b3c4a5d";
    const ARTIST: &str = "5d4c3b2a-1f0e-4d9c-8b7a-6f5e4d3c2b1a";
    let ada = app.login_user("counts-ada").await;
    let bob = app.login_user("counts-bob").await;
    let mut seed = [
        artist("art-1", "Ada Lovelace Band"),
        artist("art-2", "Second"),
        artist("art-3", "Third"),
        artist("art-4", "Fourth"),
        artist("art-9", "Bob Only"),
        album("alb-now", "Where It Is", "art-1"),
        album("alb-then", "Where It Was", "art-1"),
        album("alb-gone", "Gone Away", "art-1"),
        track("trk-1", "alb-now", "Moved Song", 180.0, "indexed"),
        track("trk-1-old", "alb-now", "Moved Song", 180.0, "missing"),
        track("trk-then", "alb-then", "Stayed", 180.0, "indexed"),
        track("trk-gone", "alb-gone", "Lost Song", 100.0, "missing"),
        track("trk-out", "alb-gone", "A Song", 0.0, "excluded"),
        "UPDATE local_tracks SET embedded_recording_mbid = \
         '2e3f4a5b-6c7d-4e8f-9a0b-1c2d3e4f5a6b' WHERE id IN ('trk-1', 'trk-1-old');"
            .to_owned(),
        format!(
            "INSERT INTO local_album_external_identities (local_album_id, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('alb-now', '{GROUP}', 'manual', 0);"
        ),
        artist_mbid("art-1", ARTIST),
        format!(
            "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, \
             source) VALUES ('trk-1', 0, 'Shoegaze', 'shoegaze', 'local'), \
             ('trk-1', 1, 'Dream Pop', 'dream pop', 'local'), \
             ('trk-1-old', 0, 'Shoegaze', 'shoegaze', 'local'), \
             ('trk-1-old', 1, 'Dream Pop', 'dream pop', 'local'); \
             INSERT INTO catalog_artist_genres (artist_mbid, genre_folded, genre, learned_at) \
             VALUES ('{ARTIST}', 'indie', 'Indie', 0), ('{ARTIST}', 'shoegaze', 'Shoegaze', 0);"
        ),
    ]
    .concat();
    let march = at(2025, 3, 10, 12, 0);
    // The missing copy of Moved Song has the most plays.
    for n in 0..20 {
        seed += &play(
            &format!("ada-now-{n}"),
            &ada.user_id,
            Some(if n < 8 { "trk-1" } else { "trk-1-old" }),
            Some("alb-then"),
            Some("art-1"),
            ("Moved Song", "Ada Lovelace Band"),
            Some(200_000),
            march + n * 60_000,
        );
    }
    for n in 0..6 {
        seed += &play(
            &format!("ada-gone-{n}"),
            &ada.user_id,
            Some("trk-gone"),
            Some("alb-gone"),
            Some("art-1"),
            ("Lost Song", "Ada Lovelace Band"),
            None,
            march + (30 + n) * 60_000,
        );
    }
    for (n, (id, name)) in [
        (Some("art-2"), "Second"),
        (Some("art-3"), "Third"),
        (Some("art-4"), "Fourth"),
        (None, "The Busker"),
        (None, "Unknown Artist"),
    ]
    .into_iter()
    .enumerate()
    {
        seed += &play(
            &format!("ada-named-{n}"),
            &ada.user_id,
            (n == 0).then_some("trk-out"),
            None,
            id,
            ("A Song", name),
            Some(0),
            at(2025, 4, 1 + n as i64, 9, 0),
        );
    }
    for n in 0..40 {
        seed += &play(
            &format!("bob-{n}"),
            &bob.user_id,
            None,
            None,
            Some("art-9"),
            ("Bob Song", "Bob Only"),
            Some(1000),
            march + n * 60_000,
        );
    }
    seed += &format!(
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_mbid, artist_name, \
         track_name, imported_at) VALUES ('{ada}', {listen}, NULL, 'Elsewhere', 'Song', 0); \
         INSERT INTO media_playback_events (id, user_id, track_name, artist_name, source, \
         client, started_at, ended_at, listened_ms, ended_by, came_from, counted) VALUES \
         ('ev-1', '{ada}', 'Moved Song', 'Ada Lovelace Band', 'local', 'web', {event}, \
         {event}, 1000, 'skipped', 'album', 0);",
        ada = ada.user_id,
        listen = at(2025, 5, 1, 0, 0),
        event = at(2025, 5, 2, 0, 0),
    );
    app.seed(seed).await;

    let year = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC",
    )
    .await;
    assert_eq!(year["state"], "complete", "{year}");
    assert_eq!(year["zone"], "UTC");
    assert_eq!(
        (year["plays"].clone(), year["artists"].clone()),
        (json!(31), json!(5)),
        "{year}"
    );
    assert_eq!(
        (
            year["listened_ms"].clone(),
            year["plays_without_length"].clone()
        ),
        (json!(20 * 200_000 + 6 * 100_000), json!(5)),
        "a length falls back to the track's: {year}"
    );
    assert_eq!(year["months"][2], 26, "{year}");
    assert_eq!(year["months"][3], 5, "{year}");
    assert_eq!(year["months"][4], 0, "a listen and an event add nothing");
    assert_eq!(ids(&year["top_albums"]), vec![json!("alb-now")], "{year}");
    assert_eq!(year["top_albums"][0]["plays"], 20, "{year}");
    assert_eq!(
        ids(&year["top_artists"]),
        vec![
            json!("art-1"),
            json!("art-2"),
            json!("art-3"),
            json!("art-4"),
            Value::Null
        ],
        "{year}"
    );
    assert_eq!(year["top_artists"][4]["name"], "The Busker", "{year}");
    assert_eq!(
        ids(&year["top_songs"])[..3],
        [json!("trk-1"), Value::Null, Value::Null],
        "only a copy that plays is queued: {year}"
    );
    let copies: Vec<Value> = year["top_songs"]
        .as_array()
        .map(|songs| songs[..3].iter().map(|song| song["copy"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(
        copies,
        [json!("plays"), json!("missing"), json!("not_in_library")],
        "{year}"
    );
    assert_eq!(
        (
            year["top_songs"][0]["plays"].clone(),
            year["top_songs"][1]["album_id"].clone(),
            year["top_songs"][2]["name"].clone()
        ),
        (json!(20), json!("alb-gone"), json!("A Song")),
        "a missing song keeps its album: {year}"
    );
    assert_eq!(year["top_songs"][0]["album_id"], "alb-now", "{year}");
    assert_eq!(year["top_songs"][0]["album_name"], "Where It Is", "{year}");
    assert_eq!(
        (
            year["top_albums"][0]["release_group_mbid"].clone(),
            year["top_songs"][0]["release_group_mbid"].clone()
        ),
        (json!(GROUP), json!(GROUP)),
        "a matched album carries its release group: {year}"
    );
    assert_eq!(year["busiest_month"]["month"], 3, "{year}");
    assert_eq!(year["busiest_month"]["album"]["id"], "alb-now", "{year}");
    assert_eq!(
        year["top_artists"][0]["listened_ms"],
        20 * 200_000 + 6 * 100_000,
        "an artist's minutes are its plays' lengths: {year}"
    );
    assert_eq!(year["songs"], 7, "{year}");
    let months = year["month_artists"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(months.len(), 12, "{year}");
    assert_eq!(
        (
            months[2]["id"].clone(),
            months[2]["plays"].clone(),
            months[2]["listened_ms"].clone()
        ),
        (json!("art-1"), json!(26), json!(20 * 200_000 + 6 * 100_000)),
        "a month's No. 1 with that month's plays and lengths: {year}"
    );
    assert_eq!(
        months[3]["id"], "art-2",
        "a tie goes to the earlier play: {year}"
    );
    assert_eq!(months[0], Value::Null, "a month without a play: {year}");
    assert_eq!(
        year["top_genres"],
        json!([
            {"name": "Shoegaze", "plays": 26},
            {"name": "Dream Pop", "plays": 20},
            {"name": "Indie", "plays": 6}
        ]),
        "a track's own genres, else its artist's, one genre however it came: {year}"
    );
    assert_eq!(year["genres"], 3, "{year}");

    let ada_years = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review?zone=UTC",
    )
    .await;
    let adas_2025 = ada_years["years"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["year"] == 2025))
        .cloned()
        .expect("Ada's 2025 summary row");
    assert_eq!(
        (
            adas_2025["plays"].clone(),
            adas_2025["state"].clone(),
            adas_2025["listened_ms"].clone(),
            adas_2025["includes_listens"].clone(),
        ),
        (
            year["plays"].clone(),
            year["state"].clone(),
            year["listened_ms"].clone(),
            json!(false),
        ),
        "years summary must match full YearReview on plays-only: {ada_years}"
    );

    let years = review(
        app,
        &bob.authorization,
        "/api/v3/me/year-in-review?zone=UTC",
    )
    .await;
    let bobs_2025 = years["years"]
        .as_array()
        .and_then(|years| years.iter().find(|row| row["year"] == 2025))
        .cloned();
    assert_eq!(
        bobs_2025.map(|row| row["plays"].clone()),
        Some(json!(40)),
        "{years}"
    );

    app.seed("DELETE FROM library_play_history WHERE id IN ('ada-now-0', 'ada-now-1')")
        .await;
    let year = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC",
    )
    .await;
    assert_eq!(year["state"], "too_few_plays", "{year}");
    assert_eq!(year["plays"], 29, "{year}");
    for list in [
        "top_albums",
        "top_artists",
        "top_songs",
        "month_artists",
        "top_genres",
    ] {
        assert_eq!(year[list], json!([]), "{list}: {year}");
    }
    assert_eq!(year["songs"], 0, "{year}");
    assert_eq!(year["genres"], 0, "{year}");
    assert_eq!(year["new_artists"], Value::Null, "{year}");
}

/// Learned artist genres match an artist whose MusicBrainz id is stored in
/// uppercase, and genre spellings that differ only by case or punctuation
/// ("hip hop" vs "Hip-Hop") fold into one genre keeping the highest-play form.
async fn phase_genres_uppercase_mbids_and_punctuation(app: &TestApp) {
    const UPPER_ARTIST: &str = "AA4C3B2A-1F0E-4D9C-8B7A-6F5E4D3C2B1A";
    const LOWER_ARTIST: &str = "aa4c3b2a-1f0e-4d9c-8b7a-6f5e4d3c2b1a";
    let ada = app.login_user("genres-ada").await;
    let mut seed = [
        artist("art-1", "Upper Case Artist"),
        artist("art-2", "Second"),
        artist("art-3", "Third"),
        artist("art-4", "Fourth"),
        artist("art-5", "Fifth"),
        artist_mbid("art-1", UPPER_ARTIST),
        album("alb-1", "Tagged Album", "art-1"),
        track("trk-hh-1", "alb-1", "Beat One", 180.0, "indexed"),
        track("trk-hh-2", "alb-1", "Beat Two", 180.0, "indexed"),
        track("trk-untagged", "alb-1", "No Tag", 180.0, "indexed"),
        format!(
            "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             VALUES ('trk-hh-1', 0, 'Hip-Hop', 'hip-hop', 'local'), \
             ('trk-hh-2', 0, 'hip hop', 'hip hop', 'local'); \
             INSERT INTO catalog_artist_genres (artist_mbid, genre_folded, genre, learned_at) \
             VALUES ('{LOWER_ARTIST}', 'trip-hop', 'Trip-Hop', 0);"
        ),
    ]
    .concat();
    let base = at(2025, 6, 1, 12, 0);
    // 10 plays of "Hip-Hop", 6 plays of "hip hop" -> fold into 16 plays of "Hip-Hop".
    for n in 0..10 {
        seed += &play(
            &format!("hh1-{n}"),
            &ada.user_id,
            Some("trk-hh-1"),
            Some("alb-1"),
            Some("art-1"),
            ("Beat One", "Upper Case Artist"),
            Some(180_000),
            base + n * 60_000,
        );
    }
    for n in 0..6 {
        seed += &play(
            &format!("hh2-{n}"),
            &ada.user_id,
            Some("trk-hh-2"),
            Some("alb-1"),
            Some("art-1"),
            ("Beat Two", "Upper Case Artist"),
            Some(180_000),
            base + (20 + n) * 60_000,
        );
    }
    // 10 plays of untagged track by art-1 (uppercase MBID) -> matches lowercase catalog_artist_genres.
    for n in 0..10 {
        seed += &play(
            &format!("ut-{n}"),
            &ada.user_id,
            Some("trk-untagged"),
            Some("alb-1"),
            Some("art-1"),
            ("No Tag", "Upper Case Artist"),
            Some(180_000),
            base + (40 + n) * 60_000,
        );
    }
    // 4 more distinct artists to meet MIN_PLAYS (30) and MIN_ARTISTS (5).
    for (n, (id, name)) in [
        ("art-2", "Second"),
        ("art-3", "Third"),
        ("art-4", "Fourth"),
        ("art-5", "Fifth"),
    ]
    .into_iter()
    .enumerate()
    {
        seed += &play(
            &format!("other-{n}"),
            &ada.user_id,
            None,
            None,
            Some(id),
            ("Other", name),
            Some(120_000),
            base + (60 + n as i64) * 60_000,
        );
    }
    app.seed(seed).await;

    let year = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC",
    )
    .await;
    assert_eq!(year["state"], "complete", "{year}");
    assert_eq!(
        year["top_genres"],
        json!([
            {"name": "Hip-Hop", "plays": 16},
            {"name": "Trip-Hop", "plays": 10}
        ]),
        "uppercase artist MBIDs join learned genres and punctuation variants fold: {year}"
    );
    assert_eq!(year["genres"], 2, "{year}");
}

/// The calendar is the zone asked for: one play on New Year's morning in
/// London is New Year's Eve in Los Angeles. A zone the server does not
/// know falls back to the server's and says so, one that cannot be a name
/// is refused, and a year after this one has no review.
async fn phase_zones(app: &TestApp) {
    let ada = app.login_user("zones-ada").await;
    let auth = ada.authorization.as_str();
    app.seed(play(
        "new-year",
        &ada.user_id,
        None,
        None,
        None,
        ("Auld Lang Syne", "Choir"),
        None,
        at(2026, 1, 1, 7, 30),
    ))
    .await;
    let base = "/api/v3/me/year-in-review";

    let la = review(app, auth, &format!("{base}/2025?zone=America/Los_Angeles")).await;
    assert_eq!(
        (la["plays"].clone(), la["zone"].clone()),
        (json!(1), json!("America/Los_Angeles"))
    );
    let london = review(app, auth, &format!("{base}/2026?zone=Europe/London")).await;
    assert_eq!(london["plays"], 1, "{london}");
    let (status, body) = get(app, auth, &format!("{base}/2025?zone=Europe/London")).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "no play in London's 2025: {body}"
    );
    assert_eq!(body["error"]["code"], "YEAR_NOT_FOUND", "{body}");

    for asked in ["?zone=Mars/Olympus_Mons", "?zone=Etc/Unknown", ""] {
        let fallen = review(app, auth, &format!("{base}/2026{asked}")).await;
        assert_eq!(
            (fallen["zone"].clone(), fallen["plays"].clone()),
            (json!("Asia/Tokyo"), json!(1)),
            "{asked}: {fallen}"
        );
    }
    let long = "A".repeat(65);
    for malformed in [long.as_str(), "Europe%2FLon%01don"] {
        let (status, body) = get(app, auth, &format!("{base}?zone={malformed}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{malformed}: {body}");
    }

    let years = review(app, auth, &format!("{base}?zone=Europe/London")).await;
    let current = years["years"][0]["year"]
        .as_i64()
        .expect("the current year");
    assert_eq!(years["zone"], "Europe/London", "{years}");
    for year in [current + 1, 99_999, 0] {
        let (status, body) = get(app, auth, &format!("{base}/{year}?zone=Europe/London")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{year}: {body}");
    }
}

/// An artist first played here this year is new unless an imported listen
/// from before the year names it; an artist played here before is never
/// new, nor a play filed by name alone; in a first year (no history before
/// it) there is no list at all.
async fn phase_new_to_you(app: &TestApp) {
    let cy = app.login_user("new-cyril").await;
    let dee = app.login_user("new-deirdre").await;
    let heard = "6c5a1c8e-2f0b-4d8a-9b7e-3f1d2c4a5b60";
    let fresh = "7d6b2d9f-3a1c-4e9b-8c8f-4a2e3d5b6c71";
    let mut seed = [
        artist("art-old", "Old Friend"),
        artist("art-heard", "Heard Elsewhere"),
        artist("art-fresh", "Fresh Find"),
        artist("art-plain", "Plain Find"),
        artist_mbid("art-heard", heard),
        artist_mbid("art-fresh", fresh),
    ]
    .concat();
    seed += &play(
        "cy-2024",
        &cy.user_id,
        None,
        None,
        Some("art-old"),
        ("Old Song", "Old Friend"),
        None,
        at(2024, 6, 1, 12, 0),
    );
    for (n, (who, id, name)) in [
        (&cy.user_id, Some("art-fresh"), "Fresh Find"),
        (&cy.user_id, Some("art-plain"), "Plain Find"),
        (&cy.user_id, Some("art-old"), "Old Friend"),
        (&cy.user_id, Some("art-heard"), "Heard Elsewhere"),
        (&cy.user_id, None, "The Busker"),
        (&dee.user_id, Some("art-fresh"), "Fresh Find"),
        (&dee.user_id, Some("art-plain"), "Plain Find"),
        (&dee.user_id, Some("art-old"), "Old Friend"),
        (&dee.user_id, Some("art-heard"), "Heard Elsewhere"),
        (&dee.user_id, None, "The Busker"),
    ]
    .into_iter()
    .enumerate()
    {
        for k in 0..6 {
            seed += &play(
                &format!("p-{n}-{k}"),
                who,
                None,
                None,
                id,
                ("Song", name),
                None,
                at(2025, 2, 1 + (n % 5) as i64, 10, k),
            );
        }
    }
    seed += &format!(
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_mbid, artist_name, \
         track_name, imported_at) VALUES ('{cy}', {before}, '{heard}', 'Heard Elsewhere', \
         'Song', 0), ('{cy}', {inside}, '{fresh}', 'Fresh Find', 'Song', 0);",
        cy = cy.user_id,
        before = at(2024, 9, 1, 0, 0),
        inside = at(2025, 6, 1, 0, 0),
    );
    app.seed(seed).await;
    let uri = "/api/v3/me/year-in-review/2025?zone=UTC";

    let year = review(app, &cy.authorization, uri).await;
    let new = &year["new_artists"];
    assert_eq!(new["count"], 2, "{year}");
    let mut found = ids(&new["artists"]);
    found.sort_by_key(Value::to_string);
    assert_eq!(
        found,
        vec![json!("art-fresh"), json!("art-plain")],
        "{year}"
    );
    assert_eq!(new["first"]["artist"]["id"], "art-fresh", "{year}");
    assert_eq!(new["first"]["date"], "2025-02-01", "{year}");

    let first_year = review(app, &dee.authorization, uri).await;
    assert_eq!(first_year["state"], "complete", "{first_year}");
    assert_eq!(first_year["new_artists"], Value::Null, "{first_year}");
}

/// Imported ListenBrainz listens count only when the person asks: a year
/// of listens alone has no review without them, and with them it counts
/// each listen, files one whose recording a track carries under that track
/// and its album, one of another recording with an owned track's title and
/// artist under that track (one song with the track's plays here), one whose
/// artist id an artist carries under that artist, and the rest under their
/// own names (a same-titled track by another artist takes none), with the
/// track's length as minutes.
async fn phase_listens_count_only_when_asked(app: &TestApp) {
    const IMPORTED_RELEASE: &str = "12345678-1234-4234-8234-123456789012";
    const RECORDING: &str = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    const ARTIST: &str = "1b2c3d4e-5f6a-4b7c-9d8e-0f1a2b3c4d5e";
    let ada = app.login_user("listens-ada").await;
    let mut seed = [
        artist("art-1", "Library Band"),
        artist_mbid("art-1", ARTIST),
        album("alb-1", "Held Here", "art-1"),
        track("trk-0", "alb-1", "Different Song", 180.0, "indexed"),
        track("trk-1", "alb-1", "Known Song", 200.0, "indexed"),
        track("trk-2", "alb-1", "Other Take", 150.0, "indexed"),
        track("trk-3", "alb-1", "Imported Original", 120.0, "indexed"),
        "INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
         decision_source, selected_at) VALUES \
         ('trk-2', '22222222-2222-4222-8222-222222222222', 'manual', 0); \
         INSERT INTO local_track_artists (local_track_id, local_artist_id, role, position) \
         VALUES ('trk-2', 'art-1', 'primary', 0), ('trk-3', 'art-1', 'primary', 0);"
            .to_owned(),
        format!(
            "UPDATE local_tracks SET embedded_recording_mbid = '{RECORDING}' \
             WHERE id IN ('trk-0', 'trk-1'); \
             INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
             decision_source, selected_at) VALUES \
             ('trk-0', '11111111-1111-4111-8111-111111111111', 'manual', 0); \
             INSERT INTO local_album_artwork (local_album_id, source, source_locator, updated_at) \
             VALUES ('alb-1', 'folder', '/music/cover.jpg', 0);"
        ),
    ]
    .concat();
    let listen = |n: i64, recording: Option<&str>, artist_mbid: Option<&str>, artist: &str| {
        let text = |value: Option<&str>| value.map_or("NULL".to_owned(), |v| format!("'{v}'"));
        format!(
            "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, \
             artist_mbid, artist_name, track_name, imported_at) VALUES ('{user}', {at}, \
             {recording}, {artist_mbid}, '{artist}', 'Song {n}', 0);",
            user = ada.user_id,
            at = at(2025, 6, 1, 12, 0) + n * 60_000,
            recording = text(recording),
            artist_mbid = text(artist_mbid),
        )
    };
    for n in 0..20 {
        seed += &listen(n, Some(RECORDING), Some(ARTIST), "Library Band");
    }
    for (n, name) in [
        "Elsewhere One",
        "Elsewhere Two",
        "Elsewhere Three",
        "Elsewhere Four",
    ]
    .into_iter()
    .enumerate()
    {
        for k in 0..3 {
            seed += &listen(100 + n as i64 * 10 + k, None, None, name);
        }
    }
    seed += &format!(
        "UPDATE media_imported_listens SET track_name = 'Imported Original', \
         recording_mbid = '87654321-1234-4234-8234-123456789012', \
         release_mbid = '{IMPORTED_RELEASE}' WHERE artist_name = 'Elsewhere One'; \
         UPDATE media_imported_listens SET track_name = 'Imported Unverified', \
         recording_mbid = '97654321-1234-4234-8234-123456789012', \
         release_mbid = 'not-a-uuid' WHERE artist_name = 'Elsewhere Two';"
    );
    // ListenBrainz mapped these to another recording of the owned Other Take.
    for (n, mbid) in [
        (200, "NULL".to_owned()),
        (201, "NULL".to_owned()),
        (202, format!("'{ARTIST}'")),
    ] {
        seed += &format!(
            "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, \
             artist_mbid, artist_name, track_name, imported_at) VALUES ('{user}', {at}, \
             '33333333-3333-4333-8333-333333333333', {mbid}, 'Library Band', 'Other Take', 0);",
            user = ada.user_id,
            at = at(2025, 6, 1, 12, 0) + n * 60_000,
        );
    }
    app.seed(seed).await;

    let (status, body) = get(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no plays here: {body}");

    app.seed(play(
        "p-take",
        &ada.user_id,
        Some("trk-2"),
        Some("alb-1"),
        Some("art-1"),
        ("Other Take", "Library Band"),
        Some(150_000),
        at(2025, 3, 1, 12, 0),
    ))
    .await;

    let year = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC&listens=true",
    )
    .await;
    assert_eq!(year["includes_listens"], true, "{year}");
    assert_eq!(year["state"], "complete", "{year}");
    assert_eq!(
        (year["plays"].clone(), year["artists"].clone()),
        (json!(36), json!(5)),
        "{year}"
    );
    assert_eq!(year["listened_ms"], 20 * 200_000 + 4 * 150_000, "{year}");
    assert_eq!(year["top_songs"][0]["id"], "trk-1", "{year}");
    assert_eq!(year["top_songs"][0]["plays"], 20, "{year}");
    assert_eq!(year["top_songs"][0]["cover_available"], true, "{year}");
    let take = &year["top_songs"][1];
    assert_eq!(
        (
            take["id"].clone(),
            take["album_id"].clone(),
            take["plays"].clone()
        ),
        (json!("trk-2"), json!("alb-1"), json!(4)),
        "{year}"
    );
    let imported = &year["top_songs"][2];
    assert_eq!(imported["name"], "Imported Original", "{year}");
    assert_eq!(imported["release_mbid"], IMPORTED_RELEASE, "{year}");
    assert_eq!(imported["id"], Value::Null, "{year}");
    assert_eq!(imported["album_id"], Value::Null, "{year}");
    assert_eq!(imported["art_missing"], false, "{year}");
    let invalid_release = &year["top_songs"][3];
    assert_eq!(invalid_release["name"], "Imported Unverified", "{year}");
    assert_eq!(invalid_release["release_mbid"], Value::Null, "{year}");
    assert_eq!(invalid_release["art_missing"], true, "{year}");
    assert_eq!(year["top_albums"][0]["id"], "alb-1", "{year}");
    assert_eq!(year["top_artists"][0]["id"], "art-1", "{year}");
    assert_eq!(year["top_artists"][0]["plays"], 24, "{year}");
    assert_eq!(year["top_artists"][1]["id"], Value::Null, "{year}");
    assert_eq!(year["top_artists"][1]["name"], "Elsewhere One", "{year}");

    // Once the cover cache records a 404 for the imported release, the review
    // reports art_missing so the web UI draws the placeholder without refetching.
    let miss_key = format!("caa:release:{IMPORTED_RELEASE}:500");
    app.state()
        .catalog
        .artwork
        .cache()
        .put_miss(&miss_key, 600)
        .await;
    let after_miss = review(
        app,
        &ada.authorization,
        "/api/v3/me/year-in-review/2025?zone=UTC&listens=true",
    )
    .await;
    assert_eq!(
        after_miss["top_songs"][2]["art_missing"], true,
        "{after_miss}"
    );
    app.state()
        .catalog
        .artwork
        .cache()
        .forget_keys(&[miss_key])
        .await;
}

/// Opt-in ListenBrainz listens deduplicate against local plays within 30
/// minutes, prefer live indexed tracks on owned albums over missing copies,
/// skip retired artists and fall back to a matched track's live artist, count
/// genres for matched listens, stay false on `includes_listens` when zero
/// listens counted in a year, and follow the account-level preference saved
/// through `PUT /api/v3/me/scrobble-preferences` across both year routes.
async fn phase_listens_hardened_and_stored_pref(app: &TestApp) {
    const REC_LIVE: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const ART_LIVE_MBID: &str = "bbbbbbbb-2222-4222-8222-222222222222";
    const ART_RETIRED_MBID: &str = "cccccccc-3333-4333-8333-333333333333";
    let ada = app.login_user("hardened-ada").await;
    let auth = ada.authorization.as_str();

    let mut seed = [
        // Live artist + retired artist carrying its own old MBID.
        artist("art-live", "Live Band"),
        artist_mbid("art-live", ART_LIVE_MBID),
        "INSERT INTO local_artists (id, display_name, folded_name, kind, retired_into_artist_id, \
         created_at, updated_at) VALUES ('art-0-retired', 'Retired Alias', 'retired alias', \
         'group', 'art-live', 0, 0);"
            .to_owned(),
        artist_mbid("art-0-retired", ART_RETIRED_MBID),
        // Fallback track artist (matched via local_track_artists when listen lacks artist_mbid).
        artist("art-fallback", "Track Owner"),
        // Missing album/track with earlier id vs live indexed track on owned album.
        album("alb-0-missing", "Ghost Edition", "art-fallback"),
        track(
            "trk-0-missing",
            "alb-0-missing",
            "Dream Song",
            180.0,
            "missing",
        ),
        album("alb-z-live", "Owned Edition", "art-fallback"),
        track("trk-z-live", "alb-z-live", "Dream Song", 240.0, "indexed"),
        album("alb-shoe", "Haze", "art-live"),
        track("trk-shoe-cap", "alb-shoe", "Wall A", 200.0, "indexed"),
        track("trk-shoe-low", "alb-shoe", "Wall B", 200.0, "indexed"),
        "INSERT INTO local_track_artists (local_track_id, local_artist_id, role, position) \
         VALUES ('trk-z-live', 'art-fallback', 'primary', 0);"
            .to_owned(),
        format!(
            "INSERT INTO local_track_external_identities (local_track_id, recording_mbid, \
             decision_source, selected_at) VALUES \
             ('trk-0-missing', '{REC_LIVE}', 'manual', 0), \
             ('trk-z-live', '{REC_LIVE}', 'manual', 0);"
        ),
        "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
         VALUES ('trk-z-live', 0, 'Dream Pop', 'dream pop', 'local'), \
                ('trk-shoe-cap', 0, 'Shoegaze', 'shoegaze', 'local'), \
                ('trk-shoe-low', 0, 'shoegaze', 'shoegaze', 'local');"
            .to_owned(),
        format!(
            "INSERT INTO catalog_artist_genres (artist_mbid, genre_folded, genre, learned_at) \
             VALUES ('{ART_LIVE_MBID}', 'shoegaze', 'Shoegaze', 0);"
        ),
        // One local play in 2023 (no listens in 2023) to verify includes_listens is false there.
        play(
            "p-2023",
            &ada.user_id,
            Some("trk-z-live"),
            Some("alb-z-live"),
            Some("art-fallback"),
            ("Dream Song", "Track Owner"),
            Some(240_000),
            at(2023, 5, 1, 10, 0),
        ),
        // One local play in 2025 at 12:00 UTC.
        play(
            "p-2025-local",
            &ada.user_id,
            Some("trk-z-live"),
            Some("alb-z-live"),
            Some("art-fallback"),
            ("Dream Song", "Track Owner"),
            Some(240_000),
            at(2025, 6, 1, 12, 0),
        ),
    ]
    .concat();

    // Local plays for split-spelling genre test: 4 local 'Shoegaze' + 10 listen 'Shoegaze' = 14
    // must beat 12 local 'shoegaze' (total 26 under 'Shoegaze').
    for n in 0..4 {
        seed += &play(
            &format!("p-shoe-cap-{n}"),
            &ada.user_id,
            Some("trk-shoe-cap"),
            Some("alb-shoe"),
            Some("art-live"),
            ("Wall A", "Live Band"),
            Some(200_000),
            at(2025, 5, 1, 12, 0) + n * 3_600_000,
        );
    }
    for n in 0..12 {
        seed += &play(
            &format!("p-shoe-low-{n}"),
            &ada.user_id,
            Some("trk-shoe-low"),
            Some("alb-shoe"),
            Some("art-live"),
            ("Wall B", "Live Band"),
            Some(200_000),
            at(2025, 5, 2, 12, 0) + n * 3_600_000,
        );
    }

    // Duplicate ListenBrainz listen 10 minutes after the local play (consumed 1-to-1),
    // followed by a genuine external replay 5 minutes later (must be KEPT).
    seed += &format!(
        "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, artist_mbid, \
         artist_name, track_name, imported_at) VALUES \
         ('{user}', {dup}, '{REC_LIVE}', NULL, 'Track Owner', 'Dream Song', 0), \
         ('{user}', {replay}, '{REC_LIVE}', NULL, 'Track Owner', 'Dream Song', 0);",
        user = ada.user_id,
        dup = at(2025, 6, 1, 12, 10),
        replay = at(2025, 6, 1, 12, 15),
    );
    // 14 more non-duplicate listens of REC_LIVE (no artist_mbid -> falls back to art-fallback & trk-z-live).
    for n in 0..14 {
        seed += &format!(
            "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, artist_mbid, \
             artist_name, track_name, imported_at) VALUES ('{user}', {at}, '{REC_LIVE}', NULL, \
             'Different Spelling', 'Dream Song', 0);",
            user = ada.user_id,
            at = at(2025, 6, 2, 12, 0) + n * 3_600_000,
        );
    }
    // 10 listens of ART_LIVE_MBID (must match art-live, not art-0-retired, and count shoegaze).
    for n in 0..10 {
        seed += &format!(
            "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, artist_mbid, \
             artist_name, track_name, imported_at) VALUES ('{user}', {at}, NULL, '{ART_LIVE_MBID}', \
             'Live Band', 'Track {n}', 0);",
            user = ada.user_id,
            at = at(2025, 7, 1, 12, 0) + n * 3_600_000,
        );
    }
    // 6 listens across 3 extra artists (one carrying ART_RETIRED_MBID, which must
    // not bind to retired row art-0-retired) so 2025 clears MIN_PLAYS (30) and MIN_ARTISTS (5).
    for (i, (name, mbid)) in [
        ("Other One", Some(ART_RETIRED_MBID)),
        ("Other Two", None),
        ("Other Three", None),
    ]
    .into_iter()
    .enumerate()
    {
        let mbid_sql = mbid.map_or("NULL".to_owned(), |m| format!("'{m}'"));
        for k in 0..2 {
            seed += &format!(
                "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, \
                 artist_mbid, artist_name, track_name, imported_at) VALUES ('{user}', {at}, NULL, \
                 {mbid_sql}, '{name}', 'Song {k}', 0);",
                user = ada.user_id,
                at = at(2025, 8, 1, 12, 0) + (i as i64 * 10 + k) * 3_600_000,
            );
        }
    }
    // Past year 2024 with listens only (no local plays in 2024).
    seed += &format!(
        "INSERT INTO media_imported_listens (user_id, listened_at, recording_mbid, artist_mbid, \
         artist_name, track_name, imported_at) VALUES ('{user}', {at}, NULL, NULL, \
         'Only In 2024', 'Old Tune', 0);",
        user = ada.user_id,
        at = at(2024, 4, 10, 12, 0),
    );
    app.seed(seed).await;

    // Default (pref off): 2024 is absent from year list; has_imported_listens is true.
    let (status, years_off) = get(app, auth, "/api/v3/me/year-in-review?zone=UTC").await;
    assert_eq!(status, StatusCode::OK, "{years_off}");
    assert_eq!(years_off["has_imported_listens"], true, "{years_off}");
    assert_eq!(years_off["listens_enabled"], false, "{years_off}");
    let listed_off: Vec<i64> = years_off["years"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|y| y["year"].as_i64())
        .collect();
    assert!(
        !listed_off.contains(&2024),
        "2024 hidden while off: {listed_off:?}"
    );

    // Save the account-level preference through the existing listening-prefs PUT route.
    let (status, saved) = app
        .call(
            "PUT",
            "/api/v3/me/scrobble-preferences",
            &[("authorization", auth)],
            Some(json!({ "year_review_include_listens": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["year_review_include_listens"], true, "{saved}");

    // Now GET /api/v3/me/year-in-review without ?listens honors the stored pref and includes 2024.
    let (status, years_on) = get(app, auth, "/api/v3/me/year-in-review?zone=UTC").await;
    assert_eq!(status, StatusCode::OK, "{years_on}");
    assert_eq!(years_on["has_imported_listens"], true, "{years_on}");
    assert_eq!(years_on["listens_enabled"], true, "{years_on}");
    let listed_on: Vec<i64> = years_on["years"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|y| y["year"].as_i64())
        .collect();
    assert!(
        listed_on.contains(&2024),
        "listens-only 2024 appears: {listed_on:?}"
    );

    // 2025 honors stored pref: 17 local + 1 replay + 14 + 10 + 6 = 48 plays (1 duplicate dropped, 1 replay kept).
    let year_2025 = review(app, auth, "/api/v3/me/year-in-review/2025?zone=UTC").await;
    assert_eq!(year_2025["has_imported_listens"], true, "{year_2025}");
    assert_eq!(year_2025["listens_enabled"], true, "{year_2025}");
    assert_eq!(year_2025["includes_listens"], true, "{year_2025}");
    assert_eq!(
        year_2025["plays"], 48,
        "1 duplicate dropped, 1 replay kept: {year_2025}"
    );
    // Live track + owned album won over trk-0-missing, and track artist fallback unified plays.
    assert_eq!(year_2025["top_songs"][0]["id"], "trk-z-live", "{year_2025}");
    assert_eq!(year_2025["top_songs"][0]["plays"], 16, "{year_2025}");
    assert!(
        year_2025["top_albums"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "alb-z-live" && a["plays"] == 16),
        "owned live album won over missing album: {year_2025}"
    );
    assert!(
        year_2025["top_albums"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["id"] != "alb-0-missing"),
        "missing album skipped: {year_2025}"
    );
    assert_eq!(year_2025["top_artists"][0]["id"], "art-live", "{year_2025}");
    assert_eq!(year_2025["top_artists"][0]["plays"], 26, "{year_2025}");
    assert_eq!(
        year_2025["top_artists"][1]["id"], "art-fallback",
        "{year_2025}"
    );
    assert_eq!(year_2025["top_artists"][1]["plays"], 16, "{year_2025}");
    assert!(
        year_2025["top_artists"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["id"] != "art-0-retired"),
        "retired artist row skipped: {year_2025}"
    );
    // Genres sum per exact spelling across local plays + listens: 'Shoegaze' (4 + 10 = 14) beats
    // 'shoegaze' (12) for total 26, followed by 'Dream Pop' (16).
    assert_eq!(year_2025["genres"], 2, "{year_2025}");
    assert_eq!(
        year_2025["top_genres"][0],
        json!({ "name": "Shoegaze", "plays": 26 })
    );
    assert_eq!(
        year_2025["top_genres"][1],
        json!({ "name": "Dream Pop", "plays": 16 })
    );

    // 2023 had 0 imported listens, so includes_listens is false even while listens_enabled is true.
    let year_2023 = review(app, auth, "/api/v3/me/year-in-review/2023?zone=UTC").await;
    assert_eq!(year_2023["has_imported_listens"], true, "{year_2023}");
    assert_eq!(year_2023["listens_enabled"], true, "{year_2023}");
    assert_eq!(year_2023["includes_listens"], false, "{year_2023}");

    // Years summary list must match full YearReview on listened_ms and includes_listens for every year.
    let year_row = |y: i64| {
        years_on["years"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["year"] == y)
            .cloned()
            .unwrap_or_else(|| panic!("missing year {y} in {years_on}"))
    };
    let row_2025 = year_row(2025);
    assert_eq!(
        (
            row_2025["plays"].clone(),
            row_2025["listened_ms"].clone(),
            row_2025["includes_listens"].clone(),
        ),
        (
            year_2025["plays"].clone(),
            year_2025["listened_ms"].clone(),
            year_2025["includes_listens"].clone(),
        ),
        "2025 summary row must match full review with deduplicated listens: {row_2025}"
    );
    let row_2023 = year_row(2023);
    assert_eq!(
        (
            row_2023["plays"].clone(),
            row_2023["listened_ms"].clone(),
            row_2023["includes_listens"].clone(),
        ),
        (
            year_2023["plays"].clone(),
            year_2023["listened_ms"].clone(),
            json!(false),
        ),
        "2023 summary row must report includes_listens=false: {row_2023}"
    );
    let row_2024 = year_row(2024);
    assert_eq!(row_2024["includes_listens"], true, "{row_2024}");
    assert_eq!(row_2024["listened_ms"], 0, "{row_2024}");
}

#[tokio::test]
async fn year_review_batched_json_each_spans_multiple_500_id_chunks_with_exact_results() {
    use droppedneedle_kernel::db::{DbError, Lane};

    let app = TestApp::start("year-review-batched-chunks").await;
    let ada = app.login_user("ada-batch").await;
    let auth = ada.authorization.as_str();
    let user_id = ada.user_id.clone();

    const COUNT: usize = 520;
    let y2025_start = at(2025, 2, 1, 12, 0);
    let y2024_before = at(2024, 6, 1, 12, 0);
    app.state()
        .library
        .db
        .write(Lane::Foreground, "test.seed_year_520", move |tx| {
            tx.execute(
                "INSERT INTO media_history_imports (user_id, state, source, entries_read, updated_at)
                 VALUES (?1, 'current', 'upload', 1, 100)",
                [&user_id],
            )?;
            let mut ins_art = tx.prepare(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'person', 1, 1)",
            )?;
            let mut ins_art_id = tx.prepare(
                "INSERT INTO local_artist_external_identities
                   (local_artist_id, provider, provider_artist_id, decision_source, selected_at)
                 VALUES (?1, 'musicbrainz', ?2, 'automatic', 1)",
            )?;
            let mut ins_alb = tx.prepare(
                "INSERT INTO local_albums
                   (id, root_id, grouping_key, title, title_folded, album_artist_id,
                    album_artist_name, grouping_source, created_at, updated_at)
                 VALUES (?1, 'r1', ?1, ?2, ?3, ?4, ?5, 'automatic', 1, 1)",
            )?;
            let mut ins_trk = tx.prepare(
                "INSERT INTO local_tracks
                   (id, local_album_id, root_id, file_path, relative_path, path_hash,
                    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                    album_title, album_title_folded, artist_name, artist_name_folded,
                    file_format, duration_seconds, ingest_source, imported_at, membership_source)
                 VALUES (?1, ?2, 'r1', ?3, ?3, ?1, 10, 1, 'sr1', ?4, ?5, ?6, ?7, ?8, ?9,
                         'flac', 180.0, 'scan', 1, 'automatic')",
            )?;
            let mut ins_trk_id = tx.prepare(
                "INSERT INTO local_track_external_identities
                   (local_track_id, provider, recording_mbid, decision_source, selected_at)
                 VALUES (?1, 'musicbrainz', ?2, 'automatic', 1)",
            )?;
            let mut ins_tgenre = tx.prepare(
                "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source)
                 VALUES (?1, 0, ?2, ?3, 'local')",
            )?;
            let mut ins_agenre = tx.prepare(
                "INSERT INTO catalog_artist_genres (artist_mbid, genre_folded, genre, learned_at)
                 VALUES (?1, ?2, ?3, 1)",
            )?;
            let mut ins_play = tx.prepare(
                "INSERT INTO library_play_history
                   (id, user_id, local_track_id, local_album_id, local_artist_id,
                    track_name, artist_name, album_name, duration_ms, source, played_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 180000, 'local', ?9)",
            )?;
            let mut ins_listen = tx.prepare(
                "INSERT INTO media_imported_listens
                   (user_id, listened_at, recording_mbid, artist_mbid, artist_name, track_name, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            )?;

            // One play in 2024 so `new_artists` has prior history and runs `HEARD_BEFORE_BATCH`.
            ins_art.execute(rusqlite::params!["ar-old", "Old Band", "old band"])?;
            ins_play.execute(rusqlite::params![
                "p-old",
                user_id,
                Option::<&str>::None,
                Option::<&str>::None,
                "ar-old",
                "Old Song",
                "Old Band",
                Option::<&str>::None,
                y2024_before
            ])?;

            for i in 0..COUNT {
                let ar_id = format!("ar-{i:04}");
                let ar_name = format!("Artist {i:04}");
                let ar_fold = format!("artist {i:04}");
                let ar_mbid = format!("00000000-0000-4000-8000-{i:012x}");
                let al_id = format!("al-{i:04}");
                let al_title = format!("Album {i:04}");
                let al_fold = format!("album {i:04}");
                let t_id = format!("t-{i:04}");
                let t_title = format!("Track {i:04}");
                let t_fold = format!("track {i:04}");
                let rec_mbid = format!("11111111-1111-4111-8111-{i:012x}");

                ins_art.execute(rusqlite::params![ar_id, ar_name, ar_fold])?;
                ins_art_id.execute(rusqlite::params![ar_id, ar_mbid])?;
                ins_alb.execute(rusqlite::params![al_id, al_title, al_fold, ar_id, ar_name])?;
                ins_trk.execute(rusqlite::params![
                    t_id,
                    al_id,
                    format!("{t_id}.flac"),
                    t_title,
                    t_fold,
                    al_title,
                    al_fold,
                    ar_name,
                    ar_fold,
                ])?;
                ins_trk_id.execute(rusqlite::params![t_id, rec_mbid])?;

                if i % 2 == 0 {
                    // Track genre wins over artist genre.
                    ins_tgenre.execute(rusqlite::params![t_id, "TrackGenre", "trackgenre"])?;
                    ins_agenre.execute(rusqlite::params![
                        ar_mbid,
                        "ignoredartistgenre",
                        "IgnoredArtistGenre"
                    ])?;
                } else {
                    // No track genre -> falls back to artist genre.
                    ins_agenre.execute(rusqlite::params![ar_mbid, "artistgenre", "ArtistGenre"])?;
                }

                // First 260 artists have a 2024 imported listen -> NOT new in 2025!
                if i < 260 {
                    ins_listen.execute(rusqlite::params![
                        user_id,
                        y2024_before + (i as i64) * 1000,
                        rec_mbid,
                        ar_mbid,
                        ar_name,
                        t_title,
                    ])?;
                }
                // Every artist has 1 local play in 2025 + 1 imported listen in 2025 (at different timestamp).
                ins_play.execute(rusqlite::params![
                    format!("p-{i:04}"),
                    user_id,
                    t_id,
                    al_id,
                    ar_id,
                    t_title,
                    ar_name,
                    al_title,
                    y2025_start + (i as i64) * 10_000,
                ])?;
                ins_listen.execute(rusqlite::params![
                    user_id,
                    y2025_start + 10_000_000 + (i as i64) * 10_000,
                    rec_mbid,
                    ar_mbid,
                    ar_name,
                    t_title,
                ])?;
            }
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let year = review(
        &app,
        auth,
        "/api/v3/me/year-in-review/2025?zone=UTC&listens=true",
    )
    .await;
    assert_eq!(year["plays"], (COUNT * 2) as i64, "{year}");
    assert_eq!(
        year["new_artists"]["count"], 260,
        "260 artists heard before 2025 must be excluded by HEARD_BEFORE_BATCH: {year}"
    );
    // 260 even tracks * 2 plays = 520 TrackGenre, 260 odd tracks * 2 plays = 520 ArtistGenre.
    assert_eq!(year["genres"], 2, "{year}");
    let top_genres = year["top_genres"].as_array().unwrap();
    assert!(
        top_genres
            .iter()
            .any(|g| g["name"] == "TrackGenre" && g["plays"] == 520),
        "{top_genres:?}"
    );
    assert!(
        top_genres
            .iter()
            .any(|g| g["name"] == "ArtistGenre" && g["plays"] == 520),
        "{top_genres:?}"
    );
    assert!(
        !year["top_albums"].as_array().unwrap().is_empty(),
        "album_details populated top_albums"
    );
    app.stop().await;
}
