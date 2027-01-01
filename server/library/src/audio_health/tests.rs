use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::test_support::ScratchDir;

use super::*;
use crate::identify::models::{AlbumIdentity, MatchFlag, MatchFlagState, TrackIdentity};
use crate::identity::{
    Custom, DecisionSource, IdentityError, TrackRow, custom_edition, save_album, save_track,
    upsert_track_identity, write_match_flag,
};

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

#[tokio::test]
async fn audio_health_replaceability_resolves_targets_and_album_groups() {
    let dir = ScratchDir::new("audio-health-replaceability-test").expect("scratch dir");
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
    let db = Db::open_for_tests(&path).expect("test db");
    db.write_blocking(Lane::Background, "test.seed_replaceability", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1); \
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
               ('ar1', 'Artist', 'artist', 'group', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) VALUES \
               ('al_ok', 'r1', 'k1', 'OK Album', 'ok album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_unmatched', 'r1', 'k2', 'Unmatched Album', 'unmatched album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_named', 'r1', 'k3', 'Named Album', 'named album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_group_only', 'r1', 'k4', 'Group Album', 'group album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_custom', 'r1', 'k5', 'Custom Album', 'custom album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_unfitted', 'r1', 'k6', 'Unfitted Album', 'unfitted album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
               ('al_unplaced', 'r1', 'k7', 'Unplaced Album', 'unplaced album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, sample_rate, bit_depth, ingest_source, imported_at, membership_source, disc_number, track_number, embedded_recording_mbid) VALUES \
               ('t_ok', 'al_ok', 'r1', '/m/ok1.flac', 'ok1.flac', 'h1', 1000, 1, 'rev1', 'OK One', 'ok one', 'OK Album', 'ok album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_fallback_rec', 'al_ok', 'r1', '/m/ok2.flac', 'ok2.flac', 'h2', 1000, 1, 'rev2', 'OK Two', 'ok two', 'OK Album', 'ok album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 2, 'rec-embed'), \
               ('t_no_identity', 'al_ok', 'r1', '/m/ok3.flac', 'ok3.flac', 'h9', 1000, 1, 'rev9', 'No Identity', 'no identity', 'OK Album', 'ok album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_stale_pos', 'al_ok', 'r1', '/m/ok4.flac', 'ok4.flac', 'h10', 1000, 1, 'rev10', 'Stale Pos', 'stale pos', 'OK Album', 'ok album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 3, NULL), \
               ('t_unmatched', 'al_unmatched', 'r1', '/m/u1.flac', 'u1.flac', 'h3', 1000, 1, 'rev3', 'Unmatched', 'unmatched', 'Unmatched Album', 'unmatched album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_named', 'al_named', 'r1', '/m/n1.flac', 'n1.flac', 'h4', 1000, 1, 'rev4', 'Named', 'named', 'Named Album', 'named album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_group_only', 'al_group_only', 'r1', '/m/g1.flac', 'g1.flac', 'h5', 1000, 1, 'rev5', 'Group', 'group', 'Group Album', 'group album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_custom', 'al_custom', 'r1', '/m/c1.flac', 'c1.flac', 'h6', 1000, 1, 'rev6', 'Custom', 'custom', 'Custom Album', 'custom album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_unfitted', 'al_unfitted', 'r1', '/m/f1.flac', 'f1.flac', 'h7', 1000, 1, 'rev7', 'Unfitted', 'unfitted', 'Unfitted Album', 'unfitted album', 'flac', 44100, 16, 'scan', 1, 'automatic', 1, 1, NULL), \
               ('t_unplaced', 'al_unplaced', 'r1', '/m/p1.flac', 'p1.flac', 'h8', 1000, 1, 'rev8', 'Unplaced', 'unplaced', 'Unplaced Album', 'unplaced album', 'flac', 44100, 16, 'scan', 1, 'automatic', 0, 0, NULL); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, flac_md5_status) VALUES \
               ('t_ok', 'rev1', 'measured', 0.9, X'01', 8000, 3, 'fail'), \
               ('t_fallback_rec', 'rev2', 'measured', 0.9, X'01', 7000, 3, 'fail'), \
               ('t_no_identity', 'rev9', 'measured', 0.9, X'01', 9000, 3, 'fail'), \
               ('t_stale_pos', 'rev10', 'measured', 0.9, X'01', 9500, 3, 'fail'), \
               ('t_unmatched', 'rev3', 'measured', 0.9, X'01', 6000, 3, 'fail'), \
               ('t_named', 'rev4', 'measured', 0.9, X'01', 5000, 3, 'fail'), \
               ('t_group_only', 'rev5', 'measured', 0.9, X'01', 4000, 3, 'fail'), \
               ('t_custom', 'rev6', 'measured', 0.9, X'01', 3000, 3, 'fail'), \
               ('t_unfitted', 'rev7', 'measured', 0.9, X'01', 2000, 3, 'fail'), \
               ('t_unplaced', 'rev8', 'measured', 0.9, X'01', 1000, 3, 'fail');",
        )?;
        let now = 1.0;
        let album = |id: &str, group: &str, release: Option<&str>, source: DecisionSource| {
            AlbumIdentity {
                local_album_id: id.to_owned(),
                provider: "musicbrainz".to_owned(),
                release_group_mbid: Some(group.to_owned()),
                release_mbid: release.map(str::to_owned),
                decision_source: source,
                row_revision: 1,
            }
        };
        let track = |id: &str,
                     recording: &str,
                     release: Option<&str>,
                     release_track: Option<&str>,
                     source: DecisionSource| {
            TrackIdentity {
                local_track_id: id.to_owned(),
                provider: "musicbrainz".to_owned(),
                recording_mbid: Some(recording.to_owned()),
                release_mbid: release.map(str::to_owned),
                release_track_mbid: release_track.map(str::to_owned),
                decision_source: source,
                row_revision: 1,
            }
        };
        for identity in [
            album("al_ok", "g_ok", Some("r_ok"), DecisionSource::Manual),
            album("al_named", "g_named", Some("r_named"), DecisionSource::Automatic),
            album("al_group_only", "g_group", None, DecisionSource::Automatic),
            album("al_custom", "g_custom", Some("r_custom"), DecisionSource::Manual),
            album(
                "al_unfitted",
                "g_unfitted",
                Some("r_unfitted"),
                DecisionSource::Manual,
            ),
            album(
                "al_unplaced",
                "g_unplaced",
                Some("r_unplaced"),
                DecisionSource::Automatic,
            ),
        ] {
            save_album(tx, &identity, now)?;
        }
        for identity in [
            track(
                "t_ok",
                "rec-ok",
                Some("r_ok"),
                Some("rt-ok"),
                DecisionSource::Manual,
            ),
            track("t_unmatched", "rec-u", None, None, DecisionSource::Automatic),
            track(
                "t_named",
                "rec-n",
                Some("r_named"),
                Some("rt-n"),
                DecisionSource::Automatic,
            ),
            track(
                "t_group_only",
                "rec-g",
                None,
                None,
                DecisionSource::Automatic,
            ),
            track(
                "t_custom",
                "rec-c",
                Some("r_custom"),
                Some("rt-c"),
                DecisionSource::Manual,
            ),
            track(
                "t_unfitted",
                "rec-f",
                Some("r_unfitted"),
                Some("rt-f"),
                DecisionSource::Manual,
            ),
        ] {
            save_track(tx, &identity, now)?;
        }
        upsert_track_identity(
            tx,
            &TrackRow {
                local_track_id: "t_stale_pos",
                recording_mbid: "rec-stale",
                release_mbid: Some("r_old"),
                release_track_mbid: Some("rt-stale"),
                medium_position: Some(7),
                release_track_position: Some(8),
                decision_source: "manual",
            },
            now,
        )?;
        write_match_flag(
            tx,
            "al_named",
            Some(&MatchFlag {
                state: MatchFlagState::Unconfirmed,
                reason_code: "NAMED_GROUP_DIFFERS".to_owned(),
                release_mbid: None,
                candidates: Vec::new(),
            }),
            now,
        )?;
        write_match_flag(
            tx,
            "al_unfitted",
            Some(&MatchFlag {
                state: MatchFlagState::Unmatched,
                reason_code: "CHOSEN_EDITION_FITS_NO_FILE".to_owned(),
                release_mbid: None,
                candidates: Vec::new(),
            }),
            now,
        )?;
        match custom_edition(
            tx,
            "al_custom",
            &Custom {
                release_group_mbid: "g_custom",
                candidate_key: "candidate-custom",
                artist_mbid: None,
                recordings: &[],
                input_revision: "in",
            },
            "u1",
            now,
        ) {
            Ok(()) => {}
            Err(IdentityError::Db(error)) => return Err(error.into()),
            Err(IdentityError::Refused(refusal)) => panic!("custom edition refused: {refusal:?}"),
        }
        Ok::<_, DbError>(())
    })
    .expect("seed");

    let svc = AudioHealth::new(db.clone());
    let page = svc
        .list(
            AudioHealthCategory::CorruptMd5,
            AudioHealthGroupBy::Track,
            100,
            None,
        )
        .expect("list");
    let by_id: BTreeMap<&str, &AudioHealthItem> = page
        .items
        .iter()
        .map(|item| (item.track_id.as_str(), item))
        .collect();
    assert_eq!(by_id.len(), 10, "{:?}", page.items);
    assert!(by_id["t_ok"].replaceable);
    assert_eq!(by_id["t_ok"].replace_block_reason, None);
    assert_eq!(by_id["t_ok"].release_group_mbid.as_deref(), Some("g_ok"));
    assert_eq!(by_id["t_ok"].release_mbid.as_deref(), Some("r_ok"));
    assert!(by_id["t_fallback_rec"].replaceable);
    assert!(by_id["t_stale_pos"].replaceable);
    for (track, reason) in [
        ("t_unmatched", ReplaceBlockReason::UnmatchedAlbum),
        ("t_named", ReplaceBlockReason::UnmatchedAlbum),
        ("t_group_only", ReplaceBlockReason::MissingEdition),
        ("t_custom", ReplaceBlockReason::MissingEdition),
        ("t_unfitted", ReplaceBlockReason::UnplacedTrack),
        ("t_unplaced", ReplaceBlockReason::UnplacedTrack),
        ("t_no_identity", ReplaceBlockReason::UnplacedTrack),
    ] {
        assert!(!by_id[track].replaceable, "{track}");
        assert_eq!(by_id[track].replace_block_reason, Some(reason), "{track}");
    }

    let grouped = svc
        .list(
            AudioHealthCategory::CorruptMd5,
            AudioHealthGroupBy::Album,
            100,
            None,
        )
        .expect("grouped");
    let albums = grouped.albums.expect("albums");
    let ok = albums
        .iter()
        .find(|group| group.album_id == "al_ok")
        .expect("al_ok group");
    assert!(ok.replaceable);
    assert_eq!(ok.replaceable_track_count, 3);
    assert_eq!(ok.replace_block_reason, None);
    assert_eq!(ok.release_group_mbid.as_deref(), Some("g_ok"));
    assert_eq!(ok.release_mbid.as_deref(), Some("r_ok"));
    let unmatched = albums
        .iter()
        .find(|group| group.album_id == "al_unmatched")
        .expect("al_unmatched group");
    assert!(!unmatched.replaceable);
    assert_eq!(unmatched.replaceable_track_count, 0);
    assert_eq!(
        unmatched.replace_block_reason,
        Some(ReplaceBlockReason::UnmatchedAlbum)
    );

    let ids = vec![
        "t_ok".to_owned(),
        "t_ok".to_owned(),
        "t_fallback_rec".to_owned(),
        "t_no_identity".to_owned(),
        "t_stale_pos".to_owned(),
        "t_unmatched".to_owned(),
        "t_custom".to_owned(),
        "t_unfitted".to_owned(),
        "t_unplaced".to_owned(),
        "missing".to_owned(),
    ];
    let resolved = svc.resolve_replace_targets(&ids).await.expect("resolve");
    assert_eq!(resolved.len(), 8, "{resolved:?}");
    let target = |id: &str| {
        resolved
            .iter()
            .find(|target| target.track_id == id)
            .unwrap_or_else(|| panic!("missing target {id}"))
    };
    let ok = target("t_ok");
    assert_eq!(ok.album_id, "al_ok");
    assert_eq!(ok.availability, "indexed");
    assert_eq!(ok.disc, Some(1));
    assert_eq!(ok.track, Some(1));
    assert_eq!(ok.release_track_mbid.as_deref(), Some("rt-ok"));
    assert_eq!(ok.recording_mbid.as_deref(), Some("rec-ok"));
    assert_eq!(ok.block_reason, None);
    let fallback = target("t_fallback_rec");
    assert_eq!(fallback.disc, Some(1));
    assert_eq!(fallback.track, Some(2));
    assert_eq!(fallback.release_track_mbid, None);
    assert_eq!(fallback.recording_mbid.as_deref(), Some("rec-embed"));
    let stale = target("t_stale_pos");
    assert_eq!(stale.block_reason, None);
    assert_eq!(
        (stale.disc, stale.track),
        (Some(1), Some(3)),
        "stale edition positions fall back to the track's local placement"
    );
    assert_eq!(
        target("t_no_identity").block_reason,
        Some(ReplaceBlockReason::UnplacedTrack),
        "valid placement without any track identity is unplaced"
    );
    assert_eq!(
        target("t_unmatched").block_reason,
        Some(ReplaceBlockReason::UnmatchedAlbum)
    );
    assert_eq!(
        target("t_custom").block_reason,
        Some(ReplaceBlockReason::MissingEdition)
    );
    assert_eq!(
        target("t_unfitted").block_reason,
        Some(ReplaceBlockReason::UnplacedTrack)
    );
    assert_eq!(
        target("t_unplaced").block_reason,
        Some(ReplaceBlockReason::UnplacedTrack)
    );
    assert!(
        svc.resolve_replace_targets(&[])
            .await
            .expect("empty")
            .is_empty()
    );

    let groups = svc
        .album_ids_by_groups(&[
            "G_OK".to_owned(),
            "g_ok".to_owned(),
            "g_named".to_owned(),
            "g_group".to_owned(),
            "g_custom".to_owned(),
            "missing".to_owned(),
            "   ".to_owned(),
        ])
        .await
        .expect("groups");
    assert_eq!(groups.get("g_ok"), Some(&vec!["al_ok".to_owned()]));
    assert_eq!(
        groups.get("g_group"),
        Some(&vec!["al_group_only".to_owned()])
    );
    assert_eq!(groups.get("g_custom"), Some(&vec!["al_custom".to_owned()]));
    assert!(!groups.contains_key("g_named"));
    assert!(!groups.contains_key("missing"));
    assert!(
        svc.album_ids_by_groups(&[])
            .await
            .expect("empty groups")
            .is_empty()
    );
}
