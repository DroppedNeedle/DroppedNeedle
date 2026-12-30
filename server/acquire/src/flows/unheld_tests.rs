//! Unit tests for unheld-song discovery, protection filters, clock resets,
//! dry-run preview, efficiency guarantees, and end-to-end recycle passes.

#[cfg(test)]
mod cases {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::config::{AppConfig, DEFAULT_PORT};
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::ids::UuidGenerator;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_kernel::jobs::{CancellationToken, Supervisor};
    use droppedneedle_kernel::platform::{Platform, PlatformParts};
    use droppedneedle_kernel::runtime_config::secret_sections::{
        AdvancedSettings, LibraryRoot, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::enrich::{
        AcoustIdAnswer, AcoustIdPrint, Cover, EnrichmentPort, ExtrasWanted, GenreAnswer,
        LyricsFound, LyricsQuery,
    };
    use droppedneedle_library::matching::{Release, model::ReleaseExtras};
    use droppedneedle_library::removal::{ALBUM_REMOVED, Mutations};
    use droppedneedle_library::wiring::{
        Endpoints, LibraryCore, LibraryPorts, LibrarySetup, NoopTrackRetargeter,
    };
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::test_support::ScriptedWire;
    use futures_util::future::BoxFuture;

    use super::super::*;
    use crate::db::AcquireDb;
    use crate::flows::loops::PruneDeps;
    use crate::requests::sqlite::{RequestStore, WantedStore};
    use crate::search_jobs::store::JobStore;

    const T0: i64 = 1_700_000_000;
    const UNKNOWN_ARTIST: &str = "00000000-0000-4000-8000-000000000002";

    struct NoopEnrichment;

    impl EnrichmentPort for NoopEnrichment {
        fn listenbrainz_genres<'a>(
            &'a self,
            _release_group_mbid: &'a str,
            _background: bool,
        ) -> BoxFuture<'a, Result<GenreAnswer, String>> {
            Box::pin(async { Ok(GenreAnswer::Off) })
        }

        fn lyrics<'a>(
            &'a self,
            _query: &'a LyricsQuery,
            _background: bool,
        ) -> BoxFuture<'a, Result<Option<LyricsFound>, String>> {
            Box::pin(async { Ok(None) })
        }

        fn front_cover<'a>(
            &'a self,
            _release: &'a Release,
            _background: bool,
        ) -> BoxFuture<'a, Result<Option<Cover>, String>> {
            Box::pin(async { Ok(None) })
        }

        fn edition_cover<'a>(
            &'a self,
            _release_mbid: &'a str,
            _background: bool,
        ) -> BoxFuture<'a, Result<Option<Cover>, String>> {
            Box::pin(async { Ok(None) })
        }

        fn release_extras<'a>(
            &'a self,
            _release_mbid: &'a str,
            _wants: ExtrasWanted,
            _background: bool,
        ) -> BoxFuture<'a, Result<ReleaseExtras, String>> {
            Box::pin(async { Ok(ReleaseExtras::default()) })
        }

        fn acoustid_lookup<'a>(
            &'a self,
            _prints: &'a [AcoustIdPrint],
            _background: bool,
        ) -> BoxFuture<'a, AcoustIdAnswer> {
            Box::pin(async { AcoustIdAnswer::NoKey })
        }
    }

    struct UnheldRig {
        db: AcquireDb,
        store: Arc<ConfigStore>,
        library: LibrarySetup,
        deps: PruneDeps,
        music: PathBuf,
    }

    impl UnheldRig {
        async fn open() -> Self {
            let db = AcquireDb::scratch().expect("scratch db");
            let dir = db.path().parent().expect("scratch dir").to_path_buf();
            let music = dir.join("music");
            std::fs::create_dir_all(&music).expect("music dir");
            let crypto = Arc::new(Crypto::from_key_bytes(&[9u8; 32]).expect("crypto"));
            let store = Arc::new(
                ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("crypto"))
                    .expect("config store"),
            );
            let mut config = AppConfig::new(DEFAULT_PORT);
            config.root_app_dir = dir.clone();
            let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
            let supervisor = Supervisor::new(clock.clone(), CancellationToken::new());
            let platform = Platform::new(PlatformParts {
                config,
                db: db.db().clone(),
                settings: store.clone(),
                crypto,
                http: HttpClientFactory::new().expect("http factory"),
                ids: Arc::new(UuidGenerator),
                supervisor,
            });
            let providers = Arc::new(Providers::unpaced(Arc::new(ScriptedWire::new())));
            let mb_source = providers.musicbrainz.live_source(store.live());
            let queue = JobQueue::new(db.db().clone(), clock.clone());
            let endpoints = Endpoints::live(&providers, mb_source.clone(), clock);
            let core = LibraryCore::build(
                &platform,
                queue.clone(),
                crate::wiring::recycle_guard(
                    &store,
                    platform.config.imports_dir(),
                    platform.config.slskd_downloads_path.clone(),
                    platform.config.plugins_dir(),
                ),
                Arc::new(NoopTrackRetargeter),
            )
            .expect("library core");
            let library = LibrarySetup::build(
                &platform,
                providers,
                mb_source,
                queue,
                endpoints,
                LibraryPorts {
                    enrichment: Arc::new(NoopEnrichment),
                    scan_completed: Arc::new(|| {}),
                    core,
                },
            )
            .expect("library setup");

            // Configure `music` root and enable library writes so Mutations::recycle_songs works.
            let typed_lib = TypedLibrary {
                enabled: true,
                library_roots: vec![LibraryRoot {
                    id: "r1".to_owned(),
                    path: music.to_string_lossy().into_owned(),
                    label: "Music".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            store
                .save_secret_blocking(typed_lib)
                .expect("save library settings");
            store
                .save_blocking(LibraryManagement::default())
                .expect("save management settings");

            let deps = PruneDeps {
                db: db.clone(),
                settings: store.live(),
                ledger: RequestStore::new(db.clone()),
                watches: WantedStore::new(db.clone()),
                search_jobs: JobStore::new(db.clone()),
                albums: Mutations::new(&library),
                unheld_clean_while_off: Arc::new(AtomicBool::new(false)),
            };
            Self {
                db,
                store,
                library,
                deps,
                music,
            }
        }

        fn set_auto_recycle(&self, enabled: bool, days: i64) {
            let mut adv = self
                .store
                .get_masked::<AdvancedSettings>()
                .map(|m| m.into_inner())
                .unwrap_or_default();
            adv.unheld_songs_auto_recycle_enabled = enabled;
            adv.unheld_songs_retention_days = days;
            self.store
                .save_secret_blocking(adv)
                .expect("save advanced settings");
        }

        async fn exec(&self, sql: &str) {
            let sql = sql.to_owned();
            self.db
                .db()
                .write(Lane::Foreground, "test.exec", move |tx| {
                    tx.execute_batch(&sql)?;
                    Ok::<_, DbError>(())
                })
                .await
                .expect("exec sql");
        }

        async fn seed_user(&self, id: &str, mode: &str) {
            self.exec(&format!(
                "INSERT INTO auth_users (id, display_name, role, library_mode, created_at) \
             VALUES ('{id}', '{id}', 'user', '{mode}', 1);"
            ))
            .await;
        }

        async fn seed_album(&self, id: &str, rg_mbid: Option<&str>) {
            self.exec(&format!(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('{id}', 'r1', '{id}', '{id}', '{id}', '{UNKNOWN_ARTIST}', 'automatic', 1, 1);"
            ))
            .await;
            if let Some(rg) = rg_mbid {
                self.exec(&format!(
                    "INSERT INTO local_album_external_identities \
                   (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
                 VALUES ('{id}', 'musicbrainz', '{rg}', 'automatic', 1);"
                ))
                .await;
            }
        }

        /// Plant a real FLAC audio fixture under `music` and insert its indexed `local_tracks` row.
        async fn seed_track(&self, id: &str, album_id: &str, rel_path: &str, size: i64) -> PathBuf {
            let full = self.music.join(rel_path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("track dir");
            }
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/library/flac_full_01.flac");
            std::fs::copy(&fixture, &full).expect("copy flac fixture");
            let full_str = full.to_string_lossy().into_owned();
            self.exec(&format!(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
               album_title, album_title_folded, file_format, availability, ingest_source, \
               imported_at, membership_source) \
             VALUES ('{id}', '{album_id}', 'r1', '{full_str}', '{rel_path}', 'hash-{id}', \
               {size}, 1, '{size}:1', '{id}', '{id}', '{album_id}', '{album_id}', \
               'flac', 'indexed', 'scan', 1, 'automatic');"
            ))
            .await;
            full
        }

        async fn tracked_rows(&self) -> Vec<(String, i64)> {
            self.db
            .db()
            .read("test.tracked", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT local_track_id, unheld_since FROM acquire_unheld_songs ORDER BY local_track_id",
                )?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .await
            .expect("read tracked")
        }

        async fn availability(&self, track_id: &str) -> String {
            let track_id = track_id.to_owned();
            self.db
                .db()
                .read("test.avail", move |conn| {
                    Ok::<_, DbError>(conn.query_row(
                        "SELECT availability FROM local_tracks WHERE id = ?1",
                        [&track_id],
                        |row| row.get(0),
                    )?)
                })
                .await
                .expect("read availability")
        }

        async fn discovered_ids(&self, now_secs: i64) -> Vec<String> {
            let now_ms = now_secs.saturating_mul(1_000);
            self.db
                .db()
                .read_long_async("test.discover", move |conn| {
                    let candidates = holdings::taken_out_by_all(conn)?;
                    let mut ids: Vec<String> = filter_out_kept(conn, candidates, now_ms)?
                        .into_keys()
                        .collect();
                    ids.sort();
                    Ok::<_, DbError>(ids)
                })
                .await
                .expect("discover")
        }
    }

    #[tokio::test]
    async fn holdings_matrix_tracks_only_explicitly_removed_unheld_songs() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u-own1", "own").await;
        rig.seed_user("u-own2", "own").await;
        rig.seed_user("u-whole", "whole").await;

        rig.seed_album("a-unheld", None).await;
        rig.seed_track("t-never-removed", "a-unheld", "a/01.flac", 100)
            .await;
        rig.seed_track("t-removed-by-all", "a-unheld", "a/02.flac", 100)
            .await;
        rig.seed_track("t-whole-still-holds", "a-unheld", "a/03.flac", 100)
            .await;
        rig.seed_track("t-own-still-holds", "a-unheld", "a/04.flac", 100)
            .await;
        rig.seed_track("t-own-asked-track", "a-unheld", "a/05.flac", 100)
            .await;

        // u-whole removed t-removed-by-all, t-own-still-holds, t-own-asked-track,
        // but NEVER removed t-whole-still-holds or t-never-removed.
        rig.exec(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('u-whole', 't-removed-by-all', 'removed', 1000), \
           ('u-whole', 't-own-still-holds', 'removed', 1000), \
           ('u-whole', 't-own-asked-track', 'removed', 1000), \
           ('u-own1', 't-removed-by-all', 'removed', 2000), \
           ('u-own1', 't-whole-still-holds', 'removed', 2000), \
           ('u-own1', 't-own-asked-track', 'asked', 2000); \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
           ('u-own2', 'a-unheld', 'added', 1000); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('u-own2', 't-removed-by-all', 'removed', 1500), \
           ('u-own2', 't-whole-still-holds', 'removed', 1500), \
           ('u-own2', 't-own-asked-track', 'removed', 1500);",
    )
    .await;

        // Partial album with whole_asked = 1 protects an `absent` track, while
        // partial album with whole_asked = 0 does NOT protect an `absent` track
        // (once every whole-mode user also removed it). An `absent` track with
        // no `removed` mark is never eligible anyway.
        rig.seed_album("a-partial", None).await;
        rig.seed_track("t-partial-absent", "a-partial", "p/01.flac", 100)
            .await;
        rig.seed_track("t-partial-whole-asked", "a-partial", "p/02.flac", 100)
            .await;
        rig.seed_album("a-partial-no-ask", None).await;
        rig.seed_track(
            "t-partial-no-ask-absent",
            "a-partial-no-ask",
            "p2/01.flac",
            100,
        )
        .await;
        rig.exec(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
           ('u-whole', 'a-partial', 'removed', 1000), \
           ('u-whole', 'a-partial-no-ask', 'removed', 1000); \
         INSERT INTO library_user_partial_albums (user_id, local_album_id, whole_asked) VALUES \
           ('u-own1', 'a-partial', 1), \
           ('u-own1', 'a-partial-no-ask', 0); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('u-own1', 't-partial-absent', 'absent', 1000), \
           ('u-own1', 't-partial-whole-asked', 'absent', 1000), \
           ('u-whole', 't-partial-whole-asked', 'removed', 1000), \
           ('u-own1', 't-partial-no-ask-absent', 'absent', 1000), \
           ('u-whole', 't-partial-no-ask-absent', 'removed', 1000);",
        )
        .await;

        assert_eq!(
            rig.discovered_ids(T0).await,
            vec!["t-partial-no-ask-absent", "t-removed-by-all"]
        );
    }

    #[tokio::test]
    async fn protection_matrix_keeps_playlists_shares_jams_watches_and_waits() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u1", "own").await;
        let now_ms = T0 * 1_000;

        rig.seed_album("a1", Some("rg-normal")).await;
        rig.seed_album("a-wait", Some("rg-wait")).await;
        rig.seed_album("a-watch-active", Some("rg-watch-active"))
            .await;
        rig.seed_album("a-watch-stopped", Some("rg-watch-stopped"))
            .await;

        let tracks = [
            ("t-user-pl", "a1"),
            ("t-v2-local-pl", "a1"),
            ("t-v2-local-pl-alias", "a1"),
            ("t-weekly-mix", "a1"),
            ("t-rotation", "a1"),
            ("t-discover-app", "a1"),
            ("t-share-live", "a1"),
            ("t-share-expired", "a1"),
            ("t-share-alias-live", "a1"),
            ("t-jam-live", "a1"),
            ("t-jam-expired", "a1"),
            ("t-jam-alias-live", "a1"),
            ("t-track-wait", "a1"),
            ("t-album-wait", "a-wait"),
            ("t-watch-active", "a-watch-active"),
            ("t-watch-stopped", "a-watch-stopped"),
        ];
        for (i, (tid, aid)) in tracks.iter().enumerate() {
            rig.seed_track(tid, aid, &format!("p/{i:02}.flac"), 128)
                .await;
            rig.exec(&format!(
                "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
             VALUES ('u1', '{tid}', 'removed', 1000);"
            ))
            .await;
        }

        rig.seed_user("u2", "own").await;
        rig.exec(&format!(
        "-- Playlists: user, weekly mix, rotation, discover app list
         INSERT INTO catalog_playlists (id, user_id, name, source_ref, created_at, updated_at) VALUES
           ('pl-user', 'u1', 'Mine', NULL, 1, 1),
           ('pl-mix', 'u1', 'Weekly', 'personal-mix:u1', 1, 1),
           ('pl-rot', 'u1', 'Rot', NULL, 1, 1),
           ('pl-disc', 'u1', 'Disc', 'discover-list:u1:daily', 1, 1);
         INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id)
           VALUES ('u1', 'added_recently', 'pl-rot');
         INSERT INTO catalog_playlist_tracks
           (id, playlist_id, position, track_name, artist_name, album_name, source_type, track_source_id, library_file_id, created_at) VALUES
           ('e1', 'pl-user', 1, 'T', 'A', 'Al', 'local', 't-user-pl', 't-user-pl', 1),
           ('e2', 'pl-user', 2, 'T', 'A', 'Al', 'local', 't-v2-local-pl', NULL, 1),
           ('e2b', 'pl-user', 3, 'T', 'A', 'Al', 'local', 'alias-v2-pl', NULL, 1),
           ('e3', 'pl-mix', 1, 'T', 'A', 'Al', 'local', 't-weekly-mix', 't-weekly-mix', 1),
           ('e4', 'pl-rot', 1, 'T', 'A', 'Al', 'local', 't-rotation', 't-rotation', 1),
           ('e5', 'pl-disc', 1, 'T', 'A', 'Al', 'local', 't-discover-app', 't-discover-app', 1);

         -- Shares (expires_at is unix ms!)
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
           path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
           album_title, album_title_folded, file_format, availability, ingest_source,
           imported_at, membership_source) VALUES
           ('alias-share', 'a1', 'r1', '/old/as.flac', 'old/as.flac', 'h-as', 100, 1, '100:1',
             'AS', 'as', 'a1', 'a1', 'flac', 'missing', 'scan', 1, 'automatic'),
           ('alias-jam', 'a1', 'r1', '/old/aj.flac', 'old/aj.flac', 'h-aj', 100, 1, '100:1',
             'AJ', 'aj', 'a1', 'a1', 'flac', 'missing', 'scan', 1, 'automatic'),
           ('alias-v2-pl', 'a1', 'r1', '/old/ap.flac', 'old/ap.flac', 'h-ap', 100, 1, '100:1',
             'AP', 'ap', 'a1', 'a1', 'flac', 'missing', 'scan', 1, 'automatic');
         INSERT INTO compat_shares (id, user_id, description, created_at, expires_at) VALUES
           (1, 'u1', '', 1, {live}),
           (2, 'u1', '', 1, {expired});
         INSERT INTO local_track_aliases (alias, local_track_id, created_at) VALUES
           ('alias-share', 't-share-alias-live', 1),
           ('alias-jam', 't-jam-alias-live', 1),
           ('alias-v2-pl', 't-v2-local-pl-alias', 1);
         INSERT INTO compat_share_tracks (share_id, position, file_id) VALUES
           (1, 1, 't-share-live'),
           (1, 2, 'alias-share'),
           (2, 1, 't-share-expired');

         -- Jams (expires_at is unix ms!; host_user_id is unique per Jam)
         INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at) VALUES
           ('jam-live', 'u1', 'Live', '{{}}', 1, {live}),
           ('jam-exp', 'u2', 'Old', '{{}}', 1, {expired});
         INSERT INTO catalog_jam_songs (jam_id, track_id, place) VALUES
           ('jam-live', 't-jam-live', 1),
           ('jam-live', 'alias-jam', 2),
           ('jam-exp', 't-jam-expired', 1);

         -- Open waits (album + track) and wanted_watches (watching vs stopped)
         INSERT INTO local_track_external_identities
           (local_track_id, provider, recording_mbid, decision_source, selected_at)
           VALUES ('t-track-wait', 'musicbrainz', 'REC-WAIT-1', 'automatic', 1);
         INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at) VALUES
           ('rg-wait', 'u1', 1, 1),
           ('track:rec-wait-1', 'u1', 1, 1);
         INSERT INTO wanted_watches
           (release_group_mbid_lower, release_group_mbid, user_id, album_title, artist_name, kind, state, created_at, next_check_at) VALUES
           ('rg-watch-active', 'rg-watch-active', 'u1', 'W', 'A', 'missing', 'watching', 1, 1),
           ('rg-watch-stopped', 'rg-watch-stopped', 'u1', 'S', 'A', 'missing', 'stopped', 1, 1);",
        live = now_ms + 60_000,
        expired = now_ms - 1,
    ))
    .await;

        assert_eq!(
            rig.discovered_ids(T0).await,
            vec![
                "t-discover-app",
                "t-jam-expired",
                "t-rotation",
                "t-share-expired",
                "t-watch-stopped",
                "t-weekly-mix",
            ]
        );
    }

    #[tokio::test]
    async fn clock_reset_between_ticks_put_back_mid_pass_disable_and_any_holder_race() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u1", "own").await;
        rig.seed_album("a1", None).await;
        let f1 = rig.seed_track("t1", "a1", "Band/LP/01.flac", 256).await;
        let f2 = rig.seed_track("t2", "a1", "Band/LP/02.flac", 256).await;
        rig.exec(&format!(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('u1', 't1', 'removed', {ts}), \
           ('u1', 't2', 'removed', {ts});",
        ts = T0 * 1_000
    ))
    .await;

        rig.set_auto_recycle(true, 10);
        let cancel = CancellationToken::new();

        // First tick records unheld_since = T0; nothing due yet.
        assert_eq!(recycle_unheld(T0, &rig.deps, &cancel).await.unwrap(), 0);
        assert_eq!(
            rig.tracked_rows().await,
            vec![("t1".to_owned(), T0), ("t2".to_owned(), T0)]
        );

        // Simulate t1 re-added & re-removed between ticks at T0 + 5 days (changed_at > unheld_since).
        let re_removed_sec = T0 + 5 * DAY;
        rig.exec(&format!(
            "UPDATE library_user_track_marks SET changed_at = {} WHERE local_track_id = 't1';",
            re_removed_sec * 1_000
        ))
        .await;

        // Tick at T0 + 11 days: t1's clock resets to T0 + 11 days (NOT recycled!),
        // while t2 is past 10 days and moves to the recycle bin.
        let t11 = T0 + 11 * DAY;
        assert_eq!(recycle_unheld(t11, &rig.deps, &cancel).await.unwrap(), 1);
        assert!(f1.exists(), "re-removed t1 got a fresh grace period");
        assert!(!f2.exists(), "t2 moved to recycle bin");
        assert_eq!(rig.availability("t2").await, "missing");
        assert_eq!(rig.tracked_rows().await, vec![("t1".to_owned(), t11)]);

        // Put Back restores t2; availability trigger ensures no stale row survives.
        let removals = rig.deps.albums.album_removals("a1").expect("list removals");
        assert_eq!(removals.len(), 1);
        rig.deps
            .albums
            .put_back("a1", &removals[0].id, "admin")
            .expect("put back succeeds");
        assert!(f2.exists(), "t2 restored from recycle bin");
        assert_eq!(rig.availability("t2").await, "indexed");

        // Next tick at T0 + 12 days tracks t2 afresh at t12 (not due yet) and keeps t1 at t11.
        let t12 = T0 + 12 * DAY;
        assert_eq!(recycle_unheld(t12, &rig.deps, &cancel).await.unwrap(), 0);
        assert_eq!(
            rig.tracked_rows().await,
            vec![("t1".to_owned(), t11), ("t2".to_owned(), t12)]
        );

        // Turning off clears tracked rows immediately via clear_tracked_if_any.
        rig.set_auto_recycle(false, 10);
        assert_eq!(
            recycle_unheld(t12 + DAY, &rig.deps, &cancel).await.unwrap(),
            0
        );
        assert!(rig.tracked_rows().await.is_empty());

        // Re-enabling starts fresh; if an untouched whole-mode user joins concurrently,
        // HolderCheck::AnyHolder refuses recycling atomically!
        rig.set_auto_recycle(true, 10);
        assert_eq!(
            recycle_unheld(t12 + DAY, &rig.deps, &cancel).await.unwrap(),
            0
        );
        rig.seed_user("u-whole", "whole").await;
        let err = rig
            .deps
            .albums
            .recycle_songs("a1", &["t1".to_owned(), "t2".to_owned()], ACTOR)
            .unwrap_err();
        assert!(
            matches!(err, MutationError::Conflict(reason) if reason == OTHERS_HAVE_IT),
            "HolderCheck::AnyHolder must refuse when an untouched whole-mode account exists: {err:?}"
        );
        assert!(f1.exists() && f2.exists());
    }

    #[tokio::test]
    async fn whole_album_auto_recycle_preserves_held_downloads_and_watches() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u1", "own").await;
        rig.seed_album("a1", Some("rg-held")).await;
        let f1 = rig.seed_track("t1", "a1", "Band/Held/01.flac", 256).await;
        rig.exec(&format!(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('u1', 't1', 'removed', {}); \
         INSERT INTO wanted_watches \
           (release_group_mbid_lower, release_group_mbid, user_id, album_title, artist_name, kind, state, created_at, next_check_at) \
           VALUES ('rg-held', 'rg-held', 'u1', 'Held', 'Band', 'missing', 'stopped', 1, 1); \
         INSERT INTO acquire_held_entries \
           (id, user_id, origin, group_key, release_group_mbid, album_title, artist_name, state, created_at, expires_at) \
           VALUES (1, 'u1', 'download', 'rg-held', 'rg-held', 'Held', 'Band', 'held', 1, 9999999999);",
        T0 * 1_000
    ))
    .await;

        rig.set_auto_recycle(true, 5);
        let cancel = CancellationToken::new();
        assert_eq!(recycle_unheld(T0, &rig.deps, &cancel).await.unwrap(), 0);
        assert_eq!(
            recycle_unheld(T0 + 6 * DAY, &rig.deps, &cancel)
                .await
                .unwrap(),
            1
        );
        assert!(!f1.exists(), "whole-album auto-recycle moved file to bin");

        // Zero ALBUM_REMOVED durable jobs queued -> held downloads and watches untouched.
        let jobs: i64 = rig
            .db
            .db()
            .read("test.jobs", |conn| {
                Ok::<_, DbError>(conn.query_row(
                    "SELECT COUNT(*) FROM durable_jobs WHERE kind = ?1",
                    [ALBUM_REMOVED.name()],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(jobs, 0, "auto-recycle must never enqueue ALBUM_REMOVED");
        let held_state: String = rig
            .db
            .db()
            .read("test.held", |conn| {
                Ok::<_, DbError>(conn.query_row(
                    "SELECT state FROM acquire_held_entries WHERE id = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(held_state, "held");
    }

    #[tokio::test]
    async fn efficiency_disabled_steady_state_chunking_and_poison_album_pagination() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u1", "own").await;
        let cancel = CancellationToken::new();

        // Disabled fast-path: first tick checks empty table (0 writer turns) and sets flag;
        // second tick does zero DB work and 0 writer turns.
        let commits_before = *rig.db.db().commits().borrow();
        assert_eq!(recycle_unheld(T0, &rig.deps, &cancel).await.unwrap(), 0);
        assert_eq!(
            recycle_unheld(T0 + DAY, &rig.deps, &cancel).await.unwrap(),
            0
        );
        assert_eq!(
            *rig.db.db().commits().borrow(),
            commits_before,
            "disabled fast-path must execute zero writer turns"
        );

        // Chunking > 500 tracks (550 tracks) across bounded 500-row chunks.
        rig.seed_album("a-bulk", None).await;
        let mut batch = String::new();
        for i in 0..550 {
            let tid = format!("tb-{i:04}");
            batch.push_str(&format!(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
               album_title, album_title_folded, file_format, availability, ingest_source, \
               imported_at, membership_source) \
             VALUES ('{tid}', 'a-bulk', 'r1', '/no/{tid}.flac', 'bulk/{tid}.flac', 'h-{tid}', \
               100, 1, '100:1', '{tid}', '{tid}', 'a-bulk', 'a-bulk', 'flac', 'indexed', \
               'scan', 1, 'automatic'); \
             INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
               VALUES ('u1', '{tid}', 'removed', {});",
                T0 * 1_000
            ));
        }
        rig.exec(&batch).await;

        rig.set_auto_recycle(true, 30);
        let commits_before_upsert = *rig.db.db().commits().borrow();
        assert_eq!(recycle_unheld(T0, &rig.deps, &cancel).await.unwrap(), 0);
        let upsert_chunks = *rig.db.db().commits().borrow() - commits_before_upsert;
        assert_eq!(
            upsert_chunks, 2,
            "550 tracks must be written in exactly 2 bounded <=500-row chunks"
        );
        assert_eq!(rig.tracked_rows().await.len(), 550);

        // Steady-state enabled tick: zero writer turns!
        let steady_commits = *rig.db.db().commits().borrow();
        assert_eq!(
            recycle_unheld(T0 + DAY, &rig.deps, &cancel).await.unwrap(),
            0
        );
        assert_eq!(
            *rig.db.db().commits().borrow(),
            steady_commits,
            "steady-state enabled tick must execute zero writer turns"
        );

        // Chunked clear of > 500 rows drains completely.
        let cleared = clear_tracked_if_any(rig.db.db(), &cancel).await.unwrap();
        assert_eq!(cleared, 550);
        assert!(rig.tracked_rows().await.is_empty());

        // Keyset pagination advances past a poison album (root_id outside known roots -> Conflict)
        // and still recycles the next due album!
        rig.exec("DELETE FROM local_tracks WHERE local_album_id = 'a-bulk';")
            .await;
        rig.seed_album("a-poison", None).await;
        rig.exec(&format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
           path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
           album_title, album_title_folded, file_format, availability, ingest_source, \
           imported_at, membership_source) \
         VALUES ('t-poison', 'a-poison', 'missing-root', '/bad/p.flac', 'p.flac', 'h-p', \
           100, 1, '100:1', 'P', 'p', 'a-poison', 'a-poison', 'flac', 'indexed', \
           'scan', 1, 'automatic'); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('u1', 't-poison', 'removed', {});",
            (T0 - 45 * DAY) * 1_000
        ))
        .await;
        rig.seed_album("a-good", None).await;
        let good_file = rig
            .seed_track("t-good", "a-good", "Good/01.flac", 256)
            .await;
        rig.exec(&format!(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('u1', 't-good', 'removed', {});",
            (T0 - 45 * DAY) * 1_000
        ))
        .await;
        rig.exec(&format!(
            "INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) VALUES \
           ('t-poison', {}), ('t-good', {});",
            T0 - 40 * DAY,
            T0 - 35 * DAY
        ))
        .await;

        let recycled = recycle_unheld(T0, &rig.deps, &cancel).await.unwrap();
        assert_eq!(
            recycled, 1,
            "poison album must not starve sibling due album"
        );
        assert!(!good_file.exists());
        assert_eq!(rig.availability("t-good").await, "missing");
        assert_eq!(rig.availability("t-poison").await, "indexed");
    }

    #[tokio::test]
    async fn preview_counts_due_now_zero_when_off_and_whole_library_users() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u-own", "own").await;
        rig.seed_user("u-whole", "whole").await;
        rig.seed_album("a1", None).await;
        rig.seed_track("t1", "a1", "P/01.flac", 500).await;
        rig.seed_track("t2", "a1", "P/02.flac", 300).await;
        rig.exec(&format!(
        "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
           ('u-own', 't1', 'removed', {ts}), \
           ('u-whole', 't1', 'removed', {ts}), \
           ('u-own', 't2', 'removed', {ts}), \
           ('u-whole', 't2', 'removed', {ts}); \
         INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) VALUES \
           ('t1', {old}), ('t2', {fresh});",
        ts = T0 * 1_000,
        old = T0 - 40 * DAY,
        fresh = T0 - 5 * DAY
    ))
    .await;

        // When tracking is inactive, due_now_* is forced to 0 even if stale rows exist.
        let off = preview_unheld(rig.db.db(), T0, 30, false).await.unwrap();
        assert_eq!(off.unheld_tracks, 2);
        assert_eq!(off.unheld_albums, 1);
        assert_eq!(off.unheld_bytes, 800);
        assert_eq!(off.due_now_tracks, 0);
        assert_eq!(off.due_now_bytes, 0);
        assert_eq!(off.whole_library_users, 1);

        // When tracking is active, t1 (40d old) is due now at 30d while t2 (5d old) is not.
        let on = preview_unheld(rig.db.db(), T0, 30, true).await.unwrap();
        assert_eq!(on.unheld_tracks, 2);
        assert_eq!(on.due_now_tracks, 1);
        assert_eq!(on.due_now_bytes, 500);
        assert_eq!(on.whole_library_users, 1);
        let _ = Path::new(&rig.music);
    }

    #[tokio::test]
    async fn step4_mid_pass_disable_and_stale_reset() {
        let rig = UnheldRig::open().await;
        rig.seed_user("u1", "own").await;
        let cancel = CancellationToken::new();

        // Part A: Mid-pass disable during Step 4 stops before the second due album
        // and clears tracked clocks.
        rig.seed_album("a-first", None).await;
        rig.seed_album("a-second", None).await;
        let f_first = rig
            .seed_track("t-first", "a-first", "First/01.flac", 256)
            .await;
        let f_second = rig
            .seed_track("t-second", "a-second", "Second/01.flac", 256)
            .await;
        rig.exec(&format!(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES
               ('u1', 't-first', 'removed', {old_ms}),
               ('u1', 't-second', 'removed', {old_ms});
             INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) VALUES
               ('t-first', {first_since}),
               ('t-second', {second_since});",
            old_ms = (T0 - 45 * DAY) * 1_000,
            first_since = T0 - 40 * DAY,
            second_since = T0 - 35 * DAY
        ))
        .await;

        rig.set_auto_recycle(true, 30);
        let store_for_hook = rig.store.clone();
        rig.library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                let mut adv = store_for_hook
                    .get_masked::<AdvancedSettings>()
                    .map(|m| m.into_inner())
                    .unwrap_or_default();
                adv.unheld_songs_auto_recycle_enabled = false;
                store_for_hook
                    .save_secret_blocking(adv)
                    .expect("disable mid-pass");
            })),
        );
        let recycled = recycle_unheld(T0, &rig.deps, &cancel).await.unwrap();
        rig.library.publishing.set_publish_hooks(None, None);
        assert_eq!(recycled, 1, "first album finished, second album skipped");
        assert!(!f_first.exists(), "first album recycled before disable");
        assert!(
            f_second.exists(),
            "second album preserved after mid-pass disable"
        );
        assert_eq!(rig.availability("t-second").await, "indexed");
        assert!(
            rig.tracked_rows().await.is_empty(),
            "mid-pass disable clears tracked clocks"
        );

        // Part B: Step 4 stale_reset - between Step 2 and Step 4 for a second album,
        // `changed_at` jumps past `unheld_since`, so Step 4 resets the clock instead of recycling.
        rig.seed_album("a-trigger", None).await;
        rig.seed_album("a-stale", None).await;
        let f_trigger = rig
            .seed_track("t-trigger", "a-trigger", "Trigger/01.flac", 256)
            .await;
        let f_stale = rig
            .seed_track("t-stale", "a-stale", "Stale/01.flac", 256)
            .await;
        rig.exec(&format!(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES
               ('u1', 't-trigger', 'removed', {old_ms}),
               ('u1', 't-stale', 'removed', {old_ms});
             INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) VALUES
               ('t-trigger', {trigger_since}),
               ('t-stale', {stale_since});",
            old_ms = (T0 - 45 * DAY) * 1_000,
            trigger_since = T0 - 40 * DAY,
            stale_since = T0 - 35 * DAY
        ))
        .await;
        rig.set_auto_recycle(true, 30);

        let db_path = rig.db.path().to_path_buf();
        let bumped_ms = (T0 - 5 * DAY) * 1_000;
        rig.library.publishing.set_publish_hooks(
            None,
            Some(Box::new(move |_| {
                let conn = rusqlite::Connection::open(&db_path).expect("open db in hook");
                conn.busy_timeout(std::time::Duration::from_secs(5))
                    .expect("busy timeout");
                conn.execute(
                    "UPDATE library_user_track_marks SET changed_at = ?1 WHERE local_track_id = 't-stale'",
                    [bumped_ms],
                )
                .expect("bump changed_at between step 2 and step 4");
            })),
        );
        let recycled_b = recycle_unheld(T0, &rig.deps, &cancel).await.unwrap();
        rig.library.publishing.set_publish_hooks(None, None);
        assert_eq!(recycled_b, 1, "only trigger album recycled");
        assert!(!f_trigger.exists());
        assert!(f_stale.exists(), "stale_reset must not recycle t-stale");
        assert_eq!(rig.availability("t-stale").await, "indexed");
        let tracked = rig.tracked_rows().await;
        let stale_clock = tracked
            .iter()
            .find(|(id, _)| id == "t-stale")
            .map(|(_, since)| *since)
            .expect("t-stale remains tracked with refreshed clock");
        assert!(
            stale_clock >= T0,
            "Step 4 stale_reset must bump unheld_since >= T0, got {stale_clock}"
        );
    }
}
