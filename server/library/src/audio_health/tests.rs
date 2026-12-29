use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::test_support::ScratchDir;

use super::*;

struct FixedClock(i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

#[test]
fn audio_health_lists_all_categories_distinct_counts_and_cursor_pages() {
    let dir = ScratchDir::new("audio-health-test").expect("scratch dir");
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
    let db = Db::open_for_tests(&path).expect("test db");
    let now_ms = 100_000_000_000i64;
    db.write_blocking(Lane::Background, "test.seed_health", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) \
             VALUES ('al1', 'r1', 'k1', 'Album', 'album', '00000000-0000-4000-8000-000000000002', 'Artist', 'artist', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, sample_rate, bit_depth, ingest_source, imported_at, membership_source) VALUES \
               ('t1', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 1, 'rev1', 'Corrupt', 'corrupt', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
               ('t2', 'al1', 'r1', '/m/02.flac', '02.flac', 'h2', 1000, 1, 'rev2', 'Truncated', 'truncated', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
               ('t3', 'al1', 'r1', '/m/03.flac', '03.flac', 'h3', 1000, 1, 'rev3', 'Suspect', 'suspect', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
               ('t4', 'al1', 'r1', '/m/04.flac', '04.flac', 'h4', 1000, 1, 'rev4', 'Padded', 'padded', 'Album', 'album', 'flac', 48000, 24, 'scan', 1, 'automatic'), \
               ('t5', 'al1', 'r1', '/m/05.flac', '05.flac', 'h5', 1000, 1, 'rev5', 'PlayFail', 'playfail', 'Album', 'album', 'flac', 44100, 16, 'scan', 1, 'automatic'), \
               ('t6', 'al1', 'r1', '/m/06.flac', '06.flac', 'h6', 1000, 1, 'rev6', 'Upsampled', 'upsampled', 'Album', 'album', 'flac', 96000, 24, 'scan', 1, 'automatic'); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, flac_md5_status, transcode_verdict, spectral_cutoff_hz, transcode_confidence, bit_depth_padded, effective_bit_depth, unmeasurable_reason) VALUES \
               ('t1', 'rev1', 'measured', 0.9, X'01', 5000, 3, 'fail', 'clean', 21000, NULL, 0, 16, NULL), \
               ('t2', 'rev2', 'unmeasurable', NULL, NULL, 4000, 3, NULL, NULL, NULL, NULL, NULL, NULL, 'truncated'), \
               ('t3', 'rev3', 'measured', 0.9, X'01', 3000, 3, 'pass', 'suspect', 16000, 0.92, 0, 16, NULL), \
               ('t4', 'rev4', 'measured', 0.9, X'01', 2000, 3, 'pass', 'clean', 21000, NULL, 1, 16, NULL), \
               ('t5', 'rev5', 'measured', 0.9, X'01', 1000, 3, 'pass', 'clean', 21000, NULL, 0, 16, NULL), \
               ('t6', 'rev6', 'measured', 0.9, X'01', 1500, 3, 'pass', 'upsampled_hires', 22000, 0.88, 0, 24, NULL); \
             INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, artist_name, source, client, started_at, ended_at, listened_ms, ended_by, came_from, counted) VALUES \
               ('e1', 'u1', 't5', 'PlayFail', 'Artist', 'local', 'web', {t1s}, {t1e}, 500, 'failed', 'album', 0), \
               ('e2', 'u1', 't5', 'PlayFail', 'Artist', 'local', 'web', {t2s}, {t2e}, 500, 'failed', 'album', 0);",
            t1s = now_ms - 5000,
            t1e = now_ms - 4500,
            t2s = now_ms - 2000,
            t2e = now_ms - 1500,
        ))?;
        Ok::<_, DbError>(())
    })
    .expect("seed");

    let svc = AudioHealth::with_clock(db, Arc::new(FixedClock(now_ms)));
    let page1 = svc
        .list(AudioHealthCategory::All, AudioHealthGroupBy::Track, 2, None)
        .expect("page 1");
    assert_eq!(page1.progress.total_indexed, 6);
    assert_eq!(page1.progress.measured_v3, 5);
    assert_eq!(page1.progress.unmeasurable_count, 1);
    assert_eq!(page1.counts.corrupt_md5, 1);
    assert_eq!(page1.counts.unmeasurable, 1);
    assert_eq!(page1.counts.playback_failed, 1);
    assert_eq!(page1.counts.suspect_transcode, 1);
    assert_eq!(page1.counts.padded_bit_depth, 1);
    assert_eq!(page1.counts.upsampled_hires, 1);
    // UpsampledHires is informational: attention_count stays 3, total_findings is 6.
    assert_eq!(page1.counts.attention_count, 3);
    assert_eq!(page1.counts.total_findings, 6);
    assert_eq!(svc.attention_count().expect("attention"), 3);
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].track_id, "t5");
    assert_eq!(page1.items[0].playback_fail_count, Some(2));
    assert_eq!(page1.items[1].track_id, "t1");
    assert!(page1.next.is_some());

    // Album grouping mode bundles tracks under their album with median cutoff/confidence.
    let grouped = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Album,
            20,
            None,
        )
        .expect("grouped");
    let albums = grouped.albums.expect("albums present");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].album_id, "al1");
    assert_eq!(albums[0].track_count, 6);
    assert_eq!(albums[0].category, AudioHealthCategory::CorruptMd5);
}

#[test]
fn audio_health_smart_radar_distinct_attention_and_dismissals() {
    let dir = ScratchDir::new("audio-health-radar-test").expect("scratch dir");
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
    let db = Db::open_for_tests(&path).expect("test db");
    let now_ms = 200_000_000_000i64;
    let recent = now_ms - 10_000;
    let stale_40d = now_ms - 40 * 86_400_000;

    db.write_blocking(Lane::Background, "test.seed_radar", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) \
             VALUES ('al1', 'r1', 'k1', 'Album 1', 'album 1', '00000000-0000-4000-8000-000000000002', 'Artist', 'artist', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, sample_rate, bit_depth, ingest_source, imported_at, membership_source, availability) VALUES \
               ('t_overlap', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 1, 'rev1', 'Overlap', 'overlap', 'Album 1', 'album 1', 'flac', 48000, 24, 'scan', 1000, 'automatic', 'indexed'), \
               ('t_once', 'al1', 'r1', '/m/02.flac', '02.flac', 'h2', 1000, 1, 'rev2', 'TransientOnce', 'transientonce', 'Album 1', 'album 1', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'indexed'), \
               ('t_recovered', 'al1', 'r1', '/m/03.flac', '03.flac', 'h3', 1000, 1, 'rev3', 'Recovered', 'recovered', 'Album 1', 'album 1', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'indexed'), \
               ('t_active', 'al1', 'r1', '/m/04.flac', '04.flac', 'h4', 1000, 1, 'rev4', 'ActiveFail', 'activefail', 'Album 1', 'album 1', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'indexed'), \
               ('t_stale', 'al1', 'r1', '/m/05.flac', '05.flac', 'h5', 1000, 1, 'rev5', 'StaleFail', 'stalefail', 'Album 1', 'album 1', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'indexed'), \
               ('t_missing', 'al1', 'r1', '/m/06.flac', '06.flac', 'h6', 1000, 1, 'rev6', 'Missing', 'missing', 'Album 1', 'album 1', 'flac', 44100, 16, 'scan', 1000, 'automatic', 'missing'); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, flac_md5_status, transcode_verdict, spectral_cutoff_hz, transcode_confidence, bit_depth_padded, effective_bit_depth) VALUES \
               ('t_overlap', 'rev1', 'measured', 0.9, X'01', 4000, 3, 'fail', 'suspect', 16000, 0.91, 1, 16), \
               ('t_once', 'rev2', 'measured', 0.9, X'01', 4000, 3, 'pass', 'suspect', 16000, 0.90, 0, 16), \
               ('t_recovered', 'rev3', 'measured', 0.9, X'01', 4000, 3, 'pass', 'clean', 21000, NULL, 0, 16), \
               ('t_active', 'rev4', 'measured', 0.9, X'01', 4000, 3, 'pass', 'clean', 21000, NULL, 0, 16), \
               ('t_stale', 'rev5', 'measured', 0.9, X'01', 4000, 3, 'pass', 'clean', 21000, NULL, 0, 16), \
               ('t_missing', 'rev6', 'measured', 0.9, X'01', 4000, 3, 'pass', 'clean', 21000, NULL, 0, 16); \
             INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, artist_name, source, client, started_at, ended_at, listened_ms, ended_by, came_from, counted) VALUES \
               ('eo1', 'u1', 't_overlap', 'Overlap', 'Artist', 'local', 'web', {r}, {r1}, 500, 'failed', 'album', 0), \
               ('eo2', 'u1', 't_overlap', 'Overlap', 'Artist', 'local', 'web', {r2}, {r3}, 500, 'failed', 'album', 0), \
               ('e1', 'u1', 't_once', 'TransientOnce', 'Artist', 'local', 'web', {r}, {r1}, 500, 'failed', 'album', 0), \
               ('er1', 'u1', 't_recovered', 'Recovered', 'Artist', 'local', 'web', {r}, {r1}, 500, 'failed', 'album', 0), \
               ('er2', 'u1', 't_recovered', 'Recovered', 'Artist', 'local', 'web', {r2}, {r3}, 500, 'failed', 'album', 0), \
               ('er_ok', 'u1', 't_recovered', 'Recovered', 'Artist', 'local', 'web', {r4}, {r5}, 50000, 'finished', 'album', 1), \
               ('ea1', 'u1', 't_active', 'ActiveFail', 'Artist', 'local', 'web', {r}, {r1}, 500, 'failed', 'album', 0), \
               ('ea2', 'u1', 't_active', 'ActiveFail', 'Artist', 'local', 'web', {r2}, {r3}, 500, 'failed', 'album', 0), \
               ('es1', 'u1', 't_stale', 'StaleFail', 'Artist', 'local', 'web', {s}, {s1}, 500, 'failed', 'album', 0), \
               ('es2', 'u1', 't_stale', 'StaleFail', 'Artist', 'local', 'web', {s2}, {s3}, 500, 'failed', 'album', 0);",
            r = recent,
            r1 = recent + 100,
            r2 = recent + 200,
            r3 = recent + 300,
            r4 = recent + 400,
            r5 = recent + 500,
            s = stale_40d,
            s1 = stale_40d + 100,
            s2 = stale_40d + 200,
            s3 = stale_40d + 300,
        ))?;
        Ok::<_, DbError>(())
    })
    .expect("seed");

    let svc = AudioHealth::with_clock(db.clone(), Arc::new(FixedClock(now_ms)));
    let page = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Track,
            20,
            None,
        )
        .expect("list");
    // Missing track excluded from measured_v3 (5 indexed measured rows, not 6).
    assert_eq!(page.progress.total_indexed, 5);
    assert_eq!(page.progress.measured_v3, 5);
    // Only t_overlap and t_active qualify for playback_failed (t_once has 1 drop,
    // t_recovered played cleanly afterward, t_stale is >30 days old).
    assert_eq!(page.counts.playback_failed, 2);
    assert_eq!(page.counts.corrupt_md5, 1);
    // Distinct attention_count = 2 (t_overlap + t_active), NOT 3!
    assert_eq!(page.counts.attention_count, 2);
    // Distinct total_findings = 3 (t_overlap, t_active, t_once[suspect]).
    assert_eq!(page.counts.total_findings, 3);

    // Dismissing suspect_transcode on t_once hides it from suspect_transcode & All.
    svc.dismiss_inner(
        &DismissalTarget::Track("t_once".to_owned()),
        AudioHealthDismissalCategory::SuspectTranscode,
    )
    .expect("dismiss suspect");
    let after_dismiss = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Track,
            20,
            None,
        )
        .expect("after dismiss");
    assert_eq!(after_dismiss.counts.suspect_transcode, 1); // only t_overlap left
    assert_eq!(after_dismiss.counts.total_findings, 2);

    // Clearing playback_failed on t_active at exact failure timestamp (strict `>`)
    // clears existing failures without requiring +1 ms.
    let exact_fail_ts = recent + 300;
    let exact_clock_svc = AudioHealth::with_clock(db.clone(), Arc::new(FixedClock(exact_fail_ts)));
    exact_clock_svc
        .dismiss_inner(
            &DismissalTarget::Track("t_active".to_owned()),
            AudioHealthDismissalCategory::PlaybackFailed,
        )
        .expect("clear playback failed at exact timestamp");
    let after_clear = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Track,
            20,
            None,
        )
        .expect("after clear");
    assert_eq!(after_clear.counts.playback_failed, 1); // only t_overlap left
    assert_eq!(after_clear.counts.attention_count, 1);

    // Re-measuring a corrupt-MD5 track (`flac_md5_status = 'fail'`) after its
    // playback failures must NOT clear its active playback_failed status.
    db.write_blocking(Lane::Background, "test.remeasure_corrupt", |tx| {
        tx.execute(
            "UPDATE library_loudness_measurements SET measured_at = ?1 \
             WHERE local_track_id = 't_overlap'",
            [now_ms],
        )?;
        Ok::<_, DbError>(())
    })
    .expect("bump corrupt measured_at");
    let after_corrupt_remeasure = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Track,
            20,
            None,
        )
        .expect("after corrupt remeasure");
    assert_eq!(
        after_corrupt_remeasure.counts.playback_failed, 1,
        "corrupt-MD5 remeasure must not clear active playback failures"
    );

    // Undismissing suspect_transcode restores t_once.
    assert!(
        svc.undismiss_inner(
            &DismissalTarget::Track("t_once".to_owned()),
            AudioHealthDismissalCategory::SuspectTranscode,
        )
        .expect("undismiss")
    );
    let restored = svc
        .list(
            AudioHealthCategory::All,
            AudioHealthGroupBy::Track,
            20,
            None,
        )
        .expect("restored");
    assert_eq!(restored.counts.suspect_transcode, 2);
}
