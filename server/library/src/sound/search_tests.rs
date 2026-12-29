use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};

use super::*;
use crate::sound::{ANALYSIS_VERSION, EMBEDDING, TAG_COUNT};

fn unit_vec_bytes(dim: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(EMBEDDING * 4);
    for i in 0..EMBEDDING {
        bytes.extend_from_slice(&(if i == dim { 1.0f32 } else { 0.0f32 }).to_le_bytes());
    }
    bytes
}

fn seeded_search(
    name: &str,
) -> (
    droppedneedle_kernel::test_support::ScratchDir,
    Db,
    ConfigStore,
    Arc<AtomicU64>,
    Arc<AtomicU64>,
    SoundSearch,
) {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new(name).unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    let config =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[7u8; 32]).unwrap()).unwrap();
    config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .unwrap();
    let changes = Arc::new(AtomicU64::new(0));
    let full_reloads = Arc::new(AtomicU64::new(0));
    let search = SoundSearch::sharing(
        db.clone(),
        config.live(),
        Arc::clone(&changes),
        Arc::clone(&full_reloads),
        Arc::default(),
    );
    (dir, db, config, changes, full_reloads, search)
}

#[tokio::test]
async fn status_counts_does_not_wake_evicted_index_or_bump_last_used() {
    let (_dir, db, _config, _changes, _full_reloads, search) =
        seeded_search("sound-status-no-wake");
    let vec0 = unit_vec_bytes(0);
    let tags = vec![10u8; TAG_COUNT];
    db.write_blocking(Lane::Foreground, "seed.status", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1),
                      ('al2', 'r1', 'g2', 'Album 2', 'album 2', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES
               ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                'song 1', 'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic'),
               ('tr2', 'al2', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr1', 'Song 2',
                'song 2', 'Album 2', 'album 2', 'flac', 'scan', 2, 'automatic');",
        )?;
        for tid in ["tr1", "tr2"] {
            tx.execute(
                "INSERT INTO library_sound_analyses
                 (local_track_id, analysis_version, stat_revision, model, outcome,
                  vector, tags, analysed_seconds, analysed_at)
                 VALUES (?1, ?2, 'sr1', 'MSD_musicnn', 'analysed', ?3, ?4, 10.0, 1)",
                rusqlite::params![tid, ANALYSIS_VERSION, vec0, tags],
            )?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();

    // 1. Evicted: status_counts returns accurate counts WITHOUT loading SoundIndex.
    assert!(search.loaded.lock().unwrap().is_none());
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.analysed_tracks, 2);
    assert_eq!(counts.albums_mapped, 2);
    assert_eq!(search.loads(), 0);
    assert!(
        search.loaded.lock().unwrap().is_none(),
        "status_counts must not cold-load SoundIndex"
    );

    // 2. Resident: status_counts reuses resident count WITHOUT bumping last_used,
    //    and cold streaming load reclaims Vec-doubling capacity slack.
    let idx = search.index().unwrap().unwrap();
    assert_eq!(idx.len(), 2);
    let (vec_cap, tag_cap, track_cap) = idx.storage_capacities();
    assert_eq!(vec_cap, idx.len() * EMBEDDING);
    assert_eq!(tag_cap, idx.len() * TAG_COUNT);
    assert_eq!(track_cap, idx.len());
    for (pos, track) in idx.tracks().iter().enumerate() {
        assert_eq!(idx.vector_at(pos), idx.track_vector(&track.track_id));
    }
    assert!(idx.vector_at(idx.len()).is_none());
    // Cached 2D map clones share the exact Arc<[MapPoint]> buffer.
    let map_a = search.cached_map_for(&idx);
    let map_b = search.cached_map_for(&idx);
    assert!(Arc::ptr_eq(&map_a.points, &map_b.points));

    let loaded_at = search.loaded.lock().unwrap().as_ref().unwrap().last_used;
    let counts_resident = search.status_counts().await.unwrap();
    assert_eq!(counts_resident.albums_mapped, 2);
    assert_eq!(
        search.loaded.lock().unwrap().as_ref().unwrap().last_used,
        loaded_at,
        "status_counts must not bump last_used"
    );

    // 3. Empty incremental delta (e.g., an undecodable row advancing newest_row)
    // reuses the resident SoundIndex AND preserves the cached 2D map.
    db.write_blocking(Lane::Foreground, "seed.undecodable", |tx| {
        tx.execute(
            "INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
             VALUES
               ('tr3', 'al2', 'r1', 'c.flac', 'c.flac', 'h3', 10, 1, 'sr1', 'Song 3',
                'song 3', 'Album 2', 'album 2', 'flac', 'scan', 3, 'automatic')",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr3', ?1, 'sr1', 'MSD_musicnn', 'undecodable', NULL, NULL, 0.0, 3)",
            rusqlite::params![ANALYSIS_VERSION],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    let idx_after_empty = search.index().unwrap().unwrap();
    assert!(Arc::ptr_eq(&idx, &idx_after_empty));
    let map_after_empty = search.cached_map_for(&idx_after_empty);
    assert!(
        Arc::ptr_eq(&map_a.points, &map_after_empty.points),
        "empty incremental delta must preserve cached 2D map"
    );

    let loaded_at = search.loaded.lock().unwrap().as_ref().unwrap().last_used;
    let remaining = search.evict_if_idle(loaded_at + IDLE_EVICT - Duration::from_secs(5));
    assert_eq!(remaining, Some(Duration::from_secs(5)));
    assert!(
        search
            .evict_if_idle(loaded_at + IDLE_EVICT + Duration::from_secs(1))
            .is_none()
    );
    assert!(search.loaded.lock().unwrap().is_none());
}

#[test]
fn full_reloads_signal_picks_up_in_place_reanalysis_alongside_new_insert() {
    let (_dir, db, _config, changes, full_reloads, search) = seeded_search("sound-full-reload-gen");
    let vec0 = unit_vec_bytes(0);
    let vec1 = unit_vec_bytes(1);
    let vec2 = unit_vec_bytes(2);
    let tags = vec![10u8; TAG_COUNT];

    db.write_blocking(Lane::Foreground, "seed.tr1", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES
               ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                'song 1', 'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic'),
               ('tr2', 'al1', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr1', 'Song 2',
                'song 2', 'Album 1', 'album 1', 'flac', 'scan', 2, 'automatic');",
        )?;
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 1)",
            rusqlite::params![ANALYSIS_VERSION, vec0, tags],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let idx1 = search.index().unwrap().unwrap();
    assert_eq!(idx1.len(), 1);
    assert_eq!(idx1.track_vector("tr1").unwrap()[0], 1.0);

    // Update tr1 in-place (preserving rowid = 1) with new vector AND insert tr2 (rowid = 2).
    {
        let mut guard = crate::sound::FullReloadGuard::new(Arc::clone(&full_reloads));
        db.write_blocking(Lane::Foreground, "inplace.update", |tx| {
            tx.execute(
                "INSERT INTO library_sound_analyses
                 (local_track_id, analysis_version, stat_revision, model, outcome,
                  vector, tags, analysed_seconds, analysed_at)
                 VALUES ('tr1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 2)
                 ON CONFLICT (local_track_id, analysis_version) DO UPDATE SET
                   vector = excluded.vector, analysed_at = excluded.analysed_at",
                rusqlite::params![ANALYSIS_VERSION, vec1, tags],
            )?;
            tx.execute(
                "INSERT INTO library_sound_analyses
                 (local_track_id, analysis_version, stat_revision, model, outcome,
                  vector, tags, analysed_seconds, analysed_at)
                 VALUES ('tr2', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 2)",
                rusqlite::params![ANALYSIS_VERSION, vec2, tags],
            )?;
            guard.arm();
            assert_eq!(full_reloads.load(Ordering::Acquire), 1);
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
    assert_eq!(full_reloads.load(Ordering::Acquire), 2);
    changes.fetch_add(1, Ordering::Release);

    let idx2 = search.index().unwrap().unwrap();
    assert_eq!(idx2.len(), 2);
    assert_eq!(
        idx2.track_vector("tr1").unwrap()[1],
        1.0,
        "in-place updated tr1 vector must be reloaded immediately"
    );
    assert_eq!(idx2.track_vector("tr2").unwrap()[2], 1.0);
}

#[tokio::test]
async fn full_reloads_seqlock_reloads_after_odd_precommit_straddle() {
    let (_dir, db, config, changes, full_reloads, search) =
        seeded_search("sound-full-reload-seqlock");
    let search_odd = SoundSearch::sharing(
        db.clone(),
        config.live(),
        Arc::clone(&changes),
        Arc::clone(&full_reloads),
        Arc::default(),
    );
    let vec0 = unit_vec_bytes(0);
    let vec1 = unit_vec_bytes(1);
    let vec2 = unit_vec_bytes(2);
    let tags = vec![10u8; TAG_COUNT];

    db.write_blocking(Lane::Foreground, "seed.seqlock", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1),
                      ('al2', 'r1', 'g2', 'Album 2', 'album 2', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES
               ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                'song 1', 'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic'),
               ('tr2', 'al2', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr1', 'Song 2',
                'song 2', 'Album 2', 'album 2', 'flac', 'scan', 2, 'automatic');",
        )?;
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 1)",
            rusqlite::params![ANALYSIS_VERSION, vec0, tags],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    // Warm both handles at even full_reloads = 0.
    let idx0 = search.index().unwrap().unwrap();
    assert_eq!(idx0.len(), 1);
    assert_eq!(idx0.track_vector("tr1").unwrap()[0], 1.0);
    let _ = search_odd.index().unwrap().unwrap();

    // Writer arms full_reloads BEFORE commit (0 -> 1, odd).
    let mut guard = crate::sound::FullReloadGuard::new(Arc::clone(&full_reloads));
    guard.arm();
    assert_eq!(full_reloads.load(Ordering::Acquire), 1);

    // Concurrent readers run while full_reloads is odd (pre-commit): both cache
    // the pre-commit index (tr1 = vec0) stamped with odd full_reloads = 1.
    let pre_settled = search.index().unwrap().unwrap();
    assert_eq!(pre_settled.track_vector("tr1").unwrap()[0], 1.0);
    let pre_odd = search_odd.index().unwrap().unwrap();
    assert_eq!(pre_odd.track_vector("tr1").unwrap()[0], 1.0);

    // Commit in-place update on tr1 (vec1, same rowid) + new insert tr2 (vec2).
    db.write_blocking(Lane::Foreground, "seqlock.commit", |tx| {
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 2)
             ON CONFLICT (local_track_id, analysis_version) DO UPDATE SET
               vector = excluded.vector, analysed_at = excluded.analysed_at",
            rusqlite::params![ANALYSIS_VERSION, vec1, tags],
        )?;
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr2', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 2)",
            rusqlite::params![ANALYSIS_VERSION, vec2, tags],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    // Even before full_reloads settles even, an odd stamp refuses incremental
    // extension and reloads both updated tr1 and new tr2.
    let during_odd = search_odd.index().unwrap().unwrap();
    assert_eq!(during_odd.len(), 2);
    assert_eq!(
        during_odd.track_vector("tr1").unwrap()[1],
        1.0,
        "odd full_reloads stamp must refuse incremental extension"
    );
    assert_eq!(during_odd.track_vector("tr2").unwrap()[2], 1.0);

    // Writer drops guard (settling full_reloads 1 -> 2, even) and bumps changes.
    drop(guard);
    assert_eq!(full_reloads.load(Ordering::Acquire), 2);
    changes.fetch_add(1, Ordering::Release);

    // The reader that cached the pre-commit index while full_reloads was odd
    // sees the new even stamp, performs a full reload, and returns BOTH tr1 and tr2.
    let post = search.index().unwrap().unwrap();
    assert_eq!(post.len(), 2);
    assert_eq!(
        post.track_vector("tr1").unwrap()[1],
        1.0,
        "settled even full_reloads must reload in-place updated tr1"
    );
    assert_eq!(post.track_vector("tr2").unwrap()[2], 1.0);
    assert_eq!(search.mark().unwrap().full_reloads, 2);
    assert_eq!(SoundSearch::settle_full_reloads(0, 2), 1);
    assert_eq!(SoundSearch::settle_full_reloads(0, 1), 1);
    assert_eq!(SoundSearch::settle_full_reloads(1, 1), 1);
    assert_eq!(SoundSearch::settle_full_reloads(2, 2), 2);

    // While full_reloads is odd, status_counts must refuse resident reuse even
    // when newest_row and changes match.
    let mut guard2 = crate::sound::FullReloadGuard::new(Arc::clone(&full_reloads));
    guard2.arm(); // 2 -> 3 (odd)
    let _ = search.index().unwrap().unwrap(); // resident at odd 3, albums_mapped = 2
    db.write_blocking(Lane::Foreground, "seqlock.inplace_fail", |tx| {
        tx.execute(
            "UPDATE library_sound_analyses
             SET outcome = 'undecodable', vector = NULL, tags = NULL
             WHERE local_track_id = 'tr2'",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.analysed_tracks, 1);
    assert_eq!(
        counts.albums_mapped, 1,
        "status_counts must not reuse resident cache while full_reloads is odd"
    );
    drop(guard2);
    assert_eq!(full_reloads.load(Ordering::Acquire), 4);
}

#[test]
fn album_curated_mask_uses_hit_share_and_similar_albums_enforces_diversity() {
    let make_row = |tid: &str,
                    aid: &str,
                    arid: &str,
                    total_tracks: i64,
                    angle_deg: f32,
                    tag_boosts: &[(usize, u8)]|
     -> sql::SearchTrack {
        let mut v = vec![0.0f32; EMBEDDING];
        let rad = angle_deg.to_radians();
        v[0] = rad.cos();
        v[1] = rad.sin();
        let mut tags = vec![0u8; TAG_COUNT];
        for &(idx, score) in tag_boosts {
            tags[idx] = score;
        }
        sql::SearchTrack {
            track_id: tid.to_owned(),
            vector: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            tags,
            title: format!("Song {tid}"),
            artist_name: format!("Artist {arid}"),
            artist_id: Some(arid.to_owned()),
            artist_canonical_name: None,
            artist_mbid: None,
            recording_mbid: None,
            album_id: aid.to_owned(),
            album_title: format!("Album {aid}"),
            album_artist_name: format!("Artist {arid}"),
            album_artist_id: arid.to_owned(),
            album_artist_mbid: None,
            release_group_mbid: None,
            is_various_artists: false,
            album_total_tracks: total_tracks,
            art_missing: false,
            album_year: None,
            duration_seconds: Some(200.0),
            disc_number: 1,
            track_number: 1,
        }
    };

    // 1. Hit-share album tags: 4-track album where 1 track (25%) has Guitar=16 (min=8)
    //    and 3 tracks have Guitar=0 -> mean is 4 (< 8), so mean-based tagging missed it,
    //    while hit-share (1 * 4 >= 4) sets CuratedSoundTag::Guitar!
    //    Conversely, a 5-track album with only 1 track carrying Guitar (20%, 1*4 < 5) stays unset.
    let mut rows = vec![
        make_row("g1", "al_hit25", "ar_a", 4, 0.0, &[(32, 16)]),
        make_row("g2", "al_hit25", "ar_a", 4, 0.0, &[]),
        make_row("g3", "al_hit25", "ar_a", 4, 0.0, &[]),
        make_row("g4", "al_hit25", "ar_a", 4, 0.0, &[]),
        make_row("m1", "al_hit20", "ar_b", 5, 1.0, &[(32, 16)]),
        make_row("m2", "al_hit20", "ar_b", 5, 1.0, &[]),
        make_row("m3", "al_hit20", "ar_b", 5, 1.0, &[]),
        make_row("m4", "al_hit20", "ar_b", 5, 1.0, &[]),
        make_row("m5", "al_hit20", "ar_b", 5, 1.0, &[]),
    ];

    // 2. similar_albums diversity: seed album `al_seed` by `ar_seed` (2 tracks at 0 deg).
    //    - 3 more multi-track albums by `ar_seed` (same artist -> cap <= 1!)
    //    - 4 multi-track albums by `ar_other` (other artist -> cap <= 2!)
    //    - 2 single-track albums (`total_tracks = 1`) very close at 0.5 deg -> must rank AFTER multi-track!
    //    - 2 multi-track albums by `ar_c`, `ar_d` at 8..9 deg.
    let add_album =
        |rows: &mut Vec<sql::SearchTrack>, aid: &str, arid: &str, tracks: usize, deg: f32| {
            for t in 0..tracks {
                rows.push(make_row(
                    &format!("{aid}_t{t}"),
                    aid,
                    arid,
                    tracks as i64,
                    deg,
                    &[(32, 20)],
                ));
            }
        };
    add_album(&mut rows, "al_seed", "ar_seed", 2, 0.0);
    add_album(&mut rows, "al_single_1", "ar_s1", 1, 0.5);
    add_album(&mut rows, "al_single_2", "ar_s2", 1, 0.8);
    add_album(&mut rows, "al_same_1", "ar_seed", 2, 1.0);
    add_album(&mut rows, "al_same_2", "ar_seed", 2, 1.5);
    add_album(&mut rows, "al_same_3", "ar_seed", 2, 2.0);
    add_album(&mut rows, "al_oth_1", "ar_other", 2, 2.5);
    add_album(&mut rows, "al_oth_2", "ar_other", 2, 3.0);
    add_album(&mut rows, "al_oth_3", "ar_other", 2, 3.5);
    add_album(&mut rows, "al_oth_4", "ar_other", 2, 4.0);
    add_album(&mut rows, "al_c", "ar_c", 2, 8.0);
    add_album(&mut rows, "al_d", "ar_d", 2, 9.0);

    let idx = SoundIndex::build_for_test(1, rows);
    let hit25 = idx.album_index("al_hit25").unwrap() as usize;
    let hit20 = idx.album_index("al_hit20").unwrap() as usize;
    assert_ne!(
        idx.album_curated_mask(hit25) & CuratedSoundTag::Guitar.bit(),
        0,
        "25% track hit share must set album curated tag even when raw mean is diluted"
    );
    assert_eq!(
        idx.album_curated_mask(hit20) & CuratedSoundTag::Guitar.bit(),
        0,
        "20% track hit share (1/5) must stay below the 25% threshold"
    );

    let hits = idx
        .similar_albums("al_seed", &AlbumAllow::Everything, 6)
        .expect("similar_albums");
    let ids: Vec<&str> = hits.iter().map(|h| h.album_id.as_str()).collect();
    let same_artist_count = hits
        .iter()
        .filter(|h| h.artist_name == "Artist ar_seed")
        .count();
    let other_artist_count = hits
        .iter()
        .filter(|h| h.artist_name == "Artist ar_other")
        .count();
    assert!(
        same_artist_count <= 1,
        "at most 1 same-artist album in similar_albums, got {same_artist_count}: {ids:?}"
    );
    assert!(
        other_artist_count <= 2,
        "at most 2 albums per other artist in similar_albums, got {other_artist_count}: {ids:?}"
    );
    assert!(
        !ids.contains(&"al_single_1") && !ids.contains(&"al_single_2"),
        "multi-track albums must be preferred ahead of 1-track singles when enough exist: {ids:?}"
    );
}

#[tokio::test]
async fn serving_version_and_analysed_counts_cover_version_matrix() {
    let (_dir, db, _config, _changes, _full_reloads, search) =
        seeded_search("sound-serving-version-matrix");
    let vec0 = unit_vec_bytes(0);
    let tags = vec![10u8; TAG_COUNT];

    db.write_blocking(Lane::Foreground, "seed.tracks", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES
               ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                'song 1', 'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic'),
               ('tr2', 'al1', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr1', 'Song 2',
                'song 2', 'Album 1', 'album 1', 'flac', 'scan', 2, 'automatic'),
               ('tr3', 'al1', 'r1', 'c.flac', 'c.flac', 'h3', 10, 1, 'sr1', 'Song 3',
                'song 3', 'Album 1', 'album 1', 'flac', 'scan', 3, 'automatic');",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let serving = || {
        db.read_blocking("test.serving_version", |conn| {
            crate::sound::serving_version_on(conn).map_err(DbError::from)
        })
        .unwrap()
    };

    // 0 rows -> ANALYSIS_VERSION, zero counts.
    assert_eq!(serving(), ANALYSIS_VERSION);
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.serving_version, ANALYSIS_VERSION);
    assert_eq!(counts.analysed_tracks, 0);
    assert_eq!(counts.failed_tracks, 0);

    // Only current version v -> serves v (2 analysed, 1 failed).
    let insert_row = |tid: &str, ver: i64, outcome: &str| {
        let vec_in = if outcome == "analysed" {
            Some(vec0.clone())
        } else {
            None
        };
        let tags_in = if outcome == "analysed" {
            Some(tags.clone())
        } else {
            None
        };
        let tid = tid.to_owned();
        let outcome = outcome.to_owned();
        db.write_blocking(Lane::Foreground, "seed.analysis", move |tx| {
            tx.execute(
                "INSERT INTO library_sound_analyses
                 (local_track_id, analysis_version, stat_revision, model, outcome,
                  vector, tags, analysed_seconds, analysed_at)
                 VALUES (?1, ?2, 'sr1', 'MSD_musicnn', ?3, ?4, ?5, 10.0, 1)",
                rusqlite::params![tid, ver, outcome, vec_in, tags_in],
            )?;
            Ok::<_, DbError>(())
        })
        .unwrap();
    };

    insert_row("tr1", ANALYSIS_VERSION, "analysed");
    insert_row("tr2", ANALYSIS_VERSION, "analysed");
    insert_row("tr3", ANALYSIS_VERSION, "too_short");
    assert_eq!(serving(), ANALYSIS_VERSION);
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.serving_version, ANALYSIS_VERSION);
    assert_eq!(counts.analysed_tracks, 2);
    assert_eq!(counts.failed_tracks, 1);

    // Older + current (v - 1 and v) -> serves v - 1 with its own analysed/failed counts.
    insert_row("tr1", ANALYSIS_VERSION - 1, "analysed");
    insert_row("tr2", ANALYSIS_VERSION - 1, "undecodable");
    insert_row("tr3", ANALYSIS_VERSION - 1, "too_short");
    assert_eq!(serving(), ANALYSIS_VERSION - 1);
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.serving_version, ANALYSIS_VERSION - 1);
    assert_eq!(counts.analysed_tracks, 1);
    assert_eq!(counts.failed_tracks, 2);

    // 3 versions (v - 1, v, v + 1) -> prefers highest other version (v + 1).
    insert_row("tr1", ANALYSIS_VERSION + 1, "analysed");
    insert_row("tr2", ANALYSIS_VERSION + 1, "analysed");
    insert_row("tr3", ANALYSIS_VERSION + 1, "analysed");
    assert_eq!(serving(), ANALYSIS_VERSION + 1);
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.serving_version, ANALYSIS_VERSION + 1);
    assert_eq!(counts.analysed_tracks, 3);
    assert_eq!(counts.failed_tracks, 0);

    // Newer + current only (v and v + 1) -> still serves v + 1.
    db.write_blocking(Lane::Foreground, "drop.older", |tx| {
        tx.execute(
            "DELETE FROM library_sound_analyses WHERE analysis_version = ?1",
            [ANALYSIS_VERSION - 1],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(serving(), ANALYSIS_VERSION + 1);
    let counts = search.status_counts().await.unwrap();
    assert_eq!(counts.serving_version, ANALYSIS_VERSION + 1);
    assert_eq!(counts.analysed_tracks, 3);
    assert_eq!(counts.failed_tracks, 0);
}

#[test]
fn zero_delta_refresh_preserves_index_without_eviction() {
    let (_dir, db, _config, changes, full_reloads, search) =
        seeded_search("sound-zero-delta-refresh");
    let vec0 = unit_vec_bytes(0);
    let tags = vec![10u8; TAG_COUNT];
    db.write_blocking(Lane::Foreground, "seed.zero_delta", move |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                'song 1', 'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic');",
        )?;
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?2, ?3, 10.0, 1)",
            rusqlite::params![ANALYSIS_VERSION, vec0, tags],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let first = search.index().unwrap().expect("initial index");
    assert_eq!(search.loads(), 1);
    assert_eq!(full_reloads.load(Ordering::Relaxed), 0);

    // Simulate a benign `changes` bump with zero new analysed rows (e.g. concurrent
    // write or mark/changes interleaving): zero-delta refresh must update `entry.mark`
    // in place without triggering a full reload.
    changes.fetch_add(1, Ordering::Relaxed);
    let second = search.index().unwrap().expect("refreshed index");
    assert!(
        Arc::ptr_eq(&first, &second),
        "zero-delta refresh must preserve the resident Arc<SoundIndex> without reload"
    );
    assert_eq!(search.loads(), 1);
    assert_eq!(full_reloads.load(Ordering::Relaxed), 0);
}

fn synth_search_track(
    tid: &str,
    aid: &str,
    arid: &str,
    title: &str,
    total_tracks: i64,
    vector: Vec<u8>,
) -> sql::SearchTrack {
    sql::SearchTrack {
        track_id: tid.to_owned(),
        vector,
        tags: vec![0u8; TAG_COUNT],
        title: title.to_owned(),
        artist_name: format!("Artist {arid}"),
        artist_id: Some(arid.to_owned()),
        artist_canonical_name: None,
        artist_mbid: None,
        recording_mbid: None,
        album_id: aid.to_owned(),
        album_title: format!("Album {aid}"),
        album_artist_name: format!("Artist {arid}"),
        album_artist_id: arid.to_owned(),
        album_artist_mbid: None,
        release_group_mbid: None,
        is_various_artists: false,
        album_total_tracks: total_tracks,
        art_missing: false,
        album_year: Some(2020),
        duration_seconds: Some(200.0),
        disc_number: 1,
        track_number: 1,
    }
}

#[test]
fn slabbed_vectors_share_full_slabs_across_contended_append() {
    let make_row = |i: usize| {
        let mut vec = vec![0.0f32; EMBEDDING];
        vec[i % EMBEDDING] = 1.0;
        let bytes: Vec<u8> = vec.iter().flat_map(|v| v.to_le_bytes()).collect();
        synth_search_track(
            &format!("tr-{i}"),
            &format!("al-{}", i / 10),
            &format!("ar-{}", i / 20),
            &format!("Song {i}"),
            10,
            bytes,
        )
    };
    let rows: Vec<_> = (0..2_050).map(make_row).collect();
    let base = SoundIndex::build_for_test(1, rows);
    assert_eq!(base.full_slab_count(), 1);

    let mut extended = base.clone();
    extended.append_rows_for_test((2_050..2_055).map(make_row).collect());
    assert_eq!(extended.len(), 2_055);
    assert!(
        extended.shares_vector_slab_with(&base, 0),
        "contended incremental append must share full Arc<[f32]> vector slabs without copying"
    );
}

#[test]
fn dot200_matches_scalar_and_csls_demotes_anisotropic_hub() {
    let a: Vec<f32> = (0..EMBEDDING).map(|i| ((i as f32) * 0.17).sin()).collect();
    let b: Vec<f32> = (0..EMBEDDING).map(|i| ((i as f32) * 0.31).cos()).collect();
    let scalar: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let fast = crate::sound::vectors::dot200(&a, &b);
    assert!(
        (scalar - fast).abs() < 1e-4,
        "8-accumulator dot200 must match scalar sum: scalar={scalar}, fast={fast}"
    );

    let norm_bytes = |raw: &[f32]| -> Vec<u8> {
        let mut v = vec![0.0f32; EMBEDDING];
        for (dst, &src) in v.iter_mut().zip(raw.iter()) {
            *dst = src;
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in &mut v {
            *x /= n;
        }
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    };
    let mut rows = Vec::new();
    for cluster in 0..6usize {
        for t in 0..3usize {
            let mut v = vec![0.0f32; 16];
            v[0] = 0.85;
            v[1 + cluster] = 0.52 + 0.01 * (t as f32);
            rows.push(synth_search_track(
                &format!("c{cluster}_t{t}"),
                &format!("al_{cluster}"),
                &format!("ar_{cluster}"),
                &format!("Track {cluster}-{t}"),
                3,
                norm_bytes(&v),
            ));
        }
    }
    let mut hub_v = vec![0.0f32; 16];
    hub_v[0] = 0.96;
    hub_v[1] = 0.28;
    rows.push(synth_search_track(
        "hub_track",
        "al_hub",
        "ar_hub",
        "Hub Song",
        1,
        norm_bytes(&hub_v),
    ));
    let mut peer_v = vec![0.0f32; 16];
    peer_v[0] = 0.64;
    peer_v[1] = 0.77;
    rows.push(synth_search_track(
        "peer_c0",
        "al_peer",
        "ar_peer",
        "Peer Song",
        2,
        norm_bytes(&peer_v),
    ));

    let idx = SoundIndex::build_for_test(1, rows);
    assert!(idx.csls_active(), "anisotropic cone must activate CSLS");
    // Raw cosine puts `hub_track` (~0.035) closer than `peer_c0` (~0.052),
    // proving CSLS specifically rescues the cluster peer over the cone hub.
    assert!(
        idx.distance("c0_t0", "hub_track").unwrap() < idx.distance("c0_t0", "peer_c0").unwrap(),
        "fixture requires raw cosine distance of hub < peer"
    );
    let hub_pos = idx
        .tracks()
        .iter()
        .position(|t| &*t.track_id == "hub_track")
        .unwrap();
    let peer_pos = idx
        .tracks()
        .iter()
        .position(|t| &*t.track_id == "peer_c0")
        .unwrap();
    assert!(
        idx.track_hub_density(hub_pos) > idx.track_hub_density(peer_pos),
        "central hub must carry higher local hubness density than cluster-specific peer"
    );
    let hits = idx
        .similar_in("c0_t0", &AlbumAllow::Everything, 5, &|t| {
            t.album_idx == idx.album_index("al_0").unwrap()
        })
        .expect("similar_in");
    assert_eq!(
        hits.first().map(|h| h.track_id.as_str()),
        Some("peer_c0"),
        "CSLS must rank true cluster peer ahead of central cone hub: {hits:?}"
    );
}

#[test]
fn listed_deduplicates_non_adjacent_near_copies() {
    let make = |id: &str, ar: &str, deg: f32| {
        let mut vec = vec![0.0f32; EMBEDDING];
        let rad = deg.to_radians();
        vec[0] = rad.cos();
        vec[1] = rad.sin();
        let bytes: Vec<u8> = vec.iter().flat_map(|v| v.to_le_bytes()).collect();
        synth_search_track(
            id,
            &format!("al_{id}"),
            ar,
            &format!("Title {id}"),
            2,
            bytes,
        )
    };
    let idx = SoundIndex::build_for_test(
        1,
        vec![
            make("seed", "ar_seed", 0.0),
            make("a1", "ar_a", 10.0),
            make("b1", "ar_b", 12.0),
            make("a2_copy", "ar_a", 10.2),
        ],
    );
    let hits = idx.similar("seed", 5, &|_| false).expect("similar");
    let ids: Vec<&str> = hits.iter().map(|h| h.track_id.as_str()).collect();
    assert!(
        ids.contains(&"a1") && !ids.contains(&"a2_copy"),
        "listed() must suppress non-adjacent near-copies of already-kept tracks: {ids:?}"
    );
}

#[test]
fn album_track_offsets_large_album_uses_covariance_and_csls_is_bounds_safe() {
    let mut rows = Vec::with_capacity(240);
    for i in 0..240usize {
        let mut vec = vec![0.0f32; EMBEDDING];
        let a = (i as f32) * 0.025;
        vec[0] = a.cos();
        vec[1] = a.sin();
        vec[2] = ((i % 13) as f32 - 6.0) * 0.04;
        let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        for v in &mut vec {
            *v /= norm;
        }
        let bytes: Vec<u8> = vec.iter().flat_map(|v| v.to_le_bytes()).collect();
        rows.push(synth_search_track(
            &format!("big_t{i:03}"),
            "al_big_boxset",
            "ar_big",
            &format!("Track {i}"),
            240,
            bytes,
        ));
    }
    let idx = SoundIndex::build_for_test(1, rows);
    assert_eq!(idx.track_index("big_t000"), Some(0));
    assert_eq!(idx.track_index("missing"), None);
    assert_eq!(idx.csls_track_rank_distance(9999, 0), 1.0);
    assert_eq!(
        idx.csls_query_rank_distance(&vec![0.0; EMBEDDING], 0.0, 1.0, 9999),
        (1.0, 1.0)
    );
    assert_eq!(
        idx.csls_query_rank_distance(&[0.0; 4], 0.0, 1.0, 0),
        (1.0, 1.0)
    );

    let album_idx = idx.album_index("al_big_boxset").expect("big album");
    let offsets = crate::sound::album_track_offsets(&idx, album_idx);
    assert_eq!(offsets.len(), 240);
    let mut max_abs_x = 0.0f32;
    let mut max_abs_y = 0.0f32;
    for (_, dx, dy) in &offsets {
        assert!(dx.is_finite() && dy.is_finite());
        assert!((-1.0..=1.0).contains(dx) && (-1.0..=1.0).contains(dy));
        max_abs_x = max_abs_x.max(dx.abs());
        max_abs_y = max_abs_y.max(dy.abs());
    }
    assert!(
        max_abs_x > 0.2 && max_abs_y > 0.2,
        "covariance 2D PCA must preserve spread across both axes: max_x={max_abs_x}, max_y={max_abs_y}"
    );
}
