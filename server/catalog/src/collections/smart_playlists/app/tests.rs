use super::*;
use droppedneedle_auth::{LibrarySetting, Role};
use droppedneedle_kernel::db::{DbConfig, DbError, Lane, open_runtime};
use droppedneedle_kernel::test_support::{ManualClock, ScratchDir, template};

fn seconds_of(ids: &[String]) -> u64 {
    ids.iter()
        .map(|id| match id.as_str() {
            "day-1" => 100,
            "day-2" => 200,
            "day-3" => 300,
            other => panic!("unexpected track id {other}"),
        })
        .sum()
}

#[tokio::test]
async fn daily_random_reshuffle_refreshes_seconds_at_utc_midnight() {
    let dir = ScratchDir::new("smart-app-daily").expect("scratch dir");
    let path = dir.join("app.db");
    template::copy_to(&path).expect("schema template");
    let manual = Arc::new(ManualClock::at(10 * MS_PER_DAY + 12 * 60 * 60 * 1_000));
    let clock: Arc<dyn Clock> = manual.clone();
    let runtime = open_runtime(&DbConfig::new(&path, Arc::clone(&clock)))
        .await
        .expect("runtime opens");
    runtime
        .db()
        .write(
            Lane::Foreground,
            "seed daily smart app",
            |tx| -> Result<(), DbError> {
                tx.execute_batch(
                    "INSERT INTO auth_users (id, display_name, role, created_at) \
                     VALUES ('day-user', 'Day User', 'user', 1); \
                     INSERT INTO local_artists (id, display_name, folded_name, kind, \
                      created_at, updated_at) \
                     VALUES ('day-artist', 'Daily Artist', 'daily artist', 'person', 1, 1); \
                     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                      album_artist_name, album_artist_name_folded, album_artist_id, year, \
                      grouping_source, created_at, updated_at) \
                     VALUES ('day-album', 'r1', 'day-album', 'Daily Album', 'daily album', \
                      'Daily Artist', 'daily artist', 'day-artist', 2020, 'automatic', 1000, 1000); \
                     INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                      relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                      title, title_folded, artist_name, artist_name_folded, album_title, \
                      album_title_folded, album_artist_name, album_artist_name_folded, \
                      disc_number, track_number, year, duration_seconds, file_format, \
                      availability, ingest_source, imported_at, membership_source) VALUES \
                      ('day-1', 'day-album', 'r1', '/m/day-1.flac', 'day-1.flac', 'h-day-1', \
                       1000, 1, 's-day-1', 'One', 'one', 'Daily Artist', 'daily artist', \
                       'Daily Album', 'daily album', 'Daily Artist', 'daily artist', 1, 1, \
                       2020, 100.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                      ('day-2', 'day-album', 'r1', '/m/day-2.flac', 'day-2.flac', 'h-day-2', \
                       1000, 1, 's-day-2', 'Two', 'two', 'Daily Artist', 'daily artist', \
                       'Daily Album', 'daily album', 'Daily Artist', 'daily artist', 1, 2, \
                       2020, 200.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
                      ('day-3', 'day-album', 'r1', '/m/day-3.flac', 'day-3.flac', 'h-day-3', \
                       1000, 1, 's-day-3', 'Three', 'three', 'Daily Artist', 'daily artist', \
                       'Daily Album', 'daily album', 'Daily Artist', 'daily artist', 1, 3, \
                       2020, 300.0, 'flac', 'indexed', 'scan', 1000, 'automatic'); \
                     INSERT INTO local_track_genres \
                      (local_track_id, position, name, folded_name, source) VALUES \
                      ('day-1', 0, 'Daily', 'daily', 'local'), \
                      ('day-2', 0, 'Daily', 'daily', 'local'), \
                      ('day-3', 0, 'Daily', 'daily', 'local'); \
                     INSERT INTO catalog_smart_playlists \
                      (id, user_id, name, revision, rules_json, sort, sort_order, item_limit) \
                     VALUES ('day-random', 'day-user', 'Daily Random', 1, \
                      '{\"match\":\"all\",\"rules\":[{\"field\":\"genre\",\"op\":\"is\",\
                      \"value\":\"Daily\"}]}', 'random', 'asc', 2);",
                )?;
                Ok(())
            },
        )
        .await
        .expect("seed");
    let catalog = LocalCatalog::new(runtime.db().clone());
    let config = droppedneedle_kernel::runtime_config::ConfigStore::scratch(
        dir.path(),
        droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[1u8; 32]).expect("test key"),
    )
    .expect("scratch config");
    let port = AppSmartPlaylists::for_test(
        catalog,
        Arc::clone(&clock),
        Arc::new(super::SmartSummaryCache::new()),
        config.live(),
    );
    let view = LibraryView::of_app("day-user", Role::User, LibrarySetting::WHOLE);
    let (first, first_ids) = port
        .track_ids(&view, "day-random", 0, 2)
        .await
        .expect("day one read")
        .expect("playlist");
    assert_eq!(first.track_count, 2);
    assert_eq!(first.seconds, seconds_of(&first_ids));
    assert_eq!(first.created_ms, manual.now_ms());
    assert_eq!(first.changed_ms, manual.now_ms());

    let mut previous_changed = first.changed_ms;
    let mut previous_seconds = first.seconds;
    let mut saw_same_seconds_day = false;
    let mut after = None;
    for _ in 0..32 {
        manual.advance(MS_PER_DAY);
        let next = port
            .get(&view, "day-random")
            .await
            .expect("next day read")
            .expect("playlist");
        assert_eq!(next.created_ms, first.created_ms);
        assert_eq!(
            next.changed_ms,
            manual.now_ms(),
            "changed uses live clock and advances on every reshuffle day"
        );
        assert!(next.changed_ms > previous_changed);
        if next.seconds == previous_seconds {
            saw_same_seconds_day = true;
        }
        if next.seconds != first.seconds && after.is_none() {
            let (again, after_ids) = port
                .track_ids(&view, "day-random", 0, 2)
                .await
                .expect("later day read")
                .expect("playlist");
            assert_ne!(after_ids, first_ids);
            assert_eq!(next.seconds, seconds_of(&after_ids));
            assert_eq!(again.seconds, next.seconds);
            assert_eq!(again.changed_ms, next.changed_ms);
            assert_eq!(again.created_ms, first.created_ms);
            after = Some(next.clone());
        }
        previous_changed = next.changed_ms;
        previous_seconds = next.seconds;
        if after.is_some() && saw_same_seconds_day {
            break;
        }
    }
    assert!(after.is_some(), "random subset changes within 32 UTC days");
    assert!(
        saw_same_seconds_day,
        "changed_ms must advance even when consecutive UTC days have equal seconds"
    );
}
