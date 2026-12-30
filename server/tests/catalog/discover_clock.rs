//! Strictly private Listening Clock, Time-of-Day mixes, and Unified Skip
//! Learning over a real migrated SQLite database.

use std::collections::HashSet;
use std::sync::Arc;

use droppedneedle_auth::Role;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_catalog::collections::discover_lists::DiscoverList;
use droppedneedle_catalog::discover::clock::{ClockSound, ClockStatus, read_clock_for_user};
use droppedneedle_catalog::discover::mixes::KIND as MIXES_KIND;
use droppedneedle_catalog::discover::models::{TimeMixTrackKind, TimeSlot};
use droppedneedle_catalog::discover::skips::SkipProfile;
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_catalog::year::ServerZone;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_providers::Providers;

use crate::common::ScratchDir;
use crate::common::auth::{AuthRig, test_principal};
use crate::discover_common::{DAY as DAY_MS, discover_deps, due, insert, queued, seen_at, vec_at};

/// 50-byte raw MSD_musicnn sigmoid scores with selected raw indices boosted.
fn tags_with(boosts: &[(usize, u8)]) -> Vec<u8> {
    let mut raw = vec![5u8; 50];
    for &(idx, score) in boosts {
        raw[idx] = score;
    }
    raw
}

#[tokio::test]
async fn clock_and_skips_enforce_s2_5_isolation_and_divergence_gate() {
    let dir = ScratchDir::new("discover-clock");
    let rig = AuthRig::new("discover-clock").await;
    let db = rig.platform.db.clone();
    // Anchor clock to 2026-06-15T12:00:00Z (summer EDT for America/New_York).
    let now_ms: i64 = 1_781_524_800_000;
    rig.clock().set(now_ms);

    // Seed two users (Ada and Bo) plus 20 analysed tracks split into two
    // acoustically distinct clusters:
    // - m0..m9: 0 deg, Acoustic (idx 29) + Mellow (idx 17)
    // - n0..n9: 90 deg, Ambient (idx 28) + Electronic (idx 4)
    // Each on its own album/artist with a known release_group_mbid so Feedback
    // and LibraryView filtering can be proved end to end.
    db.write(Lane::Foreground, "seed clock fixtures", move |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
             ('ada', 'Ada', 'user', 0), ('bo', 'Bo', 'user', 0);",
        )?;
        let morning_tags = tags_with(&[(29, 230), (17, 210)]);
        let night_tags = tags_with(&[(28, 235), (4, 225)]);

        for i in 0..10usize {
            let (m_id, m_art, m_alb, m_rg) = (
                format!("m{i}"),
                format!("art-m{i}"),
                format!("alb-m{i}"),
                format!("11111111-0000-4000-8000-{i:012}"),
            );
            let (n_id, n_art, n_alb, n_rg) = (
                format!("n{i}"),
                format!("art-n{i}"),
                format!("alb-n{i}"),
                format!("22222222-0000-4000-8000-{i:012}"),
            );
            for (tid, aid, alid, rg, title, deg, tags) in [
                (
                    &m_id,
                    &m_art,
                    &m_alb,
                    &m_rg,
                    format!("Morning {i}"),
                    (i as f64) * 0.5,
                    &morning_tags,
                ),
                (
                    &n_id,
                    &n_art,
                    &n_alb,
                    &n_rg,
                    format!("Night {i}"),
                    90.0 + (i as f64) * 0.5,
                    &night_tags,
                ),
            ] {
                let artist_mbid = format!(
                    "{:08x}-0000-4000-8000-000000000000",
                    if tid.starts_with('m') { i + 1 } else { i + 101 }
                );
                tx.execute(
                    "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                     VALUES (?1, ?1, ?1, 'group', 1, 1)",
                    [aid],
                )?;
                tx.execute(
                    "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                     provider_artist_id, decision_source, selected_at) \
                     VALUES (?1, 'musicbrainz', ?2, 'manual', 1)",
                    [aid, &artist_mbid],
                )?;
                tx.execute(
                    "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                     album_artist_id, grouping_source, created_at, updated_at) \
                     VALUES (?1, 'r1', ?1, ?1, ?1, ?2, 'automatic', 1, 1)",
                    [alid, aid],
                )?;
                tx.execute(
                    "INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, decision_source, selected_at) \
                     VALUES (?1, 'musicbrainz', ?2, 'manual', 1)",
                    [alid, rg],
                )?;
                tx.execute(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                     path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                     artist_name, album_title, album_title_folded, file_format, duration_seconds, \
                     availability, ingest_source, imported_at, membership_source, replaygain_track_gain) \
                     VALUES (?1, ?2, 'r1', '/m/' || ?1, ?1, ?1, 1000, 1, 'rev-' || ?1, ?3, ?3, \
                     ?4, ?2, ?2, 'flac', 200.0, 'indexed', 'scan', 1, 'automatic', ?5)",
                    rusqlite::params![tid, alid, title, aid, -(i as f64)],
                )?;
                tx.execute(
                    "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
                     VALUES (?1, 0, ?2, 'main')",
                    [tid, aid],
                )?;
                tx.execute(
                    "INSERT INTO library_sound_analyses (local_track_id, analysis_version, \
                     stat_revision, model, outcome, vector, tags, analysed_seconds, analysed_at) \
                     VALUES (?1, 1, 'rev-' || ?1, 'MSD_musicnn', 'analysed', ?2, ?3, 1.0, 1)",
                    rusqlite::params![tid, vec_at(deg), tags],
                )?;
            }
        }
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed clock fixtures");

    // -----------------------------------------------------------------------
    // 1. Unified Skip Learning + S2-5 isolation + Play-count firewall + EQP
    // -----------------------------------------------------------------------
    let play_count_before: i64 = db
        .read("count plays before skip events", |conn| {
            conn.query_row("SELECT COUNT(*) FROM library_play_history", [], |r| {
                r.get(0)
            })
            .map_err(DbError::from)
        })
        .await
        .expect("count");

    db.write(Lane::Foreground, "seed skip events", move |tx| {
        let mut ins = tx.prepare(
            "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
             artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
             ended_by, came_from, counted) VALUES (?1, ?2, ?3, 'T', 'A', 'local', ?4, ?5, ?5, \
             ?6, ?7, ?8, 'album', 0)",
        )?;
        // m0: two early Web skips (r = 0.10 -> +1.0 each => 2.0 >= 1.5 -> RESTED for Ada)
        ins.execute(rusqlite::params![
            "ev-1",
            "ada",
            "m0",
            "web",
            now_ms - 2_000,
            20_000,
            200_000,
            "skipped"
        ])?;
        ins.execute(rusqlite::params![
            "ev-2",
            "ada",
            "m0",
            "web",
            now_ms - 1_000,
            15_000,
            200_000,
            "skipped"
        ])?;
        // m1: one mid Web skip (r = 0.35 -> +0.60 => DEMOTED for Ada)
        ins.execute(rusqlite::params![
            "ev-3",
            "ada",
            "m1",
            "web",
            now_ms - 1_000,
            70_000,
            200_000,
            "skipped"
        ])?;
        // m2: Subsonic soft early stop (>= 3s, dur >= 60s, r = 0.20 < 0.35 -> +0.45 => DEMOTED)
        ins.execute(rusqlite::params![
            "ev-4",
            "ada",
            "m2",
            "subsonic",
            now_ms - 1_000,
            40_000,
            200_000,
            "stopped"
        ])?;
        // m3: accidental double-tap (< 1500ms) -> IGNORED even when repeated
        for k in 0..4 {
            ins.execute(rusqlite::params![
                format!("ev-tap-{k}"),
                "ada",
                "m3",
                "web",
                now_ms - 1_000 + k,
                1_200,
                200_000,
                "skipped"
            ])?;
        }
        // m4: two early skips (+2.0) followed by one full finish: (2.0 * 0.35 - 0.85).max(0) = 0.0 (RECOVERED!)
        ins.execute(rusqlite::params![
            "ev-5",
            "ada",
            "m4",
            "web",
            now_ms - 3_000,
            10_000,
            200_000,
            "skipped"
        ])?;
        ins.execute(rusqlite::params![
            "ev-6",
            "ada",
            "m4",
            "web",
            now_ms - 2_000,
            10_000,
            200_000,
            "skipped"
        ])?;
        ins.execute(rusqlite::params![
            "ev-7",
            "ada",
            "m4",
            "web",
            now_ms - 1_000,
            195_000,
            200_000,
            "finished"
        ])?;
        // m5: soft Jellyfin stop on short track (< 60s) -> IGNORED
        ins.execute(rusqlite::params![
            "ev-8",
            "ada",
            "m5",
            "jellyfin",
            now_ms - 1_000,
            10_000,
            45_000,
            "stopped"
        ])?;
        // m6: two early skips 42 days ago (2 half-lives: 2.0 * 0.25 = 0.50 -> DEMOTED, NOT rested!)
        ins.execute(rusqlite::params![
            "ev-9",
            "ada",
            "m6",
            "web",
            now_ms - 42 * DAY_MS,
            10_000,
            200_000,
            "skipped"
        ])?;
        ins.execute(rusqlite::params![
            "ev-10",
            "ada",
            "m6",
            "web",
            now_ms - 42 * DAY_MS + 1000,
            10_000,
            200_000,
            "skipped"
        ])?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed skips");

    let ada_skips = SkipProfile::load(&db, "ada", now_ms)
        .await
        .expect("ada skips");
    let bo_skips = SkipProfile::load(&db, "bo", now_ms)
        .await
        .expect("bo skips");

    assert!(ada_skips.is_rested("m0"), "m0 rested for Ada");
    assert_eq!(ada_skips.rested_count(), 1);
    assert!(
        !ada_skips.is_rested("m1")
            && ada_skips.penalty("m1") > 0.0
            && ada_skips.penalty("m1") <= 0.06,
        "m1 demoted for Ada: {}",
        ada_skips.penalty("m1")
    );
    assert!(
        !ada_skips.is_rested("m2") && ada_skips.penalty("m2") > 0.0,
        "m2 soft-stopped on subsonic demoted for Ada"
    );
    assert!(
        !ada_skips.is_rested("m3") && ada_skips.penalty("m3") == 0.0,
        "m3 < 1.5s ignored"
    );
    assert!(
        !ada_skips.is_rested("m4") && ada_skips.penalty("m4") == 0.0,
        "m4 recovered on finish"
    );
    assert!(
        !ada_skips.is_rested("m5") && ada_skips.penalty("m5") == 0.0,
        "m5 short track ignored"
    );
    assert!(
        !ada_skips.is_rested("m6") && ada_skips.penalty("m6") > 0.0,
        "m6 decayed from 2.0 to 0.50 after 42d"
    );
    // S2-5 isolation: Ada's skips NEVER leak into Bo.
    assert_eq!(bo_skips.rested_count(), 0);
    assert!(bo_skips.demoted.is_empty());

    // Play-count firewall: media_playback_events NEVER touches library_play_history.
    let play_count_after: i64 = db
        .read("count plays after skip events", |conn| {
            conn.query_row("SELECT COUNT(*) FROM library_play_history", [], |r| {
                r.get(0)
            })
            .map_err(DbError::from)
        })
        .await
        .expect("count");
    assert_eq!(play_count_before, play_count_after);

    // Covering-index EXPLAIN QUERY PLAN checks for BOTH SkipProfile and ListeningClock.
    let (skip_eqp, play_eqp) = db
        .read("explain skip and clock scans", |conn| {
            let skip_plan = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT local_track_id, ended_at, ended_by, client, \
                     listened_ms, duration_ms FROM media_playback_events \
                     WHERE user_id = 'ada' AND ended_at >= 0 AND local_track_id IS NOT NULL \
                     ORDER BY ended_at ASC",
                )?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let play_plan = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT local_track_id, played_at \
                     FROM library_play_history INDEXED BY idx_play_history_user_played_track \
                     WHERE user_id = 'ada' AND played_at >= 0 AND local_track_id IS NOT NULL",
                )?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, DbError>((skip_plan, play_plan))
        })
        .await
        .expect("explain");
    assert!(
        skip_eqp
            .iter()
            .any(|l| l.contains("COVERING INDEX idx_media_playback_events_user_skip")),
        "expected covering skip index: {skip_eqp:?}"
    );
    assert!(
        play_eqp
            .iter()
            .any(|l| l.contains("COVERING INDEX idx_play_history_user_played_track")),
        "expected covering play history index: {play_eqp:?}"
    );

    // -----------------------------------------------------------------------
    // 2. Listening Clock 3-state gate: Collecting -> Steady -> Ready + DST
    // -----------------------------------------------------------------------
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .expect("enable sound analysis");

    let sound = droppedneedle_library::sound::SoundSearch::new(db.clone(), rig.config.live());
    let index = sound.index().expect("index loads").expect("sound index");
    let utc = ServerZone::utc();
    let ada_view = LibraryView::mine(&test_principal(
        "ada",
        Role::User,
        "s1",
        SessionKind::Standard,
    ));
    let bo_view = LibraryView::mine(&test_principal(
        "bo",
        Role::User,
        "s2",
        SessionKind::Standard,
    ));

    // State 1: Collecting (0 plays).
    let collecting = read_clock_for_user(
        &db,
        &ada_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("collecting read");
    assert_eq!(
        collecting.clock.status,
        ClockStatus::Collecting {
            analysed_plays: 0,
            needed_plays: 20,
            active_slots: 0,
            needed_slots: 2,
        }
    );
    assert_eq!(collecting.clock.rested_track_count, 1);

    // State 2: Steady - Bo plays the SAME acoustic cluster (m0..m5) in BOTH Morning (08:00Z)
    // and LateNight (01:00Z) -> >= 2 active slots, but max pairwise dist < 0.025!
    // Base UTC day: 2026-06-14T00:00:00Z = 1_781_395_200_000 ms.
    let base_day_ms: i64 = 1_781_395_200_000;
    db.write(Lane::Foreground, "seed steady plays for bo", move |tx| {
        let mut ins = tx.prepare(
            "INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
             artist_name, played_at) VALUES (?1, 'bo', ?2, 'Song', 'Artist', ?3)",
        )?;
        for i in 0..12i64 {
            let tid = format!("m{}", i % 6);
            ins.execute(rusqlite::params![
                format!("bo-m-{i}"),
                tid,
                base_day_ms + 8 * 3_600_000 + i * 60_000
            ])?;
            ins.execute(rusqlite::params![
                format!("bo-n-{i}"),
                tid,
                base_day_ms + 3_600_000 + i * 60_000
            ])?;
        }
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed bo plays");

    let steady = read_clock_for_user(
        &db,
        &bo_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("steady read");
    assert_eq!(
        steady.clock.status,
        ClockStatus::Steady {
            analysed_plays: 24,
            active_slots: 2,
        }
    );
    assert!(
        steady.clock.slots.iter().all(|s| s.mix.is_none()),
        "steady clock publishes no mixes"
    );

    // State 3: Ready + DST - Ada plays morning acoustic tracks (m0..m9) around 08:00 local
    // and late-night ambient/electronic tracks (n0..n9) around 01:00 local, PLUS two plays
    // at 09:30 UTC on winter (Jan 15, EST = UTC-5 -> 04:30 LateNight) vs summer (Jun 14,
    // EDT = UTC-4 -> 05:30 Morning) to prove DST-aware jiff bucketing!
    // 2026-01-15T09:30:00Z (winter EST = UTC-5 -> 04:30) and 2026-06-14T09:30:00Z (summer EDT = UTC-4 -> 05:30).
    let winter_0930z: i64 = 1_768_469_400_000;
    let summer_0930z: i64 = 1_781_429_400_000;
    db.write(Lane::Foreground, "seed ready plays for ada", move |tx| {
        let mut ins = tx.prepare(
            "INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
             artist_name, played_at) VALUES (?1, 'ada', ?2, 'Song', 'Artist', ?3)",
        )?;
        for i in 0..12usize {
            // 13:00Z = 09:00 EDT (Morning in America/New_York & Afternoon/Morning in UTC)
            // Use 08:00 EDT = 12:00Z and 01:00 EDT = 05:00Z so America/New_York lands cleanly
            // in Morning (hour 8) and LateNight (hour 1).
            ins.execute(rusqlite::params![
                format!("ada-m-{i}"),
                format!("m{}", i % 8),
                base_day_ms + 12 * 3_600_000 + (i as i64) * 60_000
            ])?;
            ins.execute(rusqlite::params![
                format!("ada-n-{i}"),
                format!("n{}", i % 8),
                base_day_ms + 5 * 3_600_000 + (i as i64) * 60_000
            ])?;
        }
        // DST pair at identical 09:30 UTC wall time in winter vs summer:
        ins.execute(rusqlite::params!["ada-dst-win", "n9", winter_0930z])?;
        ins.execute(rusqlite::params!["ada-dst-sum", "m9", summer_0930z])?;
        tx.execute(
            "INSERT INTO user_listening_prefs (user_id, timezone, updated_at) \
             VALUES ('ada', 'America/New_York', 1)",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed ada plays");

    // Verify strictly read-only GET behavior (ZERO commits during read_clock_for_user!).
    let commits_before = *db.commits().borrow();
    let ready = read_clock_for_user(
        &db,
        &ada_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("ready read");
    assert_eq!(
        *db.commits().borrow(),
        commits_before,
        "read_clock_for_user must perform ZERO SQLite writes"
    );
    assert!(
        ready.needs_rebuild,
        "absent stored catalog_time_mixes should signal needs_rebuild=true"
    );
    assert_eq!(ready.clock.timezone, "America/New_York");
    // DST proof: 09:30Z on Jan 15 -> hour 4 (EST), 09:30Z on Jun 14 -> hour 5 (EDT)!
    assert_eq!(ready.clock.hourly_plays[4], 1, "winter 09:30Z -> 04:30 EST");
    assert_eq!(ready.clock.hourly_plays[5], 1, "summer 09:30Z -> 05:30 EDT");
    assert_eq!(ready.clock.hourly_plays[8], 12, "08:00 EDT morning plays");
    assert_eq!(
        ready.clock.hourly_plays[1], 12,
        "01:00 EDT late-night plays"
    );

    match &ready.clock.status {
        ClockStatus::Ready { shift_summary } => {
            let text = shift_summary
                .as_deref()
                .expect("divergent acoustic vs electronic clusters must yield shift_summary");
            assert!(
                !text.contains('\u{2014}') && !text.contains('\u{2013}'),
                "shift_summary must never contain em/en-dashes: {text}"
            );
            assert!(
                text.contains("mornings") && text.contains("late nights"),
                "expected mornings & late nights in shift_summary: {text}"
            );
            assert!(
                text.contains("acoustic") && text.contains("ambient"),
                "expected acoustic & ambient in shift_summary: {text}"
            );
        }
        other => panic!("expected Ready clock for Ada, got {other:?}"),
    }

    // Rested track m0 must NEVER appear in Ada's morning mix.
    let morning_slot = ready
        .clock
        .slots
        .iter()
        .find(|s| s.slot == TimeSlot::Morning)
        .expect("morning slot");
    let morning_mix = morning_slot.mix.as_ref().expect("morning mix");
    assert!(
        !morning_mix.tracks.iter().any(|t| t.local_track_id == "m0"),
        "rested track m0 must be excluded from Morning Mix"
    );
    assert!(
        morning_mix
            .tracks
            .iter()
            .any(|t| t.kind == TimeMixTrackKind::History)
    );
    // S2-5 isolation: Bo's clock is STILL Steady and untouched by Ada's plays.
    let bo_after = read_clock_for_user(
        &db,
        &bo_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("bo read");
    assert!(matches!(bo_after.clock.status, ClockStatus::Steady { .. }));

    // -----------------------------------------------------------------------
    // 3. MIXES_DUE UNION arm + discover.mixes persistence + AppListJobs + live Feedback
    // -----------------------------------------------------------------------
    // Ada has NO catalog_taste_builds row at all, only local library_play_history.
    seen_at(&db, "ada", now_ms).await;
    let due_runner = due(&rig, true);
    due_runner.clock_pass().await;
    assert!(
        queued(&db, MIXES_KIND.name(), "ada"),
        "MIXES_DUE UNION arm must queue discover.mixes for local-only sound user without taste build"
    );

    let deps = discover_deps(&rig, &dir, Providers::closed(), |_| {});
    deps.mixes
        .run_once("ada", |_| Ok(()))
        .await
        .expect("mixes job runs");

    // Verify persisted catalog_time_mixes & catalog_time_mix_tracks (with release_group_mbid!).
    let persisted_slots: HashSet<String> = db
        .read("read persisted time mixes", |conn| {
            let rows = conn
                .prepare("SELECT slot FROM catalog_time_mixes WHERE user_id = 'ada'")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            Ok::<_, DbError>(rows)
        })
        .await
        .expect("persisted slots");
    assert_eq!(
        persisted_slots,
        HashSet::from(["morning".to_owned(), "late_night".to_owned()])
    );
    let rg_populated: i64 = db
        .read("check release_group_mbid persisted", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM catalog_time_mix_tracks k \
                 JOIN catalog_time_mixes x ON x.id = k.mix_id \
                 WHERE x.user_id = 'ada' AND k.release_group_mbid IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .map_err(DbError::from)
        })
        .await
        .expect("rg count");
    assert!(
        rg_populated > 0,
        "catalog_time_mix_tracks must persist release_group_mbid"
    );

    // Subsequent read_clock_for_user uses stored rows -> needs_rebuild = false!
    let fresh = read_clock_for_user(
        &db,
        &ada_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("fresh stored read");
    assert!(
        !fresh.needs_rebuild,
        "fresh stored time mixes need no rebuild"
    );

    // Live Feedback + LibraryView + SkipProfile filtering on read:
    // - Hide album m1 via Feedback::no on release_group_mbid -> m1 drops immediately!
    // - Remove album alb-m2 from Ada's library view -> m2 drops immediately!
    // - Rest track m3 via 2 recent explicit skips -> m3 drops live from stored_fresh mix!
    insert(
        &db,
        format!(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, created_at) \
             VALUES ('ada', 'album', '11111111-0000-4000-8000-000000000001', 'no', 1); \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('ada', 'alb-m2', 'removed', 1); \
             INSERT INTO media_playback_events \
               (id, user_id, local_track_id, track_name, artist_name, source, client, \
                started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted) \
             VALUES \
               ('sk-live-1', 'ada', 'm3', 'Morning 3', 'Morning Artist', 'local', 'web', \
                {}, {}, 15000, 200000, 'skipped', 'library', 0), \
               ('sk-live-2', 'ada', 'm3', 'Morning 3', 'Morning Artist', 'local', 'web', \
                {}, {}, 15000, 200000, 'skipped', 'library', 0);",
            now_ms - 120_000,
            now_ms - 105_000,
            now_ms - 60_000,
            now_ms - 45_000,
        ),
    )
    .await;
    let filtered = read_clock_for_user(
        &db,
        &ada_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("feedback filtered read");
    let morning_filtered = filtered
        .clock
        .slots
        .iter()
        .find(|s| s.slot == TimeSlot::Morning)
        .and_then(|s| s.mix.as_ref())
        .expect("morning mix");
    assert!(
        !morning_filtered
            .tracks
            .iter()
            .any(|t| t.local_track_id == "m1"),
        "Feedback::no on release_group_mbid must live-filter stored time mix on read"
    );
    assert!(
        !morning_filtered
            .tracks
            .iter()
            .any(|t| t.local_track_id == "m2"),
        "LibraryView removal must live-filter stored time mix on read"
    );
    assert!(
        !morning_filtered
            .tracks
            .iter()
            .any(|t| t.local_track_id == "m3"),
        "newly rested skip track m3 must be excluded live when serving stored_fresh clock mix"
    );

    // AppListJobs publishes DiscoverList::TimeMix(Morning) and TimeMix(LateNight) when sound is ON,
    // honoring live Feedback (m1 excluded), and removes them when sound analysis turns OFF!
    deps.app_lists
        .refresh("ada", |_| Ok(()))
        .await
        .expect("app lists refresh on");
    let synced_sources = |db: &droppedneedle_kernel::db::Db| {
        let db = db.clone();
        async move {
            db.read("read discover list sources", |conn| {
                let rows = conn
                    .prepare(
                        "SELECT source_ref FROM catalog_playlists \
                         WHERE user_id = 'ada' AND source_ref LIKE 'discover-list:time-mix:%'",
                    )?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .await
            .expect("sources")
        }
    };
    let on_sources = synced_sources(&db).await;
    assert_eq!(
        on_sources,
        HashSet::from([
            DiscoverList::TimeMix(TimeSlot::Morning).source_ref(),
            DiscoverList::TimeMix(TimeSlot::LateNight).source_ref(),
        ])
    );
    // Verify hidden album track m1 is NOT in the synced Morning Mix app playlist.
    let m1_in_app_list: i64 = db
        .read("check m1 excluded from app list", |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM catalog_playlist_tracks pt \
                 JOIN catalog_playlists p ON p.id = pt.playlist_id \
                 WHERE p.user_id = 'ada' AND p.source_ref = 'discover-list:time-mix:morning' \
                   AND pt.library_file_id = 'm1'",
                [],
                |r| r.get(0),
            )
            .map_err(DbError::from)
        })
        .await
        .expect("m1 check");
    assert_eq!(
        m1_in_app_list, 0,
        "Feedback must filter AppListJobs TimeMix too"
    );

    // Flip sound analysis OFF -> AppListJobs immediately removes TimeMix playlists!
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: false,
            sound_analysis_paused: false,
        })
        .expect("disable sound analysis");
    deps.app_lists
        .refresh("ada", |_| Ok(()))
        .await
        .expect("app lists refresh off");
    assert!(
        synced_sources(&db).await.is_empty(),
        "TimeMix app playlists must be removed when sound analysis is turned OFF"
    );

    // 7. Unassemblable distinct slot must NOT loop `needs_rebuild = true` forever,
    //    and `Due::nudge_mixes_from_read` enforces its 10-minute per-user cooldown.
    rig.config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .expect("re-enable sound analysis");
    // Hide all 10 night albums via Feedback so LateNight cannot assemble >= MIN_MIX_TRACKS
    // while Morning still assembles and persists cleanly.
    db.write(
        Lane::Foreground,
        "hide all night albums for ada",
        move |tx| {
            for i in 0..10usize {
                let rg = format!("22222222-0000-4000-8000-{i:012}");
                tx.execute(
                    "INSERT OR REPLACE INTO catalog_discover_feedback \
                 (user_id, target, target_mbid_lower, kind, created_at) \
                 VALUES ('ada', 'album', ?1, 'no', ?2)",
                    rusqlite::params![rg, now_ms],
                )?;
            }
            Ok::<_, DbError>(())
        },
    )
    .await
    .expect("hide night albums");
    // Rebuild Ada's persisted mixes so SQLite holds ONLY `{Morning}` for today + tz.
    deps.mixes
        .run_once("ada", |_| Ok(()))
        .await
        .expect("rebuild mixes with night hidden");
    let after_hide = read_clock_for_user(
        &db,
        &ada_view,
        ClockSound::Index(Arc::clone(&index)),
        &utc,
        None,
        now_ms,
    )
    .await
    .expect("read clock with unassemblable slot");
    assert!(
        !after_hide.needs_rebuild,
        "unassemblable LateNight slot must NOT set needs_rebuild=true when persisted Morning matches assembled slots"
    );

    // Cooldown check on `Due::nudge_mixes_from_read`: first call enqueues once;
    // immediate second call within 10 minutes is suppressed; after 10 minutes it enqueues again.
    let due_ctrl = due(&rig, true);
    db.write(Lane::Foreground, "clear mixes queue", |tx| {
        tx.execute(
            "DELETE FROM durable_jobs WHERE kind = ?1",
            [MIXES_KIND.name()],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("clear jobs");
    due_ctrl.nudge_mixes_from_read("ada").await;
    assert!(
        queued(&db, MIXES_KIND.name(), "ada"),
        "first read nudge must enqueue discover.mixes"
    );
    db.write(Lane::Foreground, "clear mixes queue 2", |tx| {
        tx.execute(
            "DELETE FROM durable_jobs WHERE kind = ?1",
            [MIXES_KIND.name()],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("clear jobs 2");
    due_ctrl.nudge_mixes_from_read("ada").await;
    assert!(
        !queued(&db, MIXES_KIND.name(), "ada"),
        "second read nudge within 10-minute cooldown must NOT re-enqueue"
    );
    rig.clock().set(now_ms + 11 * 60 * 1_000);
    due_ctrl.nudge_mixes_from_read("ada").await;
    assert!(
        queued(&db, MIXES_KIND.name(), "ada"),
        "read nudge after cooldown expiry must enqueue again"
    );
}
