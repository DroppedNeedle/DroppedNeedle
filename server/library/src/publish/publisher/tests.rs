use std::collections::BTreeMap;
use std::path::Path;

use crate::publish::journal::MgmtState;

use super::*;

fn track_commit(track_id: &str, rel_path: &str, file_path: String) -> TrackCommit {
    TrackCommit {
        track_id: track_id.to_owned(),
        root_id: "music".to_owned(),
        rel_path: rel_path.to_owned(),
        file_path,
        fingerprint: "new-sha".to_owned(),
        source: Some(("music".to_owned(), rel_path.to_owned())),
        source_sha256: Some("old-sha".to_owned()),
        mgmt_state: MgmtState::Managed,
        adopt: None,
        replaces: None,
        indexed: None,
        placed_stat: None,
        placed_file_stat: None,
        sync_stat: false,
        source_fresh: true,
        refreshed_meta: None,
        sealed: None,
        identity: None,
    }
}

#[test]
fn recovery_tag_read_failure_clears_sync_stat_across_sibling_tracks() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let good = manifest_dir.join("../tests/fixtures/library/management_full.flac");
    let unreadable = manifest_dir.join("Cargo.toml");
    let mut tracks = vec![
        track_commit(
            "track-1",
            "Artist/Album/01.flac",
            good.to_string_lossy().into_owned(),
        ),
        track_commit(
            "track-2",
            "Artist/Album/02.flac",
            unreadable.to_string_lossy().into_owned(),
        ),
    ];

    read_non_adopted_before_commit(&mut tracks, true, &BTreeMap::new());

    assert!(tracks[0].refreshed_meta.is_some());
    assert!(tracks[1].refreshed_meta.is_none());
    for track in &tracks {
        assert!(
            !track.sync_stat,
            "track {} must not sync stat when a sibling tag read failed",
            track.track_id
        );
        assert!(
            track.placed_stat.is_none(),
            "track {} must clear placed_stat when a sibling tag read failed",
            track.track_id
        );
    }
}

#[test]
fn commit_bundle_1000_tracks_fits_budget_and_sorts_journal_ids() {
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::db::{BACKGROUND_HARD_BUDGET, Db, DbError, Lane};

    let bundle_id = "bundle-1000";
    let journal_ids: Vec<String> = (0..crate::publish::MAX_PLAN_SUBJECTS)
        .map(|ordinal| prepare::audio_journal_id(bundle_id, ordinal))
        .collect();
    assert_eq!(journal_ids.len(), 1000);
    assert_eq!(journal_ids[0], "bundle-1000-000-audio");
    assert_eq!(journal_ids[999], "bundle-1000-999-audio");
    assert!(
        journal_ids.windows(2).all(|pair| pair[0] < pair[1]),
        "audio_journal_id must sort lexically for 000..999"
    );

    let dir = droppedneedle_kernel::test_support::ScratchDir::new("commit-1000-tracks").unwrap();
    let db_path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&db_path).unwrap();
    let db = Db::open_for_tests(&db_path).unwrap();

    let count = crate::publish::MAX_PLAN_SUBJECTS;
    let mut tracks = Vec::with_capacity(count);
    let mut seals = Vec::with_capacity(count);
    for ordinal in 0..count {
        let track_id = format!("t{ordinal:03}");
        let src_rel = format!("Artist/Album/{ordinal:03}.flac");
        let dst_rel = format!("Artist/Album/{ordinal:03}.flac");
        seals.push(CommitSeal {
            source_root: "music".to_owned(),
            source_rel: src_rel.clone(),
            album_identity_revision: 0,
            mapping_revision: 0,
            row: crate::publish::planner::SealedRow {
                album_id: "album-1000".to_owned(),
                stat_revision: format!("sr-{ordinal:03}"),
                album_release_group_mbid: String::new(),
                album_release_mbid: None,
                recording_mbid: None,
                release_track_mbid: None,
            },
        });
        tracks.push(TrackCommit {
            track_id,
            root_id: "other".to_owned(),
            rel_path: dst_rel.clone(),
            file_path: format!("/other/{dst_rel}"),
            fingerprint: format!("sha-{ordinal:03}"),
            source: Some(("music".to_owned(), src_rel)),
            source_sha256: Some(format!("sha-{ordinal:03}")),
            mgmt_state: MgmtState::Managed,
            adopt: None,
            replaces: None,
            indexed: None,
            placed_stat: None,
            placed_file_stat: None,
            sync_stat: false,
            source_fresh: true,
            refreshed_meta: None,
            sealed: Some(seals[ordinal].clone()),
            identity: None,
        });
    }

    // Seed 1 album, 1,000 tracks, a created folder, and 1,000 Published journals.
    db.write_blocking(Lane::Background, "test.seed_1000_bundle", |tx| {
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('artist-1000', 'Artist', 'artist', 'person', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('album-1000', 'music', 'g-1000', 'Box Set', 'box set', 'artist-1000', 'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_publish_operations (bundle_id, bundle_json, created_at) \
             VALUES (?1, '{}', 0)",
            rusqlite::params![bundle_id],
        )?;
        tx.execute(
            "INSERT INTO library_publish_created_folders (bundle_id, root_id, folder_rel) \
             VALUES (?1, 'other', 'Artist/Album')",
            rusqlite::params![bundle_id],
        )?;
        let mut insert_track = tx.prepare_cached(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) \
             VALUES (?1, 'album-1000', 'music', ?2, ?3, ?4, 100, 1, ?5, ?1, ?1, \
             'Box Set', 'box set', 'flac', 'scan', 0, 'automatic', 'indexed')",
        )?;
        let mut insert_journal = tx.prepare_cached(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, source_rel, \
             dest_root, dest_rel, staged, source_sha256, staged_sha256, track_id, commit_as, \
             state, seq) \
             VALUES (?1, ?2, 'audio', 'music', ?3, 'other', ?3, ?4, ?5, ?5, ?6, 'managed', \
             'published', 0)",
        )?;
        for (ordinal, track) in tracks.iter().enumerate() {
            let src_rel = &track.source.as_ref().expect("source").1;
            let src_abs = format!("/music/{src_rel}");
            insert_track.execute(rusqlite::params![
                track.track_id,
                src_abs,
                src_rel,
                sha256_hex(src_rel.as_bytes()),
                seals[ordinal].row.stat_revision,
            ])?;
            insert_journal.execute(rusqlite::params![
                journal_ids[ordinal],
                bundle_id,
                src_rel,
                format!("/other/.staged-{ordinal:03}"),
                track.fingerprint,
                track.track_id,
            ])?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();

    // Verify JOURNAL_ADVANCE_BUNDLE uses idx_library_publish_journal_bundle
    // both without sqlite_stat1 and after ANALYZE.
    for phase in ["without_stat1", "with_stat1"] {
        if phase == "with_stat1" {
            db.write_blocking(Lane::Background, "test.analyze", |tx| {
                tx.execute_batch("ANALYZE;")?;
                Ok::<_, DbError>(())
            })
            .unwrap();
        }
        let plan: Vec<String> = db
            .read_blocking("test.explain_advance_bundle", |conn| {
                let mut stmt = conn.prepare(&format!(
                    "EXPLAIN QUERY PLAN {}",
                    crate::publish::sql::JOURNAL_ADVANCE_BUNDLE.text()
                ))?;
                let rows = stmt.query_map(
                    rusqlite::params![bundle_id, "published", "committed"],
                    |row| row.get::<_, String>(3),
                )?;
                Ok::<_, DbError>(rows.collect::<Result<_, _>>()?)
            })
            .unwrap();
        assert!(
            plan.iter()
                .any(|detail| detail.contains("idx_library_publish_journal_bundle (bundle_id=?)")),
            "{phase}: JOURNAL_ADVANCE_BUNDLE must seek idx_library_publish_journal_bundle: {plan:?}"
        );
    }

    let commit = BundleCommit {
        bundle_id: bundle_id.to_owned(),
        tracks,
        removal: None,
        put_back: None,
        sidecars: Vec::new(),
        from_match: false,
        commit_as_undone: false,
    };
    let retargeter = crate::corrections::continuation::NoopTrackRetargeter;
    let started = Instant::now();
    durable(&db, "test.commit_1000_tracks", |tx| {
        commit_bundle(tx, &commit, &SystemClock, &retargeter)?;
        let journals = JournalStore::new(tx).bundle(bundle_id)?;
        assert_eq!(journals.len(), count);
        assert!(journals.iter().all(|j| j.state == JournalState::Published));
        JournalWriter::new(tx).advance_bundle(
            bundle_id,
            JournalState::Published,
            JournalState::Committed,
            journals.len(),
        )?;
        Ok(())
    })
    .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < BACKGROUND_HARD_BUDGET,
        "1,000-track commit_bundle + advance_bundle took {elapsed:?}, exceeding {BACKGROUND_HARD_BUDGET:?}"
    );

    // Cleanup transition advances all 1,000 rows in one set-based UPDATE.
    durable(&db, "test.cleanup_1000_tracks", |tx| {
        JournalWriter::new(tx).advance_bundle(
            bundle_id,
            JournalState::Committed,
            JournalState::Cleaned,
            count,
        )
    })
    .unwrap();

    db.read_blocking("test.verify_1000_bundle", |conn| {
        let (album_root, album_rev): (String, i64) = conn.query_row(
            "SELECT root_id, row_revision FROM local_albums WHERE id = 'album-1000'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(album_root, "other");
        assert_eq!(
            album_rev, 2,
            "deduplicated MOVE_ALBUM_ROOT must update the album row exactly once"
        );
        let moved_tracks: i64 = conn.query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = 'album-1000' AND root_id = 'other'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(moved_tracks, count as i64);
        let cleaned_journals: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_publish_journal WHERE bundle_id = ?1 AND state = 'cleaned' AND seq = 2",
            rusqlite::params![bundle_id],
            |row| row.get(0),
        )?;
        assert_eq!(cleaned_journals, count as i64);
        let leftover_folders: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_publish_created_folders WHERE bundle_id = ?1",
            rusqlite::params![bundle_id],
            |row| row.get(0),
        )?;
        assert_eq!(leftover_folders, 0);
        Ok::<_, DbError>(())
    })
    .unwrap();
}

#[test]
fn legacy_refuse_if_others_have_deserializes_and_refuses_in_commit_bundle() {
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::db::{Db, DbError};

    use crate::publish::planner::{HolderCheck, PlanBundle};

    const UNKNOWN_ARTIST_ID: &str = "00000000-0000-4000-8000-000000000002";

    // Deserializing all HolderCheck JSON forms, including legacy bare string
    // under the aliased `refuse_if_others_have` key.
    let legacy_json = serde_json::json!({
        "id": "bundle-legacy-removal",
        "items": [],
        "profile_revision": 1,
        "naming_revision": 1,
        "policy_revision": 1,
        "removal": {
            "reason_code": "USER_REMOVED",
            "actor": "alice",
            "items": [{
                "track_id": "t-legacy",
                "seal": {
                    "root_id": "music",
                    "relative_path": "Band/LP/01.flac",
                    "stat_revision": "100:1",
                    "album_id": "alb-legacy",
                    "album_revision": null,
                    "album_release_group_mbid": null,
                    "album_release_mbid": null,
                    "mapping_revision": null,
                    "recording_mbid": null,
                    "release_track_mbid": null
                },
                "file": null
            }],
            "refuse_if_others_have": "alice"
        }
    });
    let bundle: PlanBundle =
        serde_json::from_value(legacy_json).expect("legacy PlanBundle deserializes");
    let removal = bundle.removal.expect("removal present");
    assert_eq!(
        removal.holder_check,
        HolderCheck::OthersExcept("alice".to_owned())
    );
    assert_eq!(
        serde_json::from_str::<HolderCheck>("null").unwrap(),
        HolderCheck::None
    );
    assert_eq!(
        serde_json::from_str::<HolderCheck>("\"None\"").unwrap(),
        HolderCheck::None
    );
    assert_eq!(
        serde_json::from_str::<HolderCheck>("\"AnyHolder\"").unwrap(),
        HolderCheck::AnyHolder
    );
    assert_eq!(
        serde_json::from_str::<HolderCheck>("{\"OthersExcept\":\"bob\"}").unwrap(),
        HolderCheck::OthersExcept("bob".to_owned())
    );

    // Proves commit_bundle honors the deserialized legacy guard and refuses when
    // another user (`bob`) holds the track.
    let db = Db::scratch("legacy-removal").expect("scratch db");
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Foreground,
        "test.seed_legacy_removal",
        |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO auth_users (id, display_name, role, library_mode, created_at) VALUES
                   ('alice', 'Alice', 'admin', 'own', 1),
                   ('bob', 'Bob', 'user', 'own', 1);
                 INSERT INTO local_albums
                   (id, root_id, grouping_key, title, title_folded, album_artist_id,
                    grouping_source, created_at, updated_at)
                   VALUES ('alb-legacy', 'music', 'band|lp', 'LP', 'lp',
                           '{UNKNOWN_ARTIST_ID}', 'automatic', 1, 1);
                 INSERT INTO local_tracks
                   (id, local_album_id, root_id, file_path, relative_path, path_hash,
                    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                    album_title, album_title_folded, file_format, availability,
                    ingest_source, imported_at, membership_source)
                   VALUES ('t-legacy', 'alb-legacy', 'music', '/m/Band/LP/01.flac',
                           'Band/LP/01.flac', 'h-legacy', 100, 1, '100:1', 'One', 'one',
                           'LP', 'lp', 'flac', 'indexed', 'scan', 1, 'automatic');
                 INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
                   VALUES ('bob', 'alb-legacy', 'added', 1);"
            ))?;
            Ok::<_, DbError>(())
        },
    )
    .expect("seed legacy removal");

    let commit = BundleCommit {
        bundle_id: bundle.id,
        tracks: Vec::new(),
        removal: Some(removal),
        put_back: None,
        sidecars: Vec::new(),
        from_match: false,
        commit_as_undone: false,
    };
    let retargeter = crate::corrections::continuation::NoopTrackRetargeter;
    let err = durable(&db, "test.commit_legacy_removal", |tx| {
        commit_bundle(tx, &commit, &SystemClock, &retargeter)
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("someone else holds a track"),
        "expected commit-time holder refusal, got: {err}"
    );
    let availability: String = db
        .read_blocking("test.legacy_still_indexed", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT availability FROM local_tracks WHERE id = 't-legacy'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(availability, "indexed");
}
