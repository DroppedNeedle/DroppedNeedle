use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::params;

use super::*;
use crate::sound::{ANALYSIS_VERSION, EMBEDDING, SoundOutcome, TAGS, carry_forward_stat};

fn seeded_db() -> (droppedneedle_kernel::test_support::ScratchDir, Db) {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("sound-tags-backfill").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.seed_sound_tags", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums
                 (id, root_id, grouping_key, title, title_folded, album_artist_id,
                  grouping_source, created_at, updated_at)
                 VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
                 (id, local_album_id, root_id, file_path, relative_path, path_hash,
                  file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                  album_title, album_title_folded, file_format, ingest_source, imported_at,
                  membership_source)
                 VALUES
                 ('t1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song 1',
                  'song 1', 'Album', 'album', 'flac', 'scan', 1, 'automatic'),
                 ('t2', 'al1', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr2', 'Song 2',
                  'song 2', 'Album', 'album', 'flac', 'scan', 1, 'automatic');",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    (dir, db)
}

#[test]
fn backfill_and_carry_forward_keep_stat_revision_parity() {
    // 1. Assert exact 50-tag index alignment against `sound::TAGS`.
    assert_eq!(TAGS[4], "electronic");
    assert_eq!(TAGS[18], "electronica");
    assert_eq!(TAGS[41], "electro");
    assert_eq!(TAGS[5], "female vocalists");
    assert_eq!(TAGS[31], "female vocalist");
    assert_eq!(TAGS[29], "acoustic");
    assert_eq!(TAGS[13], "male vocalists");
    assert_eq!(TAGS[6], "dance");
    assert_eq!(TAGS[32], "guitar");
    assert_eq!(TAGS[23], "instrumental");
    assert_eq!(TAGS[12], "chillout");
    assert_eq!(TAGS[22], "chill");
    assert_eq!(TAGS[28], "ambient");
    assert_eq!(TAGS[17], "Mellow");
    assert_eq!(TAGS[30], "experimental");
    assert_eq!(TAGS[35], "party");
    assert_eq!(TAGS[47], "sad");
    assert_eq!(TAGS[49], "happy");
    // Verify MapLabelTag style indices as well.
    assert_eq!(TAGS[0], "rock");
    assert_eq!(TAGS[1], "pop");
    assert_eq!(TAGS[2], "alternative");
    assert_eq!(TAGS[3], "indie");
    assert_eq!(TAGS[9], "jazz");
    assert_eq!(TAGS[11], "metal");
    assert_eq!(TAGS[20], "folk");
    assert_eq!(TAGS[24], "punk");
    assert_eq!(TAGS[26], "blues");
    assert_eq!(TAGS[33], "Hip-Hop");
    assert_eq!(TAGS[36], "country");

    // 2. Two-gate calibration + relative-lift top-4 cap (v3 probability-floor thresholds).
    assert_eq!(CURATED_TAG_VERSION, 3);
    let mut raw = [0u8; TAG_COUNT];
    raw[4] = 232; // electronic: lift = 232/58 = 4.0 (best; relative floor = 1.8)
    raw[6] = 78; // dance: lift = 78/26 = 3.0 (>= 1.8)
    raw[28] = 56; // ambient: lift = 56/22 = 2.545 (>= 1.8)
    raw[22] = 44; // chill: lift = 44/22 = 2.0 (>= 1.8)
    raw[30] = 20; // experimental: lift = 20/18 = 1.111 (< 1.8 and < strong 30 -> dropped!)
    raw[47] = 39; // sad: strong_score = 24 -> lift = 39/14 = 2.785 (enters top 4, pushes chill out)
    let tags = curated_for_raw(&raw);
    assert_eq!(tags.len(), 4, "capped at top 4: {tags:?}");
    let slugs: Vec<CuratedSoundTag> = tags.iter().map(|(t, _)| *t).collect();
    assert!(slugs.contains(&CuratedSoundTag::Electronic), "{tags:?}");
    assert!(slugs.contains(&CuratedSoundTag::Dance), "{tags:?}");
    assert!(slugs.contains(&CuratedSoundTag::Sad), "{tags:?}");
    assert!(slugs.contains(&CuratedSoundTag::Ambient), "{tags:?}");
    assert!(!slugs.contains(&CuratedSoundTag::Experimental), "{tags:?}");

    // 2b. Low-prior noise (Happy=6, Party=5, Sad=6 -> ~2.3%) must NEVER pass
    //     or outrank strong Electronic=150.
    let mut noise_raw = [0u8; TAG_COUNT];
    noise_raw[4] = 150; // electronic
    noise_raw[49] = 6; // happy noise
    noise_raw[35] = 5; // party noise
    noise_raw[47] = 6; // sad noise
    let noise_tags: Vec<CuratedSoundTag> = curated_for_raw(&noise_raw)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert_eq!(noise_tags, vec![CuratedSoundTag::Electronic]);

    // 3. Conflict guard: instrumental >= INSTRUMENTAL_SUPPRESS_SCORE (34) suppresses
    //    sub-strong vocals, and single vocal gender unless both clear strong_score.
    let mut inst_raw = [0u8; TAG_COUNT];
    inst_raw[23] = INSTRUMENTAL_SUPPRESS_SCORE; // instrumental == 34
    inst_raw[5] = 70; // female_vocals >= min(56), < strong(82) -> suppressed
    inst_raw[13] = 28; // male_vocals == strong(28) -> survives!
    let inst_tags: Vec<CuratedSoundTag> = curated_for_raw(&inst_raw)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert!(inst_tags.contains(&CuratedSoundTag::Instrumental));
    assert!(!inst_tags.contains(&CuratedSoundTag::FemaleVocals));
    assert!(inst_tags.contains(&CuratedSoundTag::MaleVocals));

    let mut duet_raw = [0u8; TAG_COUNT];
    duet_raw[5] = 60; // female lift = 60/56 = 1.071 (< strong 82)
    duet_raw[13] = 20; // male lift = 20/16 = 1.250 (< strong 28) -> wins single gender
    let single_gender: Vec<CuratedSoundTag> = curated_for_raw(&duet_raw)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert!(!single_gender.contains(&CuratedSoundTag::FemaleVocals));
    assert!(single_gender.contains(&CuratedSoundTag::MaleVocals));

    duet_raw[5] = 85; // both >= strong (82, 28) -> both survive
    duet_raw[13] = 30;
    let both_genders: Vec<CuratedSoundTag> = curated_for_raw(&duet_raw)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert!(both_genders.contains(&CuratedSoundTag::FemaleVocals));
    assert!(both_genders.contains(&CuratedSoundTag::MaleVocals));

    // 4. Backfill across BOTH serving version (v1) and new version (v2),
    //    plus keep_held 0-row vs 1-row guard, carry_forward_stat, and DROP_OLD_VERSIONS.
    let (_dir, db) = seeded_db();
    let vec_bytes = vec![0u8; EMBEDDING * 4];
    let mut t1_tags = vec![0u8; TAG_COUNT];
    t1_tags[17] = 60; // mellow
    t1_tags[29] = 80; // acoustic
    let mut t2_tags = vec![0u8; TAG_COUNT];
    t2_tags[4] = 95; // electronic

    let old_ver = ANALYSIS_VERSION;
    let new_ver = ANALYSIS_VERSION + 1;

    db.write_blocking(Lane::Foreground, "test.plant_sound_versions", |tx| {
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at, tags_indexed_version)
             VALUES
             ('t1', ?1, 'sr1', 'MSD_musicnn', 'analysed', ?3, ?4, 100.0, 10, 0),
             ('t2', ?1, 'sr2', 'MSD_musicnn', 'analysed', ?3, ?5, 100.0, 10, 1),
             ('t1', ?2, 'sr1', 'MSD_musicnn', 'analysed', ?3, ?4, 100.0, 20, 1)",
            params![old_ver, new_ver, vec_bytes, t1_tags, t2_tags],
        )?;
        assert_eq!(backfill_batch(tx, old_ver, 500)?, 2);
        assert_eq!(backfill_batch(tx, new_ver, 500)?, 1);
        // Idempotent second call reads 0 rows.
        assert_eq!(backfill_batch(tx, old_ver, 500)?, 0);
        assert_eq!(backfill_batch(tx, new_ver, 500)?, 0);
        Ok::<_, DbError>(())
    })
    .unwrap();

    let tag_rows = |ver: i64| -> Vec<(String, String, String)> {
        db.read_blocking("test.read_tags", |conn| {
            let rows = conn
                .prepare(
                    "SELECT local_track_id, tag_slug, stat_revision FROM library_track_sound_tags \
                     WHERE analysis_version = ?1 ORDER BY local_track_id, tag_slug",
                )?
                .query_map([ver], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>(rows)
        })
        .unwrap()
    };

    assert_eq!(
        tag_rows(old_ver),
        vec![
            ("t1".into(), "acoustic".into(), "sr1".into()),
            ("t1".into(), "mellow".into(), "sr1".into()),
            ("t2".into(), "electronic".into(), "sr2".into()),
        ]
    );
    assert_eq!(
        tag_rows(new_ver),
        vec![
            ("t1".into(), "acoustic".into(), "sr1".into()),
            ("t1".into(), "mellow".into(), "sr1".into()),
        ]
    );

    // 5. carry_forward_stat updates BOTH library_sound_analyses AND library_track_sound_tags.
    db.write_blocking(Lane::Foreground, "test.carry_forward", |tx| {
        tx.execute(
            "UPDATE local_tracks SET stat_revision = 'sr1_moved' WHERE id = 't1'",
            [],
        )?;
        let moved = carry_forward_stat(tx, "t1", "sr1", "sr1_moved")?;
        assert_eq!(moved, 2, "both v1 and v2 analysis rows carried forward");
        Ok::<_, DbError>(())
    })
    .unwrap();

    let t1_tag_revs: Vec<String> = db
        .read_blocking("test.read_tag_revs", |conn| {
            let rows = conn
                .prepare(
                    "SELECT DISTINCT stat_revision FROM library_track_sound_tags \
                     WHERE local_track_id = 't1'",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>(rows)
        })
        .unwrap();
    assert_eq!(t1_tag_revs, vec!["sr1_moved".to_owned()]);

    // 6. keep_held 0-row vs 1-row guard + DROP_OLD_VERSIONS guard.
    db.write_blocking(Lane::Foreground, "test.keep_and_drop", |tx| {
        // Stale KEEP (stat_revision mismatch -> 0 rows) must NOT wipe existing tags.
        let stale_changed = tx
            .prepare_cached(sql::KEEP.text())?
            .query_map(
                params![
                    "t1",
                    "stale_rev",
                    old_ver,
                    "MSD_musicnn",
                    SoundOutcome::Undecodable,
                    Option::<Vec<u8>>::None,
                    Option::<Vec<u8>>::None,
                    0.0f64,
                    99i64,
                    CURATED_TAG_VERSION,
                ],
                |r| r.get::<_, i64>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .len();
        assert_eq!(stale_changed, 0);
        if stale_changed > 0 {
            write_track_tags(tx, "t1", old_ver, "stale_rev", None)?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(
        tag_rows(old_ver).len(),
        3,
        "stale 0-row KEEP must leave existing tags intact"
    );

    db.write_blocking(Lane::Foreground, "test.keep_undecodable", |tx| {
        let fresh_changed = tx
            .prepare_cached(sql::KEEP.text())?
            .query_map(
                params![
                    "t1",
                    "sr1_moved",
                    old_ver,
                    "MSD_musicnn",
                    SoundOutcome::Undecodable,
                    Option::<Vec<u8>>::None,
                    Option::<Vec<u8>>::None,
                    0.0f64,
                    100i64,
                    CURATED_TAG_VERSION,
                ],
                |r| r.get::<_, i64>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .len();
        assert_eq!(fresh_changed, 1);
        if fresh_changed > 0 {
            write_track_tags(tx, "t1", old_ver, "sr1_moved", None)?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(
        tag_rows(old_ver),
        vec![("t2".into(), "electronic".into(), "sr2".into())]
    );

    // 7. HAS_UNCOVERED_INDEXED guard: while t2 lacks new_ver, old rows and tags stay.
    db.read_blocking("test.uncovered_incomplete", |conn| {
        let roots = "[\"r1\"]";
        let uncovered: bool = conn
            .prepare_cached(sql::HAS_UNCOVERED_INDEXED.text())?
            .query_row(params![new_ver, roots], |row| row.get(0))?;
        assert!(uncovered);
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(tag_rows(old_ver).len(), 1);

    // Once t2 is covered at new_ver, HAS_UNCOVERED_INDEXED is false and chunked drains clear old rows & tags.
    db.write_blocking(Lane::Foreground, "test.drop_complete", |tx| {
        let roots = "[\"r1\"]";
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at, tags_indexed_version)
             VALUES ('t2', ?1, 'sr2', 'MSD_musicnn', 'analysed', ?2, ?3, 100.0, 30, 0)",
            params![new_ver, vec_bytes, t2_tags],
        )?;
        assert_eq!(backfill_batch(tx, new_ver, 500)?, 1);
        let uncovered: bool = tx
            .prepare_cached(sql::HAS_UNCOVERED_INDEXED.text())?
            .query_row(params![new_ver, roots], |row| row.get(0))?;
        assert!(!uncovered);
        let dropped_analyses = tx
            .prepare_cached(sql::DROP_OLD_ANALYSES_CHUNK.text())?
            .execute(params![old_ver])?;
        assert!(dropped_analyses > 0);
        let old_tag_ver: i64 = tx
            .prepare_cached(sql::OLD_TAG_VERSION.text())?
            .query_row(params![new_ver], |row| row.get(0))?;
        assert_eq!(old_tag_ver, old_ver);
        tx.prepare_cached(sql::DROP_OLD_TAG_VERSIONS_CHUNK.text())?
            .execute(params![old_tag_ver])?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert!(tag_rows(old_ver).is_empty(), "old version tags dropped");
    assert_eq!(tag_rows(new_ver).len(), 3, "new version tags preserved");
}

#[test]
fn map_label_scores_match_curated_v2_thresholds_and_exclude_vocal_gender() {
    let pairs = [
        (MapLabelTag::Mellow, CuratedSoundTag::Mellow),
        (MapLabelTag::Chill, CuratedSoundTag::Chill),
        (MapLabelTag::Ambient, CuratedSoundTag::Ambient),
        (MapLabelTag::Sad, CuratedSoundTag::Sad),
        (MapLabelTag::Happy, CuratedSoundTag::Happy),
        (MapLabelTag::Party, CuratedSoundTag::Party),
        (MapLabelTag::Dance, CuratedSoundTag::Dance),
        (MapLabelTag::Experimental, CuratedSoundTag::Experimental),
        (MapLabelTag::Acoustic, CuratedSoundTag::Acoustic),
        (MapLabelTag::Instrumental, CuratedSoundTag::Instrumental),
        (MapLabelTag::Guitar, CuratedSoundTag::Guitar),
        (MapLabelTag::Electronic, CuratedSoundTag::Electronic),
        (MapLabelTag::FemaleVocals, CuratedSoundTag::FemaleVocals),
        (MapLabelTag::MaleVocals, CuratedSoundTag::MaleVocals),
    ];
    for (map_tag, curated_tag) in pairs {
        assert_eq!(
            map_tag.min_label_score(),
            f32::from(curated_tag.thresholds().0),
            "MapLabelTag::{map_tag:?} must derive min_label_score from CuratedSoundTag::{curated_tag:?}"
        );
    }

    // Vocal-gender tags must never win `primary_for_raw` over style/mood/texture tags.
    let mut raw = [0u8; TAG_COUNT];
    raw[5] = 250; // female vocalists
    raw[13] = 250; // male vocalists
    assert_eq!(
        MapLabelTag::primary_for_raw(&raw),
        255,
        "vocal-gender-only scores must not become a map primary color"
    );
    raw[29] = 40; // acoustic (lift = 40 / 17 = 2.35)
    assert_eq!(
        MapLabelTag::primary_for_raw(&raw),
        MapLabelTag::Acoustic.index(),
        "music style/texture must win primary_for_raw despite 250 vocal-gender scores"
    );
}
