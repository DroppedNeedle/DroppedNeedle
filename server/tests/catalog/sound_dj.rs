//! End-to-end API tests for the Sound Hub (`/api/v3/sound/*`), Queue DJs
//! (Bridge, Freeze, Deep Cut, Lineage, Scout), Similar Albums by Ear on
//! unmatched local-only albums, Listening Room Crate `by_ear` suggestions,
//! `IntegrationStatus.sound_analysis`, and zero-outbound-HTTP / `MAY_PLAY` /
//! `Feedback` / `S2-5` invariants.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::any;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::common::{TestApp, closed_outbound};

/// Unit vector pointing at `degrees` in the `(0, 1)` plane, encoded as 200 LE f32s.
fn vec_at(degrees: f64) -> Vec<u8> {
    let rad = degrees.to_radians();
    let mut v = vec![0.0f32; 200];
    v[0] = rad.cos() as f32;
    v[1] = rad.sin() as f32;
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// 50-byte raw MSD_musicnn sigmoid scores with selected raw indices boosted.
fn tags_with(boosts: &[(usize, u8)]) -> Vec<u8> {
    let mut raw = vec![5u8; 50];
    for &(idx, score) in boosts {
        raw[idx] = score;
    }
    raw
}

/// Local HTTP trap server that counts every outbound request it receives.
async fn start_outbound_trap() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let app = Router::new().fallback(any(move || {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, "{}")
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap listener");
    let addr = listener.local_addr().expect("trap local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), hits, handle)
}

async fn api(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.state().auth.limits.reset();
    let (status, _, bytes) = app.raw(method, uri, &[("authorization", auth)], body).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[allow(clippy::too_many_arguments)]
fn insert_album_track(
    tx: &rusqlite::Transaction<'_>,
    artist_id: &str,
    artist_name: &str,
    artist_mbid: Option<&str>,
    album_id: &str,
    album_title: &str,
    rg_mbid: Option<&str>,
    track_id: &str,
    track_title: &str,
    track_no: i64,
    disc_no: i64,
    duration_s: f64,
    degrees: f64,
    boosts: &[(usize, u8)],
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES (?1, ?2, ?3, 'group', 1, 1)",
        rusqlite::params![artist_id, artist_name, artist_name.to_lowercase()],
    )?;
    if let Some(mbid) = artist_mbid {
        tx.execute(
            "INSERT OR IGNORE INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1)",
            rusqlite::params![artist_id, mbid],
        )?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO local_albums \
         (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, \
          album_artist_id, year, grouping_source, created_at, updated_at) \
         VALUES (?1, 'r1', ?1, ?2, ?3, ?4, ?5, ?6, 2021, 'automatic', 1, 1)",
        rusqlite::params![
            album_id,
            album_title,
            album_title.to_lowercase(),
            artist_name,
            artist_name.to_lowercase(),
            artist_id,
        ],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES (?1, 0, ?2, 'main')",
        rusqlite::params![album_id, artist_id],
    )?;
    if let Some(rg) = rg_mbid {
        tx.execute(
            "INSERT OR IGNORE INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1)",
            rusqlite::params![album_id, rg],
        )?;
    }
    tx.execute(
        "INSERT INTO local_tracks \
         (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, \
          file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
          album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
          disc_number, track_number, year, duration_seconds, file_format, bit_rate, sample_rate, \
          channels, availability, ingest_source, imported_at, membership_source) \
         VALUES (?1, ?2, 'r1', ?3, ?4, ?5, 1000, 1, 'rev1', ?6, ?7, ?8, ?9, ?10, ?11, ?8, ?9, \
          ?12, ?13, 2021, ?14, 'flac', 950, 44100, 2, 'indexed', 'scan', 1, 'automatic')",
        rusqlite::params![
            track_id,
            album_id,
            format!("/music/{track_id}.flac"),
            format!("{track_id}.flac"),
            format!("hash-{track_id}"),
            track_title,
            track_title.to_lowercase(),
            artist_name,
            artist_name.to_lowercase(),
            album_title,
            album_title.to_lowercase(),
            disc_no,
            track_no,
            duration_s,
        ],
    )?;
    tx.execute(
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
         VALUES (?1, 0, ?2, 'main')",
        rusqlite::params![track_id, artist_id],
    )?;
    let vec_bytes = vec_at(degrees);
    let tag_bytes = tags_with(boosts);
    tx.execute(
        "INSERT INTO library_sound_analyses \
         (local_track_id, analysis_version, stat_revision, model, outcome, vector, tags, \
          analysed_seconds, analysed_at, tags_indexed_version) \
         VALUES (?1, 1, 'rev1', 'MSD_musicnn', 'analysed', ?2, ?3, 180.0, 1000, 1)",
        rusqlite::params![track_id, vec_bytes, tag_bytes],
    )?;
    Ok(())
}

#[tokio::test]
async fn scout_respects_may_play_and_feedback() {
    let (trap_url, outbound_hits, trap_handle) = start_outbound_trap().await;
    let mut outbound = closed_outbound();
    outbound.itunes = format!("{trap_url}/search");
    outbound.listenbrainz = trap_url.clone();
    outbound.listenbrainz_labs = trap_url.clone();
    outbound.musicbrainz = trap_url.clone();

    let app = TestApp::start_with("sound-dj", outbound).await;
    let admin = app.login_admin().await;

    // 1. Before enabling sound analysis: integration-status reports sound_analysis = false,
    //    and GET /api/v3/sound/status reports enabled = false, state = "off".
    let (status, body) = api(&app, &admin, "GET", "/api/v3/home/integration-status", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sound_analysis"], json!(false), "{body}");

    let (status, body) = api(&app, &admin, "GET", "/api/v3/sound/status", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], json!(false), "{body}");
    assert_eq!(body["state"], json!("off"), "{body}");
    assert_eq!(body["model_label"], json!("MSD MusiCNN"), "{body}");

    // Enable sound analysis via settings API.
    let (status, body) = api(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({
            "sound_analysis_enabled": true,
            "sound_analysis_paused": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = api(&app, &admin, "GET", "/api/v3/home/integration-status", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sound_analysis"], json!(true), "{body}");

    // Sign in three users with distinct library modes:
    // - ada: unrestricted own library
    // - restricted: restricted own library (adds_wait = true)
    // - whole_u: whole library (with one removed album)
    let ada = app.login_user("ada").await;
    let restricted = app.login_user("restricted").await;
    let whole_u = app.login_user("whole_u").await;

    let ada_id = ada.user_id.clone();
    let restricted_id = restricted.user_id.clone();
    let whole_id = whole_u.user_id.clone();

    // Stable MBIDs for lineage, neighbour fallback, feedback, and Discover pool.
    let mb_seed = "10000000-0000-4000-8000-000000000001";
    let mb_member = "10000000-0000-4000-8000-000000000002";
    let mb_neigh_seed = "10000000-0000-4000-8000-000000000003";
    let mb_neigh_hit = "10000000-0000-4000-8000-000000000004";
    let mb_fb_artist = "10000000-0000-4000-8000-000000000005";
    let rg_fb_album = "20000000-0000-4000-8000-000000000005";
    let mb_disc_artist = "10000000-0000-4000-8000-000000000006";
    let rg_disc_album = "20000000-0000-4000-8000-000000000006";

    let now_ms = app.state().auth.session_auth.clock.now_ms();

    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        // Configure library modes.
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 0 WHERE id = ?1",
            [&ada_id],
        )?;
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = ?1",
            [&restricted_id],
        )?;
        tx.execute(
            "UPDATE auth_users SET library_mode = 'whole', adds_need_approval = 0 WHERE id = ?1",
            [&whole_id],
        )?;

        // Seed analysed catalog tracks across acoustic arc 0..90 deg.
        // Ambient (idx 28) + Electronic (idx 4) cluster around 0..15 deg.
        insert_album_track(
            tx,
            "ar_seed",
            "Seed Band",
            Some(mb_seed),
            "al_seed",
            "Seed Album",
            Some("20000000-0000-4000-8000-000000000001"),
            "t_seed",
            "Seed Song",
            1,
            1,
            210.0,
            0.0,
            &[(28, 220), (4, 215)],
        )?;
        // Smooth neighbour (d < 0.08 -> ~5 deg, d = 1 - cos(5deg) = 0.0038).
        insert_album_track(
            tx,
            "ar_smooth",
            "Smooth Artist",
            None,
            "al_smooth",
            "Smooth Album",
            None,
            "t_smooth",
            "Smooth Song",
            2,
            1,
            205.0,
            5.0,
            &[(28, 210), (4, 200)],
        )?;
        // Deep Cut unplayed track (~10 deg, d ~ 0.015), plus a short skit at 8 deg
        // and a 1-star low-rated track at 6 deg.
        insert_album_track(
            tx,
            "ar_deep",
            "Deep Artist",
            None,
            "al_deep",
            "Deep Album",
            None,
            "t_deep",
            "Deep Cut Song",
            4,
            1,
            240.0,
            10.0,
            &[(28, 205), (4, 195), (17, 190)],
        )?;
        // Mid-distance unplayed Deep Cut (34 deg -> d = 1 - cos(34 deg) = 0.171, between 0.15 and 0.25).
        insert_album_track(
            tx,
            "ar_deep_mid",
            "Mid Deep Artist",
            None,
            "al_deep_mid",
            "Mid Deep Album",
            None,
            "t_deep_mid",
            "Mid Deep Cut Song",
            1,
            1,
            225.0,
            34.0,
            &[(28, 200), (17, 190)],
        )?;
        insert_album_track(
            tx,
            "ar_skit",
            "Skit Artist",
            None,
            "al_skit",
            "Skit Album",
            None,
            "t_skit",
            "Tiny Interlude",
            1,
            1,
            30.0,
            8.0,
            &[(28, 210), (4, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_lowrated",
            "Low Rated Artist",
            None,
            "al_lowrated",
            "Low Rated Album",
            None,
            "t_lowrated",
            "One Star Song",
            1,
            1,
            200.0,
            6.0,
            &[(28, 215), (4, 210)],
        )?;
        // Rested track (skipped multiple times by ada) at 7 deg.
        insert_album_track(
            tx,
            "ar_rested",
            "Rested Artist",
            None,
            "al_rested",
            "Rested Album",
            None,
            "t_rested",
            "Skipped Often",
            1,
            1,
            200.0,
            7.0,
            &[(28, 215), (4, 205)],
        )?;
        // Bridge / Journey stepping stones from 0 deg to 85 deg (d = 1 - cos 85 = 0.91 >= 0.28).
        insert_album_track(
            tx,
            "ar_b1",
            "Bridge One",
            None,
            "al_b1",
            "Bridge Album 1",
            None,
            "t_b1",
            "Step One",
            1,
            1,
            210.0,
            25.0,
            &[(17, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_b2",
            "Bridge Two",
            None,
            "al_b2",
            "Bridge Album 2",
            None,
            "t_b2",
            "Step Two",
            1,
            1,
            215.0,
            45.0,
            &[(17, 200), (29, 190)],
        )?;
        insert_album_track(
            tx,
            "ar_b3",
            "Bridge Three",
            None,
            "al_b3",
            "Bridge Album 3",
            None,
            "t_b3",
            "Step Three",
            1,
            1,
            220.0,
            65.0,
            &[(29, 210)],
        )?;
        insert_album_track(
            tx,
            "ar_far",
            "Far Artist",
            None,
            "al_far",
            "Far Album",
            None,
            "t_far",
            "Far Destination",
            3,
            2,
            230.0,
            85.0,
            &[(29, 230), (32, 210)],
        )?;

        // Lineage: member of Seed Band + neighbour fallback seed/hit.
        insert_album_track(
            tx,
            "ar_member",
            "Solo Member",
            Some(mb_member),
            "al_member",
            "Solo Project",
            None,
            "t_member",
            "Member Solo Track",
            1,
            1,
            200.0,
            12.0,
            &[(28, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_neigh_seed",
            "Neigh Seed",
            Some(mb_neigh_seed),
            "al_neigh_seed",
            "Neigh Seed Album",
            None,
            "t_neigh_seed",
            "Neigh Seed Track",
            1,
            1,
            200.0,
            50.0,
            &[(29, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_neigh_hit",
            "Neigh Hit",
            Some(mb_neigh_hit),
            "al_neigh_hit",
            "Neigh Hit Album",
            None,
            "t_neigh_hit",
            "Neigh Hit Track",
            1,
            1,
            200.0,
            52.0,
            &[(29, 200)],
        )?;

        // Two unmatched local-only albums (NO release_group_mbid!) near 140 deg
        // with >= 2 tracks each so similar_albums coverage threshold passes.
        insert_album_track(
            tx,
            "ar_unm1",
            "Local Band One",
            None,
            "al_unm1",
            "Home Tapes Vol 1",
            None,
            "t_unm1_a",
            "Tape 1A",
            1,
            1,
            190.0,
            140.0,
            &[(29, 220)],
        )?;
        insert_album_track(
            tx,
            "ar_unm1",
            "Local Band One",
            None,
            "al_unm1",
            "Home Tapes Vol 1",
            None,
            "t_unm1_b",
            "Tape 1B",
            2,
            1,
            195.0,
            141.0,
            &[(29, 215)],
        )?;
        insert_album_track(
            tx,
            "ar_unm2",
            "Local Band Two",
            None,
            "al_unm2",
            "Home Tapes Vol 2",
            None,
            "t_unm2_a",
            "Tape 2A",
            1,
            1,
            200.0,
            143.0,
            &[(29, 225)],
        )?;
        insert_album_track(
            tx,
            "ar_unm2",
            "Local Band Two",
            None,
            "al_unm2",
            "Home Tapes Vol 2",
            None,
            "t_unm2_b",
            "Tape 2B",
            2,
            1,
            205.0,
            144.0,
            &[(29, 220)],
        )?;

        // Server-only albums (NOT in ada's or restricted's own library) near Seed (2..4 deg):
        // 1. al_srv_ok: unowned server album NOT in any playlist -> allowed for ada (unrestricted),
        //    REFUSED for restricted (`MAY_PLAY`), REFUSED for whole_u (`removed`).
        insert_album_track(
            tx,
            "ar_srv_ok",
            "Server Good Artist",
            None,
            "al_srv_ok",
            "Server Good Album",
            None,
            "t_srv_ok",
            "Server Good Track",
            1,
            1,
            210.0,
            2.0,
            &[(28, 225), (4, 220)],
        )?;
        // 2. al_srv_fb: closer (1 deg!) but dismissed by ada in catalog_discover_feedback ->
        //    MUST be skipped for ada!
        insert_album_track(
            tx,
            "ar_srv_fb",
            "Dismissed Server Artist",
            Some(mb_fb_artist),
            "al_srv_fb",
            "Dismissed Server Album",
            Some(rg_fb_album),
            "t_srv_fb",
            "Dismissed Server Track",
            1,
            1,
            210.0,
            1.0,
            &[(28, 225), (4, 220)],
        )?;
        // 3. al_srv_pl: unowned server album (3 deg) whose track IS in ada's public playlist ->
        //    permitted by MAY_PLAY for restricted!
        insert_album_track(
            tx,
            "ar_srv_pl",
            "Playlist Shared Artist",
            None,
            "al_srv_pl",
            "Playlist Shared Album",
            None,
            "t_srv_pl",
            "Playlist Shared Track",
            2,
            1,
            215.0,
            3.0,
            &[(28, 220), (4, 215)],
        )?;

        // Assign holdings:
        // ada owns everything EXCEPT al_srv_ok, al_srv_fb, al_srv_pl.
        for alb in [
            "al_seed",
            "al_smooth",
            "al_deep",
            "al_deep_mid",
            "al_skit",
            "al_lowrated",
            "al_rested",
            "al_b1",
            "al_b2",
            "al_b3",
            "al_far",
            "al_member",
            "al_neigh_seed",
            "al_neigh_hit",
            "al_unm1",
            "al_unm2",
        ] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'added', 1000)",
                rusqlite::params![&ada_id, alb],
            )?;
        }
        // restricted owns ONLY al_seed, plus a pending 'asked' request on al_srv_fb
        // so one fixture covers all 4 places: yours (al_seed), waiting (al_srv_fb),
        // on_server+MAY_PLAY (al_srv_pl), and on_server unplayable (al_srv_ok).
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_seed', 'added', 1000)",
            [&restricted_id],
        )?;
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_srv_fb', 'asked', 1000)",
            [&restricted_id],
        )?;
        // whole_u removed al_srv_ok, al_srv_fb, al_srv_pl.
        for alb in ["al_srv_ok", "al_srv_fb", "al_srv_pl"] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'removed', 1000)",
                rusqlite::params![&whole_id, alb],
            )?;
        }

        // Public playlist owned by ada (unrestricted) holding t_srv_pl so MAY_PLAY permits
        // restricted to play t_srv_pl (and ONLY t_srv_pl outside al_seed).
        tx.execute(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
             VALUES ('pl_pub', 'Public Mix', 1000, 1000, ?1, 1)",
            [&ada_id],
        )?;
        tx.execute(
            "INSERT INTO catalog_playlist_tracks \
             (id, playlist_id, position, track_name, artist_name, album_name, source_type, created_at, library_file_id) \
             VALUES ('pe1', 'pl_pub', 0, 'Playlist Shared Track', 'Playlist Shared Artist', 'Playlist Shared Album', 'local', 1000, 't_srv_pl')",
            [],
        )?;

        // Band link (1-hop): mb_seed (band) -> mb_member (member, backward).
        tx.execute(
            "INSERT INTO catalog_band_links \
             (artist_mbid, position, kind, direction, linked_mbid, linked_name, ended) \
             VALUES (?1, 0, 'member_of_band', 'backward', ?2, 'Solo Member', 0)",
            rusqlite::params![mb_seed, mb_member],
        )?;
        // Artist neighbour fallback: mb_neigh_seed -> mb_neigh_hit.
        tx.execute(
            "INSERT INTO catalog_artist_neighbours \
             (artist_mbid, source, rank, neighbour_mbid, neighbour_name, score) \
             VALUES (?1, 'listenbrainz_labs', 0, ?2, 'Neigh Hit', 0.92)",
            rusqlite::params![mb_neigh_seed, mb_neigh_hit],
        )?;

        // Rating: ada rated t_lowrated 1 star.
        tx.execute(
            "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             VALUES (?1, 'track', 't_lowrated', 1, 1000)",
            [&ada_id],
        )?;

        // Plays: ada played t_smooth recently (so Deep Cut prefers unplayed t_deep!).
        tx.execute(
            "INSERT INTO library_play_history \
             (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
             VALUES ('ph1', ?1, 't_smooth', 'al_smooth', 'ar_smooth', 'Smooth Song', 'Smooth Artist', ?2)",
            rusqlite::params![&ada_id, now_ms - 3_600_000],
        )?;

        // Skips: ada explicitly skipped t_rested twice recently -> rested (score >= 1.5).
        for (i, delta) in [60_000i64, 120_000].into_iter().enumerate() {
            let ended = now_ms - delta;
            tx.execute(
                "INSERT INTO media_playback_events \
                 (id, user_id, local_track_id, track_name, artist_name, source, client, \
                  started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted) \
                 VALUES (?1, ?2, 't_rested', 'Skipped Often', 'Rested Artist', 'local', 'web', \
                  ?3, ?4, 15000, 200000, 'skipped', 'library', 0)",
                rusqlite::params![format!("sk-{i}"), &ada_id, ended - 15_000, ended],
            )?;
        }

        // Feedback: ada dismissed rg_fb_album / mb_fb_artist.
        tx.execute(
            "INSERT INTO catalog_discover_feedback \
             (user_id, target, target_mbid_lower, kind, release_group_mbid, created_at) \
             VALUES (?1, 'album', ?2, 'no', ?2, ?3)",
            rusqlite::params![&ada_id, rg_fb_album, now_ms],
        )?;

        // Discover pool for ada: one valid unowned album candidate + seed artist.
        tx.execute(
            "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
             imported_listens_counted, artists_played, seeds, incomplete) \
             VALUES (?1, ?2, 5, 0, 1, 1, 0)",
            rusqlite::params![&ada_id, now_ms],
        )?;
        tx.execute(
            "INSERT INTO catalog_taste_artists \
             (user_id, artist_mbid_lower, artist_mbid, name, plays, imported_listens, months_active, weight, is_seed) \
             VALUES (?1, ?2, ?2, 'Seed Band', 5, 0, 1, 1.0, 1)",
            rusqlite::params![&ada_id, mb_seed],
        )?;
        tx.execute(
            "INSERT INTO catalog_discover_candidates \
             (user_id, release_group_mbid_lower, rank, kind, title, artist_mbid, artist_name, \
              credited_artist_mbids, primary_type, support, group_support) \
             VALUES (?1, ?2, 0, 'new_artist', 'Fresh Horizon', ?3, 'Horizon Artist', '[]', 'Album', 1.0, 1.0)",
            rusqlite::params![&ada_id, rg_disc_album, mb_disc_artist],
        )?;
        tx.execute(
            "INSERT INTO catalog_discover_candidate_paths \
             (user_id, release_group_mbid_lower, path_no, kind, source, artist_mbid, artist_name, \
              artist_plays, artist_weight, artist_albums_owned, link_strength, link_rank, link_of, named_by_labs) \
             VALUES (?1, ?2, 0, 'seed', 'listenbrainz_labs', ?3, 'Seed Band', 5, 1.0, 1, 1.0, 1, 10, 1)",
            rusqlite::params![&ada_id, rg_disc_album, mb_seed],
        )?;
        Ok(())
    })
    .await
    .expect("seed sound_dj fixtures");

    // 2. GET /api/v3/sound/status (enabled) - no admin paths or private data,
    //    and MUST NOT cold-load SoundIndex into RAM!
    app.state().catalog.sound.sound_search.release();
    assert!(
        !app.state().catalog.sound.sound_search.is_loaded(),
        "SoundIndex starts unloaded before status check"
    );
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/status",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], json!(true), "{body}");
    assert_eq!(body["model_label"], json!("MSD MusiCNN"), "{body}");
    assert!(body["analysed_count"].as_u64().unwrap_or(0) >= 15, "{body}");
    assert!(body["albums_mapped"].as_u64().unwrap_or(0) >= 10, "{body}");
    assert!(
        !app.state().catalog.sound.sound_search.is_loaded(),
        "GET /api/v3/sound/status must not cold-load SoundIndex into RAM"
    );
    let serialized = body.to_string();
    assert!(
        !serialized.contains("/music/") && !serialized.contains("relative_path"),
        "sound status must never leak filesystem paths: {serialized}"
    );

    // 3. Scout Tier 3 strictly obeys MAY_PLAY for restricted users, excludes removed albums
    //    for Whole-mode users, excludes Feedback-dismissed releases, and makes ZERO outbound calls.
    let hits_before_dj = outbound_hits.load(Ordering::SeqCst);

    // 3a. Restricted user with include_previews = false:
    //     MUST NOT receive t_srv_ok (unpermitted by MAY_PLAY) and receives t_srv_pl (in public playlist).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "include_previews": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let restricted_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("picks array")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        !restricted_ids.contains(&"t_srv_ok"),
        "Scout Tier 3 leaked unpermitted track to restricted user: {body}"
    );
    assert!(
        !restricted_ids.contains(&"t_srv_fb"),
        "Scout Tier 3 leaked unpermitted feedback track to restricted user: {body}"
    );
    assert_eq!(
        restricted_ids,
        vec!["t_srv_pl"],
        "Scout Tier 3 should return only MAY_PLAY-permitted server track for restricted user: {body}"
    );
    assert_eq!(body["picks"][0]["kind"], json!("server_track"));
    assert_eq!(body["picks"][0]["track"]["place"], json!("on_server"));
    assert_eq!(body["picks"][0]["track"]["playable"], json!(true));
    assert_eq!(body["picks"][0]["track"]["format"], json!("flac"));
    assert_eq!(body["picks"][0]["track"]["bit_rate"], json!(950));
    assert_eq!(body["picks"][0]["track"]["sample_rate"], json!(44100));
    assert_eq!(body["picks"][0]["track"]["channels"], json!(2));

    // 3b. Unrestricted Own-mode ada with include_previews = false:
    //     MUST skip t_srv_fb (dismissed in Feedback) and return t_srv_ok!
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "include_previews": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ada_scout_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        !ada_scout_ids.contains(&"t_srv_fb"),
        "Scout Tier 3 leaked Feedback-dismissed album: {body}"
    );
    assert!(
        ada_scout_ids.contains(&"t_srv_ok"),
        "Scout Tier 3 should return non-dismissed server track for unrestricted own user: {body}"
    );

    // 3c. Whole-mode user who removed al_srv_ok/al_srv_fb/al_srv_pl:
    //     MUST NEVER receive any removed album from Scout Tier 3!
    let (status, body) = api(
        &app,
        &whole_u.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "include_previews": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let whole_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        whole_ids.is_empty(),
        "Scout Tier 3 must exclude removed albums for Whole-mode user: {body}"
    );

    // 3d. Scout Tier 2 (YouTube off + include_previews = true):
    //     bare `catalog_discover_candidates` album rows without real song titles
    //     must NEVER fabricate album titles as track titles; Scout falls through
    //     cleanly to Tier 3 playable server tracks with ZERO outbound HTTP calls!
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "include_previews": true,
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body["picks"]
            .as_array()
            .expect("picks")
            .iter()
            .any(|p| p["discover"]["title"] == json!("Fresh Horizon")),
        "Scout must never fabricate an album title as a track title: {body}"
    );
    assert_eq!(body["picks"][0]["kind"], json!("server_track"), "{body}");

    // 4. Bridge: smooth -> 0 picks + note; wide gap -> 1..=3 stepping stones.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "bridge",
            "current_track_id": "t_seed",
            "next_track_id": "t_smooth"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["picks"], json!([]), "{body}");
    assert!(
        body["status_note"]
            .as_str()
            .is_some_and(|s| s.contains("already smooth")),
        "{body}"
    );

    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "bridge",
            "current_track_id": "t_seed",
            "next_track_id": "t_far"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bridge_picks = body["picks"].as_array().expect("bridge picks");
    assert!(
        (1..=3).contains(&bridge_picks.len()),
        "wide gap should yield 1..=3 bridge picks: {body}"
    );
    assert!(
        bridge_picks[0]["trace"].as_str().is_some_and(|t| {
            t.starts_with("Bridge 1/") && t.ends_with('%') && t.matches(" · ").count() == 1
        }),
        "bridge trace should be crisp 'Bridge step/total · smooth%': {body}"
    );

    // 5. Freeze + min_rating pre-filter (excludes 1-star t_lowrated and rested t_rested).
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_seed",
            "anchor_track_id": "t_seed",
            "min_rating": 4,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let freeze_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("freeze picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(!freeze_ids.is_empty(), "{body}");
    assert!(
        !freeze_ids.contains(&"t_lowrated"),
        "min_rating failed: {body}"
    );
    assert!(
        !freeze_ids.contains(&"t_rested"),
        "rested skip leaked: {body}"
    );
    assert!(
        body["picks"][0]["trace"]
            .as_str()
            .is_some_and(|t| t.starts_with("Locked to ")),
        "{body}"
    );

    // 5b. Freeze falls back to an analysed anchor_track_id when current_track_id is unanalysed.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_unanalysed_tail",
            "anchor_track_id": "t_seed",
            "min_rating": 4,
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fallback_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("freeze fallback picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        !fallback_ids.is_empty(),
        "Freeze should fall back to analysed anchor_track_id when current_track_id is unanalysed: {body}"
    );
    assert!(
        body["picks"][0]["trace"]
            .as_str()
            .is_some_and(|t| t.starts_with("Locked to ")),
        "{body}"
    );

    // 6. Deep Cut: unplayed + skit guard (excludes played t_smooth, skit t_skit, lowrated, rested).
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "deep_cut",
            "current_track_id": "t_seed",
            "min_rating": 4,
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let deep_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("deep picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        !deep_ids.contains(&"t_skit"),
        "skit leaked into deep cut: {body}"
    );
    assert!(
        !deep_ids.contains(&"t_smooth"),
        "recently played leaked ahead of unplayed: {body}"
    );
    assert!(
        deep_ids.contains(&"t_deep"),
        "expected unplayed t_deep: {body}"
    );
    assert_eq!(body["picks"][0]["trace"], json!("Unplayed · very close"));

    // 6b. Deep Cut fallback pool (0.15 < d <= 0.25): when closer tracks (d <= 0.15)
    //     are all played (t_smooth) or below min_rating (t_lowrated), unplayed
    //     t_deep_mid at d = 0.171 must still be selected (no premature truncation!).
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "deep_cut",
            "current_track_id": "t_seed",
            "exclude_track_ids": ["t_deep", "t_member", "t_b1"],
            "min_rating": 4,
            "limit": 1
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let deep_mid_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("deep mid picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert_eq!(
        deep_mid_ids,
        vec!["t_deep_mid"],
        "Deep Cut must not truncate 0.15 < d <= 0.25 candidates before play/rating filtering: {body}"
    );

    // 7. Lineage: band-link 1-hop + neighbour fallback.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "lineage",
            "current_track_id": "t_seed",
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["picks"][0]["track"]["track_id"],
        json!("t_member"),
        "{body}"
    );
    assert!(
        body["picks"][0]["trace"]
            .as_str()
            .is_some_and(|t| t.contains("Seed Band")),
        "{body}"
    );

    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "lineage",
            "current_track_id": "t_neigh_seed",
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["picks"][0]["track"]["track_id"],
        json!("t_neigh_hit"),
        "{body}"
    );
    assert!(
        body["picks"][0]["trace"]
            .as_str()
            .is_some_and(|t| t.starts_with("Close to ")),
        "{body}"
    );

    // Assert ZERO outbound HTTP calls during all DJ endpoints!
    assert_eq!(
        outbound_hits.load(Ordering::SeqCst),
        hits_before_dj,
        "POST /api/v3/sound/dj/picks must make ZERO outbound HTTP calls"
    );

    // 8. 2D Sound Map + inspect bounds/view isolation + map/tracks.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/map?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mine_albums: Vec<&str> = body["album_ids"]
        .as_array()
        .expect("album_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(mine_albums.contains(&"al_seed"), "{body}");
    assert!(
        !mine_albums.contains(&"al_srv_ok"),
        "view=mine leaked unowned album: {body}"
    );
    assert_eq!(body["tag_labels"].as_array().map(Vec::len), Some(26));

    // Inspect validation: 0 IDs -> 400; 21 IDs -> 400.
    let (status, _) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({ "album_ids": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let too_many: Vec<String> = (0..21).map(|i| format!("al_{i}")).collect();
    let (status, _) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({ "album_ids": too_many })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Inspect view=mine hides unowned al_srv_ok, returns al_seed (has MBID -> art_missing=false)
    // and al_smooth (unmatched, no local art -> art_missing=true), both with sample_track_id.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({ "album_ids": ["al_seed", "al_smooth", "al_srv_ok"], "view": "mine" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let inspected = body["albums"].as_array().expect("albums");
    assert_eq!(inspected.len(), 2, "{body}");
    assert_eq!(inspected[0]["album_id"], json!("al_seed"));
    assert_eq!(inspected[0]["sample_track_id"], json!("t_seed"));
    assert_eq!(inspected[0]["art_missing"], json!(false));
    assert_eq!(inspected[1]["album_id"], json!("al_smooth"));
    assert_eq!(inspected[1]["sample_track_id"], json!("t_smooth"));
    assert_eq!(inspected[1]["art_missing"], json!(true));

    // POST /api/v3/sound/map/tracks excludes rested track and respects view=mine.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/map/tracks",
        Some(json!({ "album_ids": ["al_seed", "al_rested", "al_srv_ok"], "view": "mine", "limit": 10 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let map_track_ids: Vec<&str> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .filter_map(|t| t["track_id"].as_str())
        .collect();
    assert_eq!(map_track_ids, vec!["t_seed"], "{body}");

    // 9. POST /api/v3/sound/journey
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/journey",
        Some(json!({
            "from_track_id": "t_seed",
            "to_track_id": "t_far",
            "steps": 5,
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let steps = body["steps"].as_array().expect("steps");
    assert!(steps.len() >= 3, "{body}");
    assert_eq!(steps[0]["track_id"], json!("t_seed"));
    assert_eq!(
        steps[0]["format"],
        json!("flac"),
        "flattened audio format: {body}"
    );
    assert_eq!(steps[0]["bit_rate"], json!(950));
    assert_eq!(steps[0]["sample_rate"], json!(44100));
    assert_eq!(steps[0]["channels"], json!(2));
    assert!(
        steps[0].get("track").is_none(),
        "SoundTrackItem must be flattened: {body}"
    );
    assert_eq!(steps.last().expect("last")["track_id"], json!("t_far"));
    assert!(body["avg_smoothness_pct"].as_u64().is_some(), "{body}");
    assert!(
        !steps.iter().any(|s| s["track_id"] == "t_rested"),
        "journey must exclude rested tracks on interior steps: {body}"
    );

    // 10. Multi-tag explorer: GET /api/v3/sound/tags & /api/v3/sound/tags/tracks
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/tags?view=mine&selected=ambient",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["selected"], json!(["ambient"]), "{body}");
    assert!(body["matching_tracks"].as_u64().unwrap_or(0) >= 3, "{body}");
    assert_eq!(body["tags"].as_array().map(Vec::len), Some(14));

    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/tags/tracks?tags=ambient,electronic&view=mine&limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tag_tracks = body["tracks"].as_array().expect("tag tracks");
    assert!(!tag_tracks.is_empty(), "{body}");
    assert!(
        !tag_tracks.iter().any(|t| t["track_id"] == "t_rested"),
        "tags/tracks must exclude rested tracks: {body}"
    );
    assert!(
        tag_tracks[0]["score_pct"].as_u64().unwrap_or(0) > 0,
        "{body}"
    );
    assert_eq!(
        tag_tracks[0]["format"],
        json!("flac"),
        "flattened audio format: {body}"
    );
    assert_eq!(tag_tracks[0]["bit_rate"], json!(950));
    assert_eq!(tag_tracks[0]["sample_rate"], json!(44100));
    assert_eq!(tag_tracks[0]["channels"], json!(2));
    assert!(
        tag_tracks[0].get("track").is_none(),
        "SoundTrackItem must be flattened: {body}"
    );

    // Invalid tag returns 400.
    let (status, _) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/tags?selected=not_a_real_tag",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 11. GET /api/v3/library/albums/{id}/similar-by-ear on an UNMATCHED local-only album!
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/library/albums/al_unm1/similar-by-ear?view=mine&limit=5",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], json!("al_unm1"));
    let sim_albums = body["albums"].as_array().expect("similar albums");
    assert_eq!(sim_albums.len(), 1, "{body}");
    assert_eq!(sim_albums[0]["album_id"], json!("al_unm2"));
    assert_eq!(sim_albums[0]["release_group_mbid"], Value::Null);
    assert_eq!(sim_albums[0]["art_missing"], json!(true));

    // 11b. GET /api/v3/library/tracks/{id}/similar hydrates seed metadata (and art_missing)
    //      so direct links and hard reloads on /sound?tab=bench&seed=<id> render full details.
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/library/tracks/t_seed/similar?limit=5",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["seed"]["track_id"], json!("t_seed"), "{body}");
    assert_eq!(body["seed"]["title"], json!("Seed Song"), "{body}");
    assert_eq!(body["seed"]["artist_name"], json!("Seed Band"), "{body}");
    assert_eq!(body["seed"]["album_id"], json!("al_seed"), "{body}");
    assert_eq!(body["seed"]["art_missing"], json!(false), "{body}");

    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/library/tracks/t_smooth/similar?limit=5",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["seed"]["track_id"], json!("t_smooth"), "{body}");
    assert_eq!(body["seed"]["title"], json!("Smooth Song"), "{body}");
    assert_eq!(body["seed"]["art_missing"], json!(true), "{body}");

    // 11c. Sound Hub LibraryMode::Own & MAY_PLAY isolation across all 7 remaining routes.
    // Route 1: GET /api/v3/sound/map (view=mine, view=server, and Whole-mode removed exclusion).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/map?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_map_mine: Vec<&str> = body["album_ids"]
        .as_array()
        .expect("album_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        r_map_mine,
        vec!["al_seed"],
        "restricted view=mine map must exclude asked, unowned, and Ada's albums: {body}"
    );

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/map?view=server",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_map_server: Vec<&str> = body["album_ids"]
        .as_array()
        .expect("album_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in ["al_seed", "al_srv_fb", "al_srv_ok", "al_srv_pl"] {
        assert!(
            r_map_server.contains(&expected),
            "restricted view=server map missing {expected}: {body}"
        );
    }

    let (status, body) = api(
        &app,
        &whole_u.authorization,
        "GET",
        "/api/v3/sound/map?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let w_map_mine: Vec<&str> = body["album_ids"]
        .as_array()
        .expect("album_ids")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(w_map_mine.contains(&"al_seed") && w_map_mine.contains(&"al_smooth"));
    for removed in ["al_srv_ok", "al_srv_fb", "al_srv_pl"] {
        assert!(
            !w_map_mine.contains(&removed),
            "whole_u view=mine map leaked removed album {removed}: {body}"
        );
    }

    // Route 2: POST /api/v3/sound/map/inspect (view=mine isolation + view=server MAY_PLAY gate).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({
            "album_ids": ["al_seed", "al_srv_fb", "al_srv_ok", "al_srv_pl", "al_smooth"],
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_insp_mine = body["albums"].as_array().expect("albums");
    assert_eq!(r_insp_mine.len(), 1, "{body}");
    assert_eq!(r_insp_mine[0]["album_id"], json!("al_seed"));
    assert_eq!(r_insp_mine[0]["place"], json!("yours"));
    assert_eq!(r_insp_mine[0]["playable"], json!(true));

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({
            "album_ids": ["al_seed", "al_srv_fb", "al_srv_ok", "al_srv_pl"],
            "view": "server"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_insp_srv: Vec<(&str, &str, bool)> = body["albums"]
        .as_array()
        .expect("albums")
        .iter()
        .map(|a| {
            (
                a["album_id"].as_str().expect("album_id"),
                a["place"].as_str().expect("place"),
                a["playable"].as_bool().expect("playable"),
            )
        })
        .collect();
    assert_eq!(
        r_insp_srv,
        vec![
            ("al_seed", "yours", true),
            ("al_srv_fb", "waiting", false),
            ("al_srv_ok", "on_server", false),
            ("al_srv_pl", "on_server", true),
        ],
        "restricted map/inspect view=server must enforce MAY_PLAY: {body}"
    );

    // Route 3: POST /api/v3/sound/map/tracks (view=mine isolation + view=server MAY_PLAY gate).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/map/tracks",
        Some(json!({
            "album_ids": ["al_seed", "al_srv_fb", "al_srv_ok", "al_srv_pl", "al_smooth"],
            "view": "mine",
            "limit": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_mt_mine: Vec<&str> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .filter_map(|t| t["track_id"].as_str())
        .collect();
    assert_eq!(r_mt_mine, vec!["t_seed"], "{body}");

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/map/tracks",
        Some(json!({
            "album_ids": ["al_seed", "al_srv_fb", "al_srv_ok", "al_srv_pl"],
            "view": "server",
            "limit": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut r_mt_srv: Vec<(&str, &str, bool)> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|t| {
            (
                t["track_id"].as_str().expect("track_id"),
                t["place"].as_str().expect("place"),
                t["playable"].as_bool().expect("playable"),
            )
        })
        .collect();
    r_mt_srv.sort_by_key(|(id, _, _)| *id);
    assert_eq!(
        r_mt_srv,
        vec![
            ("t_seed", "yours", true),
            ("t_srv_fb", "waiting", false),
            ("t_srv_ok", "on_server", false),
            ("t_srv_pl", "on_server", true),
        ],
        "restricted map/tracks view=server must enforce MAY_PLAY: {body}"
    );

    // Route 4: POST /api/v3/sound/journey (view=mine rejects unowned/asked endpoints with 404;
    // view=server annotates every step with accurate place and MAY_PLAY playable).
    for (from_id, to_id) in [
        ("t_seed", "t_srv_ok"),
        ("t_srv_fb", "t_seed"),
        ("t_srv_pl", "t_far"),
    ] {
        let (status, body) = api(
            &app,
            &restricted.authorization,
            "POST",
            "/api/v3/sound/journey",
            Some(json!({
                "from_track_id": from_id,
                "to_track_id": to_id,
                "steps": 3,
                "view": "mine"
            })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "restricted journey view=mine must reject ({from_id} -> {to_id}): {body}"
        );
    }

    for (from_id, to_id, expected_start, expected_end) in [
        ("t_seed", "t_srv_ok", ("yours", true), ("on_server", false)),
        (
            "t_srv_fb",
            "t_srv_pl",
            ("waiting", false),
            ("on_server", true),
        ),
    ] {
        let (status, body) = api(
            &app,
            &restricted.authorization,
            "POST",
            "/api/v3/sound/journey",
            Some(json!({
                "from_track_id": from_id,
                "to_track_id": to_id,
                "steps": 3,
                "view": "server"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let j_steps = body["steps"].as_array().expect("steps");
        assert!(j_steps.len() >= 2, "{body}");
        assert_eq!(j_steps[0]["track_id"], json!(from_id));
        assert_eq!(
            (
                j_steps[0]["place"].as_str().expect("place"),
                j_steps[0]["playable"].as_bool().expect("playable"),
            ),
            expected_start,
            "{body}"
        );
        let last = j_steps.last().expect("last step");
        assert_eq!(last["track_id"], json!(to_id));
        assert_eq!(
            (
                last["place"].as_str().expect("place"),
                last["playable"].as_bool().expect("playable"),
            ),
            expected_end,
            "{body}"
        );
        for step in j_steps {
            let tid = step["track_id"].as_str().expect("track_id");
            let place = step["place"].as_str().expect("place");
            let playable = step["playable"].as_bool().expect("playable");
            let expected_playable = place == "yours" || tid == "t_srv_pl";
            assert_eq!(
                playable, expected_playable,
                "journey step {tid} ({place}) violated MAY_PLAY: {body}"
            );
            if tid == "t_srv_fb" {
                assert_eq!(place, "waiting", "{body}");
            }
        }
    }

    // Route 5: GET /api/v3/sound/tags (view=mine counts only added albums; zero count on unowned tags).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/tags?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_analysed_tracks"], json!(1), "{body}");
    assert_eq!(body["matching_tracks"], json!(1), "{body}");
    let tag_count_in = |resp: &Value, slug: &str| -> u64 {
        resp["tags"]
            .as_array()
            .expect("tags")
            .iter()
            .find(|t| t["slug"] == slug)
            .and_then(|t| t["count"].as_u64())
            .expect("tag slug present")
    };
    assert_eq!(tag_count_in(&body, "ambient"), 1, "{body}");
    assert_eq!(tag_count_in(&body, "electronic"), 1, "{body}");
    assert_eq!(
        tag_count_in(&body, "acoustic"),
        0,
        "restricted view=mine must not count unowned acoustic tracks: {body}"
    );
    assert_eq!(
        tag_count_in(&body, "mellow"),
        0,
        "restricted view=mine must not count unowned mellow tracks: {body}"
    );

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/tags?view=mine&selected=ambient",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_analysed_tracks"], json!(1), "{body}");
    assert_eq!(body["matching_tracks"], json!(1), "{body}");

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/tags?view=server",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["total_analysed_tracks"].as_u64().unwrap_or(0) >= 15,
        "{body}"
    );
    assert!(tag_count_in(&body, "acoustic") > 0, "{body}");
    assert!(tag_count_in(&body, "mellow") > 0, "{body}");

    // Route 6: GET /api/v3/sound/tags/tracks (view=mine isolation + view=server MAY_PLAY).
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/tags/tracks?tags=ambient&view=mine&limit=20",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_tt_mine: Vec<&str> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .filter_map(|t| t["track_id"].as_str())
        .collect();
    assert_eq!(r_tt_mine, vec!["t_seed"], "{body}");

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/tags/tracks?tags=ambient&view=server&limit=20",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_tt_srv: std::collections::HashMap<&str, (&str, bool)> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|t| {
            (
                t["track_id"].as_str().expect("track_id"),
                (
                    t["place"].as_str().expect("place"),
                    t["playable"].as_bool().expect("playable"),
                ),
            )
        })
        .collect();
    assert_eq!(r_tt_srv.get("t_seed"), Some(&("yours", true)), "{body}");
    assert_eq!(
        r_tt_srv.get("t_srv_fb"),
        Some(&("waiting", false)),
        "{body}"
    );
    assert_eq!(
        r_tt_srv.get("t_srv_ok"),
        Some(&("on_server", false)),
        "{body}"
    );
    assert_eq!(
        r_tt_srv.get("t_srv_pl"),
        Some(&("on_server", true)),
        "{body}"
    );

    // Route 7: GET /api/v3/library/albums/{id}/similar-by-ear:
    // - `view=mine` closes seed-visibility leak (404 for unowned album `al_unm1`, 200 empty for owned `al_seed`).
    // - `view=server` checks `may_play_on` on sample tracks so playlist-accessible `al_srv_pl` is playable.
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/library/albums/al_seed/similar-by-ear?view=mine&limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["albums"].as_array().map(Vec::len),
        Some(0),
        "restricted similar-by-ear view=mine for al_seed leaked unowned album: {body}"
    );
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/library/albums/al_unm1/similar-by-ear?view=mine&limit=10",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted similar-by-ear view=mine for unowned al_unm1 must return 404 (Keep::Mine seed check): {body}"
    );

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/library/albums/al_smooth/similar-by-ear?view=mine&limit=10",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted similar-by-ear view=mine for unowned al_smooth must return 404 (Keep::Mine seed check): {body}"
    );

    let (status, body) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/library/albums/al_smooth/similar-by-ear?view=server&limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r_sbe_srv: std::collections::HashMap<&str, (&str, bool)> = body["albums"]
        .as_array()
        .expect("albums")
        .iter()
        .map(|a| {
            (
                a["album_id"].as_str().expect("album_id"),
                (
                    a["place"].as_str().expect("place"),
                    a["playable"].as_bool().expect("playable"),
                ),
            )
        })
        .collect();
    assert_eq!(r_sbe_srv.get("al_seed"), Some(&("yours", true)), "{body}");
    assert_eq!(
        r_sbe_srv.get("al_srv_fb"),
        Some(&("waiting", false)),
        "{body}"
    );
    assert_eq!(
        r_sbe_srv.get("al_srv_ok"),
        Some(&("on_server", false)),
        "{body}"
    );
    assert_eq!(
        r_sbe_srv.get("al_srv_pl"),
        Some(&("on_server", true)),
        "similar-by-ear view=server must reflect may_play_on for playlist-playable album: {body}"
    );

    // 12. GET /api/v3/sound/clock nudges background `discover.mixes` persistence
    //     when `needs_rebuild == true` (absent stored mixes), skips nudge on explicit `?tz=`,
    //     enforces S2-5 isolation, and does not duplicate tracks in slots[].
    let (status, _) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/clock?tz=Not/A_Zone",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Seed Ready morning (08:00 UTC) and late-night (01:00 UTC) plays for ada with no stored
    // catalog_time_mixes so read_clock_for_user sees needs_rebuild=true.
    let ada_clock_id = ada.user_id.clone();
    let recent_day_ms = (now_ms / 86_400_000 - 2) * 86_400_000;
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        tx.execute(
            "INSERT OR REPLACE INTO user_listening_prefs (user_id, timezone, updated_at) \
             VALUES (?1, 'UTC', 1)",
            [&ada_clock_id],
        )?;
        let morning_tracks = [
            ("t_seed", "al_seed", "ar_seed"),
            ("t_smooth", "al_smooth", "ar_smooth"),
            ("t_deep", "al_deep", "ar_deep"),
            ("t_member", "al_member", "ar_member"),
            ("t_b1", "al_b1", "ar_b1"),
        ];
        let night_tracks = [
            ("t_neigh_seed", "al_neigh_seed", "ar_neigh_seed"),
            ("t_neigh_hit", "al_neigh_hit", "ar_neigh_hit"),
            ("t_b3", "al_b3", "ar_b3"),
            ("t_far", "al_far", "ar_far"),
            ("t_unm1_a", "al_unm1", "ar_unm1"),
        ];
        for i in 0..10usize {
            let (tid, aid, arid) = morning_tracks[i % morning_tracks.len()];
            tx.execute(
                "INSERT INTO library_play_history \
                 (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Morning', 'Artist', ?6)",
                rusqlite::params![
                    format!("clk-m-{i}"),
                    &ada_clock_id,
                    tid,
                    aid,
                    arid,
                    recent_day_ms + 8 * 3_600_000 + (i as i64) * 60_000,
                ],
            )?;
            let (tid, aid, arid) = night_tracks[i % night_tracks.len()];
            tx.execute(
                "INSERT INTO library_play_history \
                 (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Night', 'Artist', ?6)",
                rusqlite::params![
                    format!("clk-n-{i}"),
                    &ada_clock_id,
                    tid,
                    aid,
                    arid,
                    recent_day_ms + 3_600_000 + (i as i64) * 60_000,
                ],
            )?;
        }
        Ok(())
    })
    .await
    .expect("seed ready clock plays for ada");

    // Explicit `?tz=` preview override must NOT enqueue `discover.mixes`.
    let (status, _) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/clock?tz=America/New_York",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mix_jobs_after_override: i64 = app
        .state()
        .catalog
        .sound
        .db
        .read("check_no_clock_mix_jobs_on_tz_override", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'discover.mixes'",
                [],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .expect("count mix jobs");
    assert_eq!(
        mix_jobs_after_override, 0,
        "GET /api/v3/sound/clock?tz= override must not enqueue discover.mixes"
    );

    // Default GET /api/v3/sound/clock sees needs_rebuild=true and nudges background `discover.mixes`.
    let (status, ada_clock_default) =
        api(&app, &ada.authorization, "GET", "/api/v3/sound/clock", None).await;
    assert_eq!(status, StatusCode::OK, "{ada_clock_default}");
    let mix_jobs: i64 = app
        .state()
        .catalog
        .sound
        .db
        .read("check_clock_nudged_mix_job", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'discover.mixes'",
                [],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .expect("count mix jobs");
    assert_eq!(
        mix_jobs, 1,
        "GET /api/v3/sound/clock must nudge discover.mixes when needs_rebuild is true"
    );
    assert_eq!(
        ada_clock_default["status"]["state"],
        json!("ready"),
        "{ada_clock_default}"
    );
    assert!(
        !ada_clock_default["mixes"]
            .as_array()
            .expect("mixes array")
            .is_empty(),
        "Ready clock should include hydrated top-level mixes: {ada_clock_default}"
    );
    let clock_track = &ada_clock_default["mixes"][0]["tracks"][0];
    assert_eq!(
        clock_track["format"],
        json!("flac"),
        "flattened clock track audio format: {clock_track}"
    );
    assert_eq!(clock_track["bit_rate"], json!(950));
    assert_eq!(clock_track["sample_rate"], json!(44100));
    assert_eq!(clock_track["channels"], json!(2));
    assert!(
        clock_track.get("track").is_none(),
        "ClockMixTrackView must flatten SoundTrackItem: {clock_track}"
    );
    for slot in ada_clock_default["slots"].as_array().expect("slots array") {
        assert!(
            slot.get("mix").is_none(),
            "SoundClockResponse.slots must carry metadata only (no duplicate mix payload): {slot}"
        );
    }

    let (status, ada_clock) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/clock?tz=America/New_York",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ada_clock}");
    assert_eq!(ada_clock["timezone"], json!("America/New_York"));
    assert_eq!(ada_clock["rested_track_count"], json!(1), "{ada_clock}");

    let (status, rest_clock) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/clock?tz=America/New_York",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest_clock}");
    assert_eq!(
        rest_clock["rested_track_count"],
        json!(0),
        "S2-5: ada's rested skips must never leak to restricted user: {rest_clock}"
    );

    // 13. Listening Room Crate ByEar: GET /api/v3/library/suggestions?seed_track_id=t_seed
    let (status, body) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/library/suggestions?seed_track_id=t_seed&limit=12",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("suggestion items");
    let by_ear: Vec<&Value> = items.iter().filter(|it| it["reason"] == "by_ear").collect();
    assert!(!by_ear.is_empty(), "expected by_ear suggestions: {body}");
    assert!(by_ear.len() <= 3, "at most 3 by_ear suggestions: {body}");
    assert!(
        by_ear[0]["track_number"].as_i64().is_some(),
        "by_ear suggestions must hydrate track_number: {body}"
    );
    assert!(
        !by_ear.iter().any(|it| it["track_id"] == "t_rested"),
        "by_ear suggestions must exclude rested tracks: {body}"
    );

    // 14. Queue DJ quality upgrades:
    //     - Lineage symmetric 2-hop (Solo -> Band -> Bandmate) + d <= 0.25 ceiling
    //     - Scout Tier 3 d <= 0.25 ceiling (never queues unrelated server tracks)
    //     - Scout Tier 2 acoustic Daily Mix ranking + real-track preference over album fallback
    let ada_dj_id = ada.user_id.clone();
    let mb_mate = "10000000-0000-4000-8000-000000000010";
    let mb_mate_far = "10000000-0000-4000-8000-000000000011";
    let rg_far_mix = "20000000-0000-4000-8000-000000000020";
    let rg_near_mix = "20000000-0000-4000-8000-000000000021";
    let mb_far_mix_artist = "10000000-0000-4000-8000-000000000020";
    let mb_near_mix_artist = "10000000-0000-4000-8000-000000000021";

    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        // Close bandmate (15 deg, d ~ 0.0014 from t_member at 12 deg) and far bandmate (88 deg, d > 0.25).
        insert_album_track(
            tx,
            "ar_mate",
            "Bandmate Close",
            Some(mb_mate),
            "al_mate",
            "Bandmate Album",
            None,
            "t_mate",
            "Bandmate Song",
            1,
            1,
            210.0,
            15.0,
            &[(28, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_mate_far",
            "Bandmate Far",
            Some(mb_mate_far),
            "al_mate_far",
            "Bandmate Far Album",
            None,
            "t_mate_far",
            "Bandmate Far Song",
            1,
            1,
            210.0,
            88.0,
            &[(29, 210)],
        )?;
        // Unowned server track far away (85 deg -> d = 0.91 > 0.25 from t_seed).
        insert_album_track(
            tx,
            "ar_srv_far",
            "Server Far Artist",
            None,
            "al_srv_far",
            "Server Far Album",
            None,
            "t_srv_far",
            "Server Far Track",
            1,
            1,
            210.0,
            85.0,
            &[(29, 210)],
        )?;
        for alb in ["al_mate", "al_mate_far"] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'added', 1000)",
                rusqlite::params![&ada_dj_id, alb],
            )?;
        }
        // Symmetric 2-hop links: Solo (mb_member) -Forward-> Band (mb_seed) -Backward-> Bandmates.
        // Also seed multi-kind rows (`member_of_band` active + `founder` ended) on the same
        // artist pair and 8 distinct members (16 raw backward rows > 12) to prove dedup before
        // the `<= 12` orchestra cap and `ended &= row.ended` preservation.
        tx.execute(
            "INSERT INTO catalog_band_links \
             (artist_mbid, position, kind, direction, linked_mbid, linked_name, ended) \
             VALUES (?1, 0, 'member_of_band', 'forward', ?2, 'Seed Band', 0), \
                    (?1, 1, 'founder', 'forward', ?2, 'Seed Band (Founder)', 1)",
            rusqlite::params![mb_member, mb_seed],
        )?;
        tx.execute(
            "INSERT INTO catalog_band_links \
             (artist_mbid, position, kind, direction, linked_mbid, linked_name, ended) \
             VALUES (?1, 1, 'member_of_band', 'backward', ?2, 'Bandmate Close', 0), \
                    (?1, 2, 'member_of_band', 'backward', ?3, 'Bandmate Far', 0), \
                    (?1, 3, 'founder', 'backward', ?4, 'Solo Member', 1), \
                    (?1, 4, 'founder', 'backward', ?2, 'Bandmate Close', 1), \
                    (?1, 5, 'founder', 'backward', ?3, 'Bandmate Far', 1)",
            rusqlite::params![mb_seed, mb_mate, mb_mate_far, mb_member],
        )?;
        for extra in 0..5u8 {
            let extra_mbid = format!("10000000-0000-4000-8000-00000000009{extra}");
            let pos_base = 6 + i64::from(extra) * 2;
            tx.execute(
                "INSERT INTO catalog_band_links \
                 (artist_mbid, position, kind, direction, linked_mbid, linked_name, ended) \
                 VALUES (?1, ?2, 'member_of_band', 'backward', ?4, 'Extra Member', 0), \
                        (?1, ?3, 'founder', 'backward', ?4, 'Extra Member', 1)",
                rusqlite::params![mb_seed, pos_base, pos_base + 1, extra_mbid],
            )?;
        }

        // Two kept Daily Mixes for ada:
        // - mix_0 (far, 85 deg via t_far) lists New track "Far Mix Song"
        // - mix_1 (near, 5 deg via t_smooth) lists New track "Near Mix Song"
        let reason_json = r#"{"kind":"your_artists","line":"Close to Seed Band.","artists":[]}"#;
        tx.execute(
            "INSERT INTO catalog_mixes \
             (id, user_id, mix_no, day, built_at, name, group_anchor_mbid, named_artists, yours_count, new_count) \
             VALUES ('mix_far', ?1, 0, '2026-12-25', ?2, 'Far Mix', ?3, '[]', 1, 1), \
                    ('mix_near', ?1, 1, '2026-12-25', ?2, 'Near Mix', ?3, '[]', 1, 1)",
            rusqlite::params![&ada_dj_id, now_ms, mb_seed],
        )?;
        tx.execute(
            "INSERT INTO catalog_mix_tracks \
             (mix_id, position, kind, local_track_id, recording_mbid, release_group_mbid, title, \
              artist_name, artist_mbid, album_title, reason) \
             VALUES ('mix_far', 0, 'artist', 't_far', NULL, NULL, 'Far Destination', 'Far Artist', NULL, 'Far Album', NULL), \
                    ('mix_far', 1, 'new', NULL, NULL, ?1, 'Far Mix Song', 'Far Mix Artist', ?2, 'Far Mix Album', ?5), \
                    ('mix_near', 0, 'artist', 't_smooth', NULL, NULL, 'Smooth Song', 'Smooth Artist', NULL, 'Smooth Album', NULL), \
                    ('mix_near', 1, 'new', NULL, NULL, ?3, 'Near Mix Song', 'Near Mix Artist', ?4, 'Near Mix Album', ?5)",
            rusqlite::params![
                rg_far_mix,
                mb_far_mix_artist,
                rg_near_mix,
                mb_near_mix_artist,
                reason_json,
            ],
        )?;
        Ok(())
    })
    .await
    .expect("seed dj quality upgrades");

    // 14a. Lineage symmetric 2-hop (Solo -> Band -> Bandmate) picks close bandmate and drops far (d > 0.25).
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "lineage",
            "current_track_id": "t_member",
            "exclude_track_ids": ["t_seed"],
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lin_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("lineage picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert_eq!(
        lin_ids,
        vec!["t_mate"],
        "symmetric 2-hop must find close bandmate and drop d > 0.25 bandmate: {body}"
    );
    assert_eq!(body["picks"][0]["trace"], json!("Via Seed Band"));

    // 14b. Scout Tier 3 distance cap: far unowned server track (d = 0.91 > 0.25) is excluded!
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "exclude_track_ids": ["t_srv_ok", "t_srv_pl"],
            "include_previews": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let scout_t3_ids: Vec<&str> = body["picks"]
        .as_array()
        .expect("scout t3 picks")
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        !scout_t3_ids.contains(&"t_srv_far"),
        "Scout Tier 3 must cap distance at d <= 0.25: {body}"
    );

    // 14c. Scout Tier 2 acoustic Daily Mix ranking & real-track preference:
    //      Even though mix_far is mix_no=0 and mix_near is mix_no=1, scouting from
    //      t_seed (0 deg) picks "Near Mix Song" FIRST and excludes bare album fallback
    //      "Fresh Horizon" while real track candidates exist!
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "include_previews": true,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let scout_titles: Vec<&str> = body["picks"]
        .as_array()
        .expect("scout mix picks")
        .iter()
        .filter_map(|p| p["discover"]["title"].as_str())
        .collect();
    assert_eq!(
        scout_titles.first().copied(),
        Some("Near Mix Song"),
        "Scout must rank acoustically closest Daily Mix first: {body}"
    );
    assert!(
        !scout_titles.contains(&"Fresh Horizon"),
        "Scout must not mix in bare release-group album titles when real track candidates exist: {body}"
    );

    // 14d. ALAC detection (`m4a` + `bit_depth IS NOT NULL` -> `"alac"`) via `track_codec!`.
    app.state()
        .catalog
        .sound
        .db
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed_alac_track",
            |tx| {
                tx.execute(
                    "UPDATE local_tracks SET file_format = 'm4a', bit_depth = 16, bit_rate = 1024, \
                 sample_rate = 48000, channels = 2 WHERE id = 't_smooth'",
                    [],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .expect("update t_smooth to alac");
    let (status, body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_seed",
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alac_pick = body["picks"]
        .as_array()
        .expect("smooth picks")
        .iter()
        .find(|p| p["track"]["track_id"] == json!("t_smooth"))
        .expect("t_smooth pick present");
    assert_eq!(alac_pick["track"]["format"], json!("alac"), "{alac_pick}");
    assert_eq!(alac_pick["track"]["bit_rate"], json!(1024));
    assert_eq!(alac_pick["track"]["sample_rate"], json!(48000));
    assert_eq!(alac_pick["track"]["channels"], json!(2));

    // 15. Wave 1 backend elevations:
    //     - Keep::Mine seed-visibility closure on tracks/{id}/similar, dj/picks, alchemy, by_ear
    //     - Atlas lens columns (release_years, album_dr_scores, S2-5 user_play_counts) + album track expansion
    //     - Sculptable journey + reroll-hop + Sound Alchemy (A + B - C)
    //     - Clock Right Now + Taste-Drift Eras (S2-5 isolated)
    //     - Steerable DJs (play_unrated: false, Arc, Timepiece)
    //     - Home Board stat-metrics endpoint
    let (status, _) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/library/tracks/t_unm1_a/similar?view=mine",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted tracks/similar view=mine must return 404 for unowned seed"
    );
    let (status, body) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_unm1_a",
            "view": "mine",
            "limit": 3
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted dj/picks view=mine must return 404 for unowned seed: {body}"
    );
    let (status, _) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({
            "seed_a_track_id": "t_unm1_a",
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted alchemy view=mine must return 404 for unowned seed"
    );

    // Atlas lens columns & strict S2-5 user_play_counts isolation + album track expansion.
    let (status, ada_map) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/map?view=server",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ada_map}");
    let n_albums = ada_map["album_ids"].as_array().expect("album_ids").len();
    assert_eq!(
        ada_map["release_years"].as_array().map(Vec::len),
        Some(n_albums)
    );
    assert_eq!(
        ada_map["album_dr_scores"].as_array().map(Vec::len),
        Some(n_albums)
    );
    assert_eq!(
        ada_map["user_play_counts"].as_array().map(Vec::len),
        Some(n_albums)
    );
    assert_eq!(
        ada_map["user_last_played_at"].as_array().map(Vec::len),
        Some(n_albums)
    );
    let ada_total_map_plays: u64 = ada_map["user_play_counts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_u64())
        .sum();
    assert!(
        ada_total_map_plays > 0,
        "ada should see her own album plays on Atlas"
    );
    let (status, rest_map) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/map?view=server",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest_map}");
    let rest_total_map_plays: u64 = rest_map["user_play_counts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_u64())
        .sum();
    assert_eq!(
        rest_total_map_plays, 0,
        "S2-5: ada's Atlas play footprint must NEVER leak to restricted user"
    );
    let (status, expanded) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/map/album/al_seed/tracks?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{expanded}");
    assert_eq!(expanded["album_id"], json!("al_seed"));
    assert!(!expanded["tracks"].as_array().unwrap().is_empty());

    // Sculptable Journey + Reroll Hop + Sound Alchemy.
    let (status, reroll) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/journey/reroll-hop",
        Some(json!({
            "prev_track_id": "t_seed",
            "next_track_id": "t_b3",
            "banned_track_ids": ["t_b1"],
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reroll}");
    if let Some(step) = reroll.get("step").filter(|v| !v.is_null()) {
        assert_ne!(
            step["track_id"],
            json!("t_b1"),
            "reroll must exclude banned track"
        );
    }
    let (status, alch) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({
            "seed_a_track_id": "t_seed",
            "seed_b_track_id": "t_b1",
            "seed_b_weight": 0.7,
            "avoid_c_track_id": "t_far",
            "avoid_c_weight": 0.6,
            "novelty": "deep_cuts",
            "limit": 5,
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{alch}");
    assert!(
        !alch["tracks"].as_array().unwrap().is_empty(),
        "alchemy should return ranked blend tracks: {alch}"
    );
    assert!(
        !alch["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["track_id"] == json!("t_rested")),
        "alchemy must exclude rested tracks: {alch}"
    );

    // Clock Right Now + Taste-Drift Eras (S2-5 isolated).
    let (status, right_now) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/clock/right-now",
        Some(json!({ "tz": "UTC", "limit": 15 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{right_now}");
    assert!(
        !right_now["tracks"].as_array().unwrap().is_empty(),
        "ada has >= 20 analysed plays so Right Now must return a playable mix: {right_now}"
    );
    let (status, ada_drift) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/sound/clock/drift?tz=UTC",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ada_drift}");
    assert!(
        !ada_drift["eras"].as_array().unwrap().is_empty(),
        "ada's recent plays should form a taste-drift era: {ada_drift}"
    );
    let (status, rest_drift) = api(
        &app,
        &restricted.authorization,
        "GET",
        "/api/v3/sound/clock/drift?tz=UTC",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest_drift}");
    assert!(
        rest_drift["eras"].as_array().unwrap().is_empty(),
        "S2-5: ada's taste drift must never leak to restricted user: {rest_drift}"
    );

    // Steerable DJs: `play_unrated: false`, `Arc`, `Timepiece`.
    let (status, unrated_off) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_seed",
            "min_rating": 3,
            "play_unrated": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unrated_off}");
    assert!(
        unrated_off["picks"].as_array().unwrap().is_empty(),
        "play_unrated=false with min_rating=3 must exclude unrated and 1-star tracks: {unrated_off}"
    );
    for extra_mode in ["arc", "timepiece"] {
        let (status, extra_body) = api(
            &app,
            &ada.authorization,
            "POST",
            "/api/v3/sound/dj/picks",
            Some(json!({
                "mode": extra_mode,
                "current_track_id": "t_seed",
                "drift": "balanced",
                "familiarity": "mixed",
                "limit": 3
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "mode={extra_mode}: {extra_body}");
        assert_eq!(extra_body["mode"], json!(extra_mode));
    }

    // Home Board stat-metrics endpoint.
    let (status, stat_metrics) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/me/layouts/stat-metrics",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stat_metrics}");
    assert!(
        stat_metrics["sound_analysed"].as_u64().unwrap_or(0) > 0,
        "stat-metrics must count caller-visible analysed tracks: {stat_metrics}"
    );

    // 16. Review Pass 1 regressions:
    //     - Restricted journey & reroll-hop enforce `may_play_on` under `view=server`
    //     - Corrupt/unmeasurable FLAC loses to clean MP3; Scout never swaps OnServer -> Yours;
    //       DeepCut never swaps unplayed -> heavily played
    //     - `play_unrated: false` works with `min_rating: None`
    //     - Duplicate or endpoint-matching `locked_hops` return 400
    //     - Alchemy `Balanced` applies skip penalty and `A - 1.0*A` returns empty
    //     - `reroll-hop` uses batched candidate LUFS continuity
    //     - `ReadOnly` API key GET `/api/v3/sound/clock` does NOT write `discover.mixes`
    //     - `stat-metrics` reports `sound_analysed == 0` when sound analysis is OFF
    let ada_r1_id = ada.user_id.clone();
    let rest_r1_id = restricted.user_id.clone();
    let rec_corrupt = "33333333-0000-4000-8000-000000000001";
    let rec_scout = "33333333-0000-4000-8000-000000000002";
    let rec_deep = "33333333-0000-4000-8000-000000000003";
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        // Two acoustically-tied bridge tracks between t_seed (0 deg) and t_b3 (60 deg)
        // for LUFS continuity on reroll-hop: both at 30 deg, one -14 LUFS (matches endpoints)
        // and one -2 LUFS (loud outlier).
        insert_album_track(
            tx,
            "ar_lufs_loud",
            "Loud Outlier",
            None,
            "al_lufs_loud",
            "Loud Outlier Album",
            None,
            "t_lufs_loud",
            "Loud Bridge",
            1,
            1,
            210.0,
            30.0,
            &[(28, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_lufs_even",
            "Even Bridge Artist",
            None,
            "al_lufs_even",
            "Even Bridge Album",
            None,
            "t_lufs_even",
            "Even Bridge",
            1,
            1,
            210.0,
            30.0,
            &[(28, 200)],
        )?;
        // Corrupt unmeasurable FLAC vs clean MP3 sharing `rec_corrupt`.
        insert_album_track(
            tx,
            "ar_corr",
            "Mastering Artist",
            None,
            "al_corr_mp3",
            "Clean MP3 Edition",
            None,
            "t_corr_mp3",
            "Same Recording",
            1,
            1,
            210.0,
            6.0,
            &[(28, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_corr",
            "Mastering Artist",
            None,
            "al_corr_flac",
            "Corrupt FLAC Edition",
            None,
            "t_corr_flac",
            "Same Recording",
            1,
            1,
            210.0,
            6.0,
            &[(28, 200)],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'mp3', replaygain_track_gain = -4.0 WHERE id = 't_corr_mp3'",
            [],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'flac', replaygain_track_gain = -4.0 WHERE id = 't_corr_flac'",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_track_recordings (local_track_id, recording_mbid) VALUES \
             ('t_corr_mp3', ?1), ('t_corr_flac', ?1)",
            rusqlite::params![rec_corrupt],
        )?;
        tx.execute(
            "INSERT INTO library_loudness_measurements \
             (local_track_id, stat_revision, outcome, dr_score, transcode_verdict, flac_md5_status, bit_depth_padded, measured_at) \
             VALUES ('t_corr_flac', 'rev1', 'unmeasurable', NULL, NULL, NULL, NULL, ?1)",
            rusqlite::params![now_ms],
        )?;
        // Scout OnServer MP3 (`t_srv_ok`) sharing `rec_scout` with an owned FLAC (`t_yours_flac`)
        // to prove Scout does NOT upgrade OnServer -> Yours and drop the pick!
        insert_album_track(
            tx,
            "ar_scout_dup",
            "Scout Dup Artist",
            None,
            "al_yours_flac",
            "Owned FLAC Copy",
            None,
            "t_yours_flac",
            "Owned FLAC",
            1,
            1,
            210.0,
            40.0,
            &[(28, 200)],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'mp3' WHERE id = 't_srv_ok'",
            [],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'flac' WHERE id = 't_yours_flac'",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_track_recordings (local_track_id, recording_mbid) VALUES \
             ('t_srv_ok', ?1), ('t_yours_flac', ?1)",
            rusqlite::params![rec_scout],
        )?;
        tx.execute(
            "INSERT INTO library_loudness_measurements \
             (local_track_id, stat_revision, outcome, peak, blocks, dr_score, transcode_verdict, flac_md5_status, bit_depth_padded, measured_at) \
             VALUES ('t_yours_flac', 'rev1', 'measured', 0.9, X'00000000', 12.0, 'clean', 'pass', 0, ?1)",
            rusqlite::params![now_ms],
        )?;
        // DeepCut unplayed MP3 (`t_dc_mp3`) sharing `rec_deep` with a heavily-played FLAC (`t_dc_played_flac`).
        insert_album_track(
            tx,
            "ar_dc_dup",
            "DeepCut Dup Artist",
            None,
            "al_dc_mp3",
            "DeepCut MP3 Album",
            None,
            "t_dc_mp3",
            "DeepCut Song",
            1,
            1,
            210.0,
            7.0,
            &[(28, 200)],
        )?;
        insert_album_track(
            tx,
            "ar_dc_dup",
            "DeepCut Dup Artist",
            None,
            "al_dc_flac",
            "DeepCut Played FLAC Album",
            None,
            "t_dc_played_flac",
            "DeepCut Song",
            1,
            1,
            210.0,
            7.0,
            &[(28, 200)],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'mp3' WHERE id = 't_dc_mp3'",
            [],
        )?;
        tx.execute(
            "UPDATE local_tracks SET file_format = 'flac' WHERE id = 't_dc_played_flac'",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_track_recordings (local_track_id, recording_mbid) VALUES \
             ('t_dc_mp3', ?1), ('t_dc_played_flac', ?1)",
            rusqlite::params![rec_deep],
        )?;
        tx.execute(
            "INSERT INTO library_loudness_measurements \
             (local_track_id, stat_revision, outcome, peak, blocks, dr_score, transcode_verdict, flac_md5_status, bit_depth_padded, measured_at) \
             VALUES ('t_dc_played_flac', 'rev1', 'measured', 0.9, X'00000000', 13.0, 'clean', 'pass', 0, ?1)",
            rusqlite::params![now_ms],
        )?;
        // Mark `t_dc_played_flac` as heavily played recently for ada.
        for p in 0..5i64 {
            tx.execute(
                "INSERT INTO library_play_history \
                 (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES (?1, ?2, 't_dc_played_flac', 'al_dc_flac', 'ar_dc_dup', 'DeepCut Song', 'DeepCut Dup Artist', ?3)",
                rusqlite::params![format!("ph_dc_{p}"), &ada_r1_id, now_ms - (p + 1) * 60_000],
            )?;
        }
        // Set replaygain_track_gain -> LUFS = -18 - gain:
        // gain=-4 => -14 LUFS; gain=-16 => -2 LUFS.
        tx.execute(
            "UPDATE local_tracks SET replaygain_track_gain = -4.0 \
             WHERE id IN ('t_seed', 't_b3', 't_lufs_even')",
            [],
        )?;
        tx.execute(
            "UPDATE local_tracks SET replaygain_track_gain = -16.0 WHERE id = 't_lufs_loud'",
            [],
        )?;
        // Add new albums to ada's library.
        for alb in [
            "al_lufs_loud",
            "al_lufs_even",
            "al_corr_mp3",
            "al_corr_flac",
            "al_yours_flac",
            "al_dc_mp3",
            "al_dc_flac",
        ] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'added', 1000)",
                rusqlite::params![&ada_r1_id, alb],
            )?;
        }
        // Give `restricted` user a second owned album at 60 deg (`al_rest_end`) so we can
        // ask for a `view=server` journey from `t_seed` (0 deg) -> `t_rest_end` (60 deg)
        // and verify NO unplayable server tracks (like `t_b1`, `t_b2`, `t_srv_ok`) sneak in!
        insert_album_track(
            tx,
            "ar_rest_end",
            "Restricted End",
            None,
            "al_rest_end",
            "Restricted End Album",
            None,
            "t_rest_end",
            "Restricted End Track",
            1,
            1,
            210.0,
            60.0,
            &[(28, 200)],
        )?;
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_rest_end', 'added', 1000)",
            rusqlite::params![&rest_r1_id],
        )?;
        // Give ada a 4-star rating on `t_smooth` so `play_unrated: false` with `min_rating: None`
        // keeps `t_smooth` while excluding all unrated neighbours.
        tx.execute(
            "INSERT OR REPLACE INTO catalog_user_ratings \
             (user_id, item_kind, item_id, rating, rated_at) \
             VALUES (?1, 'track', 't_smooth', 4, ?2)",
            rusqlite::params![&ada_r1_id, now_ms],
        )?;
        // Demote `t_b1` (20 deg, symmetric with `t_b2` at 45 deg around 32.5 deg midpoint
        // of `t_seed` + `t_b3`) with 1 early skip (score 1.0: < 1.5 rested, > 0 penalized)
        // to prove Alchemy Balanced applies `skips.penalty` and flips `t_b2` ahead of `t_b1`.
        tx.execute(
            "INSERT INTO media_playback_events \
             (id, user_id, local_track_id, track_name, artist_name, source, client, \
              started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted) \
             VALUES ('ev_alch_demote', ?1, 't_b1', 'Step One', 'Bridge Artist 1', \
                     'local', 'web', ?2, ?2, 5000, 210000, 'skipped', 'album', 0)",
            rusqlite::params![&ada_r1_id, now_ms - 1000],
        )?;
        Ok(())
    })
    .await
    .expect("seed pass 1 regression fixtures");

    // 16a. Blocker 2: restricted user `journey` & `reroll-hop` under `view=server` must
    //      NEVER pick unplayable `OnServer` interior tracks.
    let (status, rest_journey) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/journey",
        Some(json!({
            "from_track_id": "t_seed",
            "to_track_id": "t_rest_end",
            "steps": 5,
            "view": "server"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest_journey}");
    let rj_steps = rest_journey["steps"].as_array().expect("journey steps");
    for step in rj_steps {
        assert_eq!(
            step["playable"],
            json!(true),
            "restricted journey view=server must never pick unplayable track: {step}"
        );
    }
    let (status, rest_reroll) = api(
        &app,
        &restricted.authorization,
        "POST",
        "/api/v3/sound/journey/reroll-hop",
        Some(json!({
            "prev_track_id": "t_seed",
            "next_track_id": "t_rest_end",
            "view": "server"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest_reroll}");
    if let Some(step) = rest_reroll.get("step").filter(|v| !v.is_null()) {
        assert_eq!(
            step["playable"],
            json!(true),
            "restricted reroll-hop view=server must never pick unplayable track: {step}"
        );
    }

    // 16b. Major 1: Corrupt/unmeasurable FLAC must NOT beat clean MP3; Scout must NOT
    //      upgrade OnServer MP3 -> Yours FLAC; DeepCut must NOT swap unplayed -> played FLAC.
    let (status, corr_body) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_seed",
            "exclude_track_ids": ["t_smooth", "t_dc_mp3", "t_dc_played_flac", "t_b1", "t_b2", "t_b3", "t_member", "t_mate", "t_lufs_even", "t_lufs_loud"],
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{corr_body}");
    let corr_ids: Vec<&str> = corr_body["picks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        corr_ids.contains(&"t_corr_mp3") && !corr_ids.contains(&"t_corr_flac"),
        "clean MP3 must beat unmeasurable/corrupt FLAC: {corr_body}"
    );

    let (status, scout_dup) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "scout",
            "current_track_id": "t_seed",
            "exclude_track_ids": ["t_srv_pl"],
            "include_previews": false,
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scout_dup}");
    let scout_dup_ids: Vec<&str> = scout_dup["picks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        scout_dup_ids.contains(&"t_srv_ok"),
        "Scout Tier 3 must keep OnServer t_srv_ok instead of swapping to Yours t_yours_flac: {scout_dup}"
    );

    let (status, dc_dup) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "deep_cut",
            "current_track_id": "t_seed",
            "exclude_track_ids": ["t_smooth", "t_corr_mp3", "t_corr_flac", "t_b1", "t_b2", "t_b3", "t_member", "t_mate", "t_lufs_even", "t_lufs_loud"],
            "limit": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dc_dup}");
    let dc_dup_ids: Vec<&str> = dc_dup["picks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert!(
        dc_dup_ids.contains(&"t_dc_mp3") && !dc_dup_ids.contains(&"t_dc_played_flac"),
        "DeepCut must NOT upgrade unplayed MP3 to heavily-played sibling FLAC: {dc_dup}"
    );

    // 16c. Major 5: HTTP `reroll-hop` uses batched candidate LUFS continuity to choose
    //      `t_lufs_even` (-14 LUFS) over acoustically-tied `t_lufs_loud` (-2 LUFS).
    let (status, lufs_reroll) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/journey/reroll-hop",
        Some(json!({
            "prev_track_id": "t_seed",
            "next_track_id": "t_b3",
            "banned_track_ids": ["t_b1", "t_b2", "t_deep_mid", "t_yours_flac"],
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lufs_reroll}");
    assert_eq!(
        lufs_reroll["step"]["track_id"],
        json!("t_lufs_even"),
        "HTTP reroll-hop must prefer LUFS-matched t_lufs_even over loud outlier t_lufs_loud: {lufs_reroll}"
    );

    // 16d. Major 6: `play_unrated: false` WITHOUT `min_rating` excludes unrated tracks;
    //      duplicate/endpoint `locked_hops` return 400; Alchemy Balanced applies skip penalty
    //      and `A - 1.0*A` returns empty tracks.
    let (status, unrated_no_floor) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({
            "mode": "freeze",
            "current_track_id": "t_seed",
            "play_unrated": false,
            "limit": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unrated_no_floor}");
    let rated_only_ids: Vec<&str> = unrated_no_floor["picks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["track"]["track_id"].as_str())
        .collect();
    assert_eq!(
        rated_only_ids,
        vec!["t_smooth", "t_lowrated"],
        "play_unrated=false with min_rating=None must return only rated tracks (t_smooth, t_lowrated) and exclude all unrated tracks: {unrated_no_floor}"
    );

    let (status, dup_lock) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/journey",
        Some(json!({
            "from_track_id": "t_seed",
            "to_track_id": "t_b3",
            "steps": 5,
            "locked_hops": [
                { "index": 1, "track_id": "t_b1" },
                { "index": 2, "track_id": "t_b1" }
            ],
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "duplicate locked_hops track_id must return 400: {dup_lock}"
    );
    let (status, endpoint_lock) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/journey",
        Some(json!({
            "from_track_id": "t_seed",
            "to_track_id": "t_b3",
            "steps": 5,
            "locked_hops": [
                { "index": 1, "track_id": "t_seed" }
            ],
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "locked_hops matching from_track_id must return 400: {endpoint_lock}"
    );

    let (status, alch_bal) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({
            "seed_a_track_id": "t_seed",
            "seed_b_track_id": "t_b3",
            "seed_b_weight": 1.0,
            "novelty": "balanced",
            "limit": 10,
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{alch_bal}");
    let bal_ids: Vec<&str> = alch_bal["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["track_id"].as_str())
        .collect();
    let pos_b2 = bal_ids.iter().position(|&id| id == "t_b2");
    let pos_b1 = bal_ids.iter().position(|&id| id == "t_b1");
    assert!(
        pos_b2.is_some() && pos_b1.is_some_and(|p1| pos_b2.unwrap() < p1),
        "Alchemy Balanced must apply skip penalty pushing demoted t_b1 behind symmetric peer t_b2: {bal_ids:?}"
    );

    let (status, alch_cancel) = api(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({
            "seed_a_track_id": "t_seed",
            "avoid_c_track_id": "t_seed",
            "avoid_c_weight": 1.0,
            "view": "mine"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{alch_cancel}");
    assert!(
        alch_cancel["tracks"].as_array().unwrap().is_empty(),
        "A - 1.0*A cancellation must return empty tracks: {alch_cancel}"
    );

    // 16e. Major 4: `ReadOnly` API key GET `/api/v3/sound/clock` must NOT enqueue a
    //      `discover.mixes` write job even when stored mixes are missing.
    let (status, key_resp) = api(
        &app,
        &admin,
        "POST",
        "/api/v3/admin/api-keys",
        Some(json!({
            "name": "readonly-clock-probe",
            "scope": "read_only",
            "expiry": "never"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{key_resp}");
    let ro_token = key_resp["token"].as_str().expect("api key token");
    let ro_auth = format!("Bearer {ro_token}");
    // Mirror ada's Ready clock plays onto the admin user so the ReadOnly API
    // key actually evaluates a `Ready` clock with `needs_rebuild == true`,
    // proving the API-key guard suppresses the background SQLite write.
    let ada_uid = ada.user_id.clone();
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        let admin_id: String =
            tx.query_row("SELECT id FROM auth_users WHERE role = 'admin' LIMIT 1", [], |r| {
                r.get(0)
            })?;
        tx.execute(
            "INSERT OR IGNORE INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             SELECT ?1, local_album_id, 'added', 1000 FROM library_user_albums WHERE user_id = ?2",
            rusqlite::params![&admin_id, &ada_uid],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO library_play_history \
             (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
             SELECT 'adm-' || id, ?1, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at \
             FROM library_play_history WHERE user_id = ?2",
            rusqlite::params![&admin_id, &ada_uid],
        )?;
        tx.execute("DELETE FROM durable_jobs WHERE kind = 'discover.mixes'", [])?;
        tx.execute("DELETE FROM catalog_time_mixes", [])?;
        Ok(())
    })
    .await
    .expect("seed admin clock plays and clear mixes jobs");
    let (status, ro_clock) = api(&app, &ro_auth, "GET", "/api/v3/sound/clock", None).await;
    assert_eq!(status, StatusCode::OK, "{ro_clock}");
    assert_eq!(
        ro_clock["status"]["state"],
        json!("ready"),
        "admin ReadOnly clock must be Ready to exercise the needs_rebuild guard: {ro_clock}"
    );
    let ro_queued: i64 = app
        .state()
        .catalog
        .sound
        .db
        .read("count_ro_clock_jobs", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'discover.mixes'",
                [],
                |row| row.get(0),
            )
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .expect("count jobs");
    assert_eq!(
        ro_queued, 0,
        "ReadOnly API key GET /api/v3/sound/clock must NOT enqueue discover.mixes SQLite writes"
    );

    // 16f. Major 2: `GET /api/v3/me/layouts/stat-metrics` must report `sound_analysed == 0`
    //      when sound analysis is switched OFF (even while `library_sound_analyses` rows remain).
    let (status, body) = api(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({
            "sound_analysis_enabled": false,
            "sound_analysis_paused": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, stat_off) = api(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/me/layouts/stat-metrics",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stat_off}");
    assert_eq!(
        stat_off["sound_analysed"],
        json!(0),
        "stat-metrics must report sound_analysed=0 while sound analysis is off: {stat_off}"
    );
    let (status, body) = api(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({
            "sound_analysis_enabled": true,
            "sound_analysis_paused": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Zero outbound HTTP calls across all new DJ assertions too!
    assert_eq!(
        outbound_hits.load(Ordering::SeqCst),
        hits_before_dj,
        "POST /api/v3/sound/dj/picks must still make ZERO outbound HTTP calls"
    );

    trap_handle.abort();
    app.stop().await;
}

/// A song taken out by itself is no pick of its album's: the map, its album's
/// sample, the tags, similar songs and journeys leave it out of the person's
/// library, and the server's view says it is not theirs.
#[tokio::test]
async fn a_song_taken_out_leaves_the_sound_picks_of_ones_library() {
    let app = TestApp::start_with("sound-song-out", closed_outbound()).await;
    let admin = app.login_admin().await;
    let settings = json!({ "sound_analysis_enabled": true, "sound_analysis_paused": false });
    let (status, body) = api(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(settings),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ada = app.login_user("ada").await;
    let ada_id = ada.user_id.clone();
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        for (artist, album, track, no, degrees) in [
            ("ar_seed", "al_seed", "t_seed", 1, 0.0),
            ("ar_pair", "al_pair", "t_out", 1, 4.0),
            ("ar_pair", "al_pair", "t_kept", 2, 8.0),
        ] {
            insert_album_track(
                tx,
                artist,
                artist,
                None,
                album,
                album,
                None,
                track,
                track,
                no,
                1,
                200.0,
                degrees,
                &[(28, 220)],
            )?;
        }
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 0 WHERE id = ?1",
            [&ada_id],
        )?;
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_seed', 'added', 1000), (?1, 'al_pair', 'added', 1000)",
            [&ada_id],
        )?;
        Ok(())
    })
    .await
    .expect("seeds");

    let ask = async |method: &str, uri: &str, body: Option<Value>| {
        api(&app, &ada.authorization, method, uri, body).await
    };
    let analysed = async || ask("GET", "/api/v3/sound/tags?view=mine", None).await.1;
    assert_eq!(analysed().await["total_analysed_tracks"], json!(3));

    let song = Some(json!({ "track_ids": ["t_out"] }));
    let (status, body) = ask("DELETE", "/api/v3/me/library/tracks", song).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(analysed().await["total_analysed_tracks"], json!(2));
    let pair = |view: &str| Some(json!({ "album_ids": ["al_pair"], "view": view }));
    let places = |body: &Value| -> Vec<(String, String)> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        body["tracks"]
            .as_array()
            .expect("tracks")
            .iter()
            .map(|track| (text(&track["track_id"]), text(&track["place"])))
            .collect()
    };
    let of = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(track, place)| ((*track).to_owned(), (*place).to_owned()))
            .collect()
    };
    let (_, body) = ask("POST", "/api/v3/sound/map/tracks", pair("mine")).await;
    assert_eq!(places(&body), of(&[("t_kept", "yours")]), "{body}");
    let (_, body) = ask("POST", "/api/v3/sound/map/tracks", pair("server")).await;
    assert_eq!(
        places(&body),
        of(&[("t_out", "on_server"), ("t_kept", "yours")]),
        "{body}"
    );
    let (_, body) = ask("POST", "/api/v3/sound/map/inspect", pair("mine")).await;
    assert_eq!(
        body["albums"][0]["sample_track_id"],
        json!("t_kept"),
        "{body}"
    );
    assert_eq!(body["albums"][0]["track_count"], json!(1), "{body}");
    let to = |id: &str| Some(json!({ "from_track_id": "t_seed", "to_track_id": id, "steps": 3 }));
    let (status, _) = ask("POST", "/api/v3/sound/journey", to("t_out")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = ask("POST", "/api/v3/sound/journey", to("t_kept")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A restricted user holding only 1 of 2 tracks on a partial album cannot fetch
/// the unowned track by id, inspect its spectrogram, or receive/seed it across
/// Sound Hub, DJ modes, Alchemy, Journey, Sound Map, Track Sound, Similar, or Clock.
#[tokio::test]
async fn restricted_user_partial_album_never_leaks_unowned_tracks() {
    let app = TestApp::start_with("sound-restricted-partial", closed_outbound()).await;
    let admin = app.login_admin().await;
    let (status, body) = api(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({ "sound_analysis_enabled": true, "sound_analysis_paused": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ada = app.login_user("ada").await;
    let ada_id = ada.user_id.clone();
    let now_ms = app.state().auth.session_auth.clock.now_ms();
    let recent_day_ms = (now_ms / 86_400_000 - 1) * 86_400_000;
    let mb_seed = "11111111-1111-4111-8111-111111111101";
    let mb_pair = "11111111-1111-4111-8111-111111111102";
    let mb_extra = "11111111-1111-4111-8111-111111111103";
    let mb_deep = "11111111-1111-4111-8111-111111111104";
    let mb_pub = "11111111-1111-4111-8111-111111111105";
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        for (artist, artist_mbid, album, track, no, degrees) in [
            ("ar_seed", Some(mb_seed), "al_seed", "t_seed", 1, 0.0),
            ("ar_pair", Some(mb_pair), "al_pair", "t_out", 1, 12.0),
            ("ar_pair", Some(mb_pair), "al_pair", "t_kept", 2, 16.0),
            ("ar_deep", Some(mb_deep), "al_deep", "t_deep", 1, 20.0),
            ("ar_extra", Some(mb_extra), "al_extra", "t_extra_1", 1, 24.0),
            ("ar_extra", Some(mb_extra), "al_extra", "t_extra_2", 2, 28.0),
            ("ar_extra", Some(mb_extra), "al_extra", "t_extra_3", 3, 34.0),
            ("ar_night", None, "al_night", "t_night_1", 1, 140.0),
            ("ar_night", None, "al_night", "t_night_2", 2, 150.0),
            ("ar_night", None, "al_night", "t_night_3", 3, 160.0),
            ("ar_night", None, "al_night", "t_night_4", 4, 165.0),
            ("ar_night", None, "al_night", "t_night_5", 5, 170.0),
            ("ar_pub", Some(mb_pub), "al_pub", "t_pub", 1, 18.0),
        ] {
            insert_album_track(
                tx,
                artist,
                artist,
                artist_mbid,
                album,
                album,
                None,
                track,
                track,
                no,
                1,
                200.0,
                degrees,
                &[(28, 220)],
            )?;
        }
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = ?1",
            [&ada_id],
        )?;
        // Ada has `al_seed`, `al_deep`, `al_extra`, `al_night` whole and ONLY `t_kept` on `al_pair` (`t_out` is absent).
        // `t_pub` is unowned by Ada but in an admin's public playlist so `scout` has a valid playable pick.
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_seed', 'added', 1000), (?1, 'al_pair', 'added', 1000), \
                    (?1, 'al_deep', 'added', 1000), (?1, 'al_extra', 'added', 1000), \
                    (?1, 'al_night', 'added', 1000)",
            [&ada_id],
        )?;
        let admin_id: String = tx.query_row(
            "SELECT id FROM auth_users WHERE role = 'admin' LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
             VALUES ('pl_scout_pub', 'Public Scout Mix', 1000, 1000, ?1, 1)",
            [&admin_id],
        )?;
        tx.execute(
            "INSERT INTO catalog_playlist_tracks \
             (id, playlist_id, position, track_name, artist_name, album_name, source_type, created_at, library_file_id) \
             VALUES ('pe_scout_1', 'pl_scout_pub', 0, 't_pub', 'ar_pub', 'al_pub', 'local', 1000, 't_pub')",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_user_partial_albums (user_id, local_album_id) \
             VALUES (?1, 'al_pair')",
            [&ada_id],
        )?;
        tx.execute(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
             VALUES (?1, 't_out', 'absent', 1000)",
            [&ada_id],
        )?;
        // Seed band-link lineage from ar_seed -> ar_pair so DJ `lineage` MUST return
        // `t_kept` (and NEVER the closer unowned `t_out` on the same album!).
        tx.execute(
            "INSERT INTO catalog_band_links \
             (artist_mbid, position, kind, direction, linked_mbid, linked_name, ended) \
             VALUES (?1, 0, 'member_of_band', 'backward', ?2, 'ar_pair', 0)",
            rusqlite::params![mb_seed, mb_pair],
        )?;
        // Seed ready Sound Clock prefs & play history across morning & night slots
        // so both live (`?tz=`) and default clock paths return non-empty mixes.
        tx.execute(
            "INSERT OR REPLACE INTO user_listening_prefs (user_id, timezone, updated_at) \
             VALUES (?1, 'UTC', 1)",
            [&ada_id],
        )?;
        let morning_clock_tracks = [
            ("t_seed", "al_seed", "ar_seed"),
            ("t_kept", "al_pair", "ar_pair"),
            ("t_extra_1", "al_extra", "ar_extra"),
            ("t_extra_2", "al_extra", "ar_extra"),
            ("t_extra_3", "al_extra", "ar_extra"),
        ];
        let night_clock_tracks = [
            ("t_night_1", "al_night", "ar_night"),
            ("t_night_2", "al_night", "ar_night"),
            ("t_night_3", "al_night", "ar_night"),
            ("t_night_4", "al_night", "ar_night"),
            ("t_night_5", "al_night", "ar_night"),
        ];
        for i in 0..10usize {
            let (tid, aid, arid) = morning_clock_tracks[i % morning_clock_tracks.len()];
            tx.execute(
                "INSERT INTO library_play_history \
                 (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Morning', 'Artist', ?6)",
                rusqlite::params![
                    format!("rp-m-{i}"),
                    &ada_id,
                    tid,
                    aid,
                    arid,
                    recent_day_ms + 8 * 3_600_000 + (i as i64) * 60_000,
                ],
            )?;
            let (tid, aid, arid) = night_clock_tracks[i % night_clock_tracks.len()];
            tx.execute(
                "INSERT INTO library_play_history \
                 (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Night', 'Artist', ?6)",
                rusqlite::params![
                    format!("rp-n-{i}"),
                    &ada_id,
                    tid,
                    aid,
                    arid,
                    recent_day_ms + 3_600_000 + (i as i64) * 60_000,
                ],
            )?;
        }
        Ok(())
    })
    .await
    .expect("seeds");

    let ask = async |method: &str, uri: &str, body: Option<Value>| {
        api(&app, &ada.authorization, method, uri, body).await
    };

    // 1. PR #1212 single-track lookup & spectrogram guard: unowned track -> 404, owned track -> 200.
    let (status, _) = ask("GET", "/api/v3/library/tracks/t_out", None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted user must get 404 on unowned track by id"
    );
    let (status, body) = ask("GET", "/api/v3/library/tracks/t_kept", None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "owned track on partial album opens: {body}"
    );
    let (status, _) = ask("GET", "/api/v3/library/tracks/t_out/spectrogram", None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted user must get 404 on unowned spectrogram"
    );

    // 2. Sound Map album tracks, inspect, and tracks never leak `t_out`.
    let (status, body) = ask(
        "GET",
        "/api/v3/sound/map/album/al_pair/tracks?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.to_string().contains("t_out"),
        "map/album/tracks leaked t_out: {body}"
    );
    assert!(
        body.to_string().contains("t_kept"),
        "map/album/tracks must include t_kept: {body}"
    );

    let (status, body) = ask(
        "POST",
        "/api/v3/sound/map/inspect",
        Some(json!({ "album_ids": ["al_pair"], "view": "mine" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["albums"][0]["sample_track_id"],
        json!("t_kept"),
        "{body}"
    );

    // 3. Track Sound & Similar never leak `t_out`.
    let (status, _) = ask("GET", "/api/v3/library/tracks/t_out/sound", None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "restricted user must get 404 on unowned track sound"
    );
    let (status, body) = ask(
        "GET",
        "/api/v3/library/tracks/t_seed/similar?view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.to_string().contains("t_out"),
        "similar tracks leaked t_out: {body}"
    );
    assert!(
        body.to_string().contains("t_kept"),
        "similar tracks must return non-empty owned candidate t_kept: {body}"
    );

    // 4. Alchemy, Journey, Sound Tags, and DJ modes never return or seed from `t_out`.
    let (status, _) = ask(
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({ "seed_a_track_id": "t_out", "view": "mine" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "alchemy must 404 on unowned seed"
    );
    let (status, body) = ask(
        "POST",
        "/api/v3/sound/alchemy",
        Some(json!({ "seed_a_track_id": "t_seed", "view": "mine" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.to_string().contains("t_out"),
        "alchemy leaked t_out: {body}"
    );
    assert!(
        body.to_string().contains("t_kept"),
        "alchemy must return owned t_kept: {body}"
    );

    let (status, _) = ask(
        "POST",
        "/api/v3/sound/dj/picks",
        Some(json!({ "mode": "freeze", "current_track_id": "t_out", "view": "mine" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "dj/picks must 404 on unowned seed"
    );

    for mode in ["freeze", "arc", "timepiece", "deep_cut", "scout", "lineage"] {
        let (status, body) = ask(
            "POST",
            "/api/v3/sound/dj/picks",
            Some(json!({ "mode": mode, "current_track_id": "t_seed", "view": "mine" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "dj mode {mode}: {body}");
        assert!(
            !body["picks"].as_array().is_none_or(|p| p.is_empty()),
            "dj mode {mode} must return non-empty picks (non-vacuous): {body}"
        );
        assert!(
            !body.to_string().contains("t_out"),
            "dj mode {mode} leaked t_out: {body}"
        );
        if mode == "lineage" {
            assert!(
                body.to_string().contains("t_kept"),
                "lineage must pick owned band-linked t_kept instead of t_out: {body}"
            );
        }
    }

    let (status, body) = ask(
        "GET",
        "/api/v3/sound/tags/tracks?tags=ambient&view=mine",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.to_string().contains("t_out"),
        "sound/tags/tracks leaked t_out: {body}"
    );
    assert!(
        body.to_string().contains("t_kept"),
        "sound/tags/tracks must include t_kept: {body}"
    );

    // 5. Sound Clock (both default build path and `?tz=` live path) return non-empty mixes excluding `t_out`.
    for uri in [
        "/api/v3/sound/clock?view=mine",
        "/api/v3/sound/clock?tz=America/New_York&view=mine",
    ] {
        let (status, body) = ask("GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body["status"]["state"], json!("ready"), "{uri}: {body}");
        assert!(
            !body["mixes"].as_array().is_none_or(|m| m.is_empty()),
            "{uri} must return non-empty mixes (non-vacuous): {body}"
        );
        assert!(
            !body.to_string().contains("t_out"),
            "{uri} leaked t_out: {body}"
        );
    }
}
