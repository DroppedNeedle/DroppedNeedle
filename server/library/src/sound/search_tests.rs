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

    // 2. Resident: status_counts reuses resident count WITHOUT bumping last_used.
    let idx = search.index().unwrap().unwrap();
    assert_eq!(idx.len(), 2);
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
    assert!(search.evict_if_idle(loaded_at + IDLE_EVICT + Duration::from_secs(1)));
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
        full_reloads.fetch_add(1, Ordering::Release);
        Ok::<_, DbError>(())
    })
    .unwrap();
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
