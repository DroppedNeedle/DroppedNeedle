//! Shared harness, fixtures and assertion helpers for library journeys.

pub(super) use crate::common::Probe;
pub(super) use crate::common::library::TestSql as _;
pub(super) use crate::common::library::{
    ScriptedContrib, ScriptedIdentify, libraries_holding, library_asking, library_with,
};
pub(super) use crate::common::{ScratchDir, TestApp, closed_outbound, track_file};
pub(super) use axum::http::StatusCode;
pub(super) use droppedneedle::bootstrap::Port;
pub(super) use droppedneedle_catalog::collections::db::CollectionsDb;
pub(super) use droppedneedle_catalog::collections::store::play_marks::{MarkScope, PlayMarkStore};
pub(super) use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
pub(super) use droppedneedle_library::identify::models::{LocalAlbumFacts, RecallResult};
pub(super) use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;
pub(super) use droppedneedle_library::management::automatic::{SETTLE_SECONDS, Settle};
pub(super) use droppedneedle_library::management::models::ResultState;
pub(super) use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
pub(super) use droppedneedle_library::scan::SqliteScanStore;
pub(super) use droppedneedle_library::test_support::FakeProviders;
pub(super) use droppedneedle_library::wiring::LibrarySetup;
pub(super) use serde_json::{Value, json};
pub(super) use sha2::{Digest, Sha256};
pub(super) use std::cell::{Cell, RefCell};
pub(super) use std::collections::HashMap;
pub(super) use std::path::{Path, PathBuf};
pub(super) use std::sync::Arc;

/// The two tied editions the scripted recall offers. Real release MBIDs,
/// because choosing an edition checks the ID's shape.
pub(super) const REL_1: &str = "11111111-1111-4111-8111-111111111111";

pub(super) const REL_2: &str = "22222222-2222-4222-8222-222222222222";

/// The app for one journey, the provider scripts it answers from, and the
/// journey's own connections to its database.
pub(super) struct Rig {
    pub(super) app: TestApp,
    pub(super) identify: Arc<ScriptedIdentify>,
    pub(super) contrib: ScriptedContrib,
    pub(super) scan_store: SqliteScanStore,
    pub(super) identify_store: SqliteIdentifyStore,
    /// Per album, when the last identification job the journey accounted
    /// for ended.
    pub(super) settled_at: RefCell<HashMap<String, i64>>,
}

impl Rig {
    pub(super) async fn start(tag: &str) -> Self {
        Self::launch(tag, false).await
    }

    /// As [`Rig::start`], with the jobs table on a manual clock.
    pub(super) async fn start_hooked(tag: &str) -> Self {
        Self::launch(tag, true).await
    }

    pub(super) async fn launch(tag: &str, hooked: bool) -> Self {
        let identify = ScriptedIdentify::new();
        let contrib = ScriptedContrib::default();
        let mut outbound = closed_outbound();
        outbound.identify_providers = Port::given(identify.clone());
        outbound.contribution_providers = Port::given(contrib.providers());
        let app = if hooked {
            TestApp::start_hooked_with(tag, outbound).await
        } else {
            TestApp::start_with(tag, outbound).await
        };
        let db = droppedneedle_kernel::db::Db::open_for_tests(&app.config.library_db_path)
            .expect("database opens");
        Self {
            scan_store: SqliteScanStore::new(
                db.clone(),
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            identify_store: SqliteIdentifyStore::new(
                db,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            app,
            identify,
            contrib,
            settled_at: RefCell::default(),
        }
    }

    /// End the journey: the app stops as it does in production, and the
    /// harness fails the journey if a background loop held that up.
    pub(super) async fn stop(self) {
        self.app.stop().await;
    }

    /// Stop the app and build it again on the same data directory.
    pub(super) async fn restart(self) -> Self {
        Self {
            app: self.app.restart().await,
            ..self
        }
    }

    /// Hold identification still: its loop stops, so a job a scan queues
    /// and the artist and release lookups it makes when idle wait until
    /// [`Rig::release_identification`] or a restart.
    pub(super) async fn hold_identification(&self) {
        self.app
            .state()
            .jobs
            .supervisor()
            .cancel("library-identify", std::time::Duration::from_secs(10))
            .await;
    }

    /// Hold scans still: its loop stops, so a publish's dirty mark and scan
    /// wakeup wait until a restart.
    pub(super) async fn hold_scan(&self) {
        self.app
            .state()
            .jobs
            .supervisor()
            .cancel("library-scan", std::time::Duration::from_secs(10))
            .await;
    }

    /// Start identification's loop again as the library starts it; it
    /// takes the jobs that waited at once.
    pub(super) fn release_identification(&self) {
        let state = self.app.state();
        state
            .library_services
            .start_identification(state.jobs.supervisor())
            .expect("identification starts again");
    }

    /// Answer every recall with the release the first album asked about
    /// names in its tags. Set before a scan, it is in place whenever
    /// identification gets to the album, and later looks get the same
    /// answer whatever the files say by then.
    pub(super) fn recall_tagged(&self) {
        let first = std::sync::OnceLock::new();
        self.identify.recall_from(move |facts| RecallResult {
            releases: vec![first.get_or_init(|| tagged_from(facts)).clone()],
            ..RecallResult::default()
        });
    }

    /// Queue the album for identification again, as the owner. No route
    /// asks for one album by itself, so the journey calls the service.
    pub(super) async fn reidentify(&self, album: &str) {
        use droppedneedle_library::identify::models::IdentifyKind;
        let owner: String = self
            .app
            .db()
            .query_row(
                "SELECT id FROM auth_users WHERE role = 'admin'",
                [],
                |row| row.get(0),
            )
            .expect("owner");
        let setup = self.app.state().library_services.setup.clone();
        let album = album.to_owned();
        tokio::task::spawn_blocking(move || {
            enqueue_identify(&setup, &album, IdentifyKind::Manual, &owner);
        })
        .await
        .expect("enqueue joins");
    }

    /// Write the album's edition tags into its files as `headers`, the way
    /// the edition sheet does. Returns the album's tag-write path and the
    /// written job's id, for its undo.
    pub(super) async fn write_edition_tags(
        &self,
        headers: &[(&str, &str)],
        album: &str,
    ) -> (String, String) {
        let app = &self.app;
        // The music folder writes tags by hand with the Picard profile.
        let page = "/api/v3/settings/library-management";
        let (code, saved) = app.call("GET", page, headers, None).await;
        assert_eq!(code, StatusCode::OK, "{saved}");
        let mut settings = saved.clone();
        settings
            .as_object_mut()
            .expect("settings")
            .remove("settings_revision");
        settings["root_assignments"] = json!([{
            "root_id": "music",
            "profile_id": droppedneedle_library::management::settings::TAG_FILES_ONLY_PROFILE_ID,
            "enabled": false,
            "overrides": {"metadata_enabled": true},
        }]);
        let (code, body) = app
            .call(
                "PUT",
                page,
                headers,
                Some(json!({
                    "settings": settings,
                    "expected_settings_revision": saved["settings_revision"],
                })),
            )
            .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let edition = format!("/api/v3/library/albums/{album}/edition");
        let status = edition_status(app, headers, &edition).await;
        let release = self
            .identify_store
            .album_identity(album)
            .unwrap()
            .and_then(|identity| identity.release_mbid)
            .expect("an edition");
        let tags = format!("{edition}/tags");
        let (code, queued) = app
            .call(
                "POST",
                &tags,
                headers,
                Some(json!({
                    "release_mbid": release,
                    "expected_identity_revision": status["identity_revision"],
                })),
            )
            .await;
        assert_eq!(code, StatusCode::OK, "{queued}");
        let job = queued["job_id"].as_str().expect("job id").to_owned();
        let planned = settled_tag_write(app, headers, &format!("{tags}/{job}")).await;
        assert!(
            planned["files"]
                .as_array()
                .expect("files")
                .iter()
                .all(|file| file["blocked"].is_null()),
            "{planned}"
        );
        write_planned(
            app,
            headers,
            &format!("{tags}/{job}"),
            &queued["preview_token"],
        )
        .await;
        (tags, job)
    }

    /// The owner chooses `REL_1` as the album's edition.
    pub(super) async fn choose_first_edition(&self, album: &str) {
        let auth = self.app.login_admin().await;
        let headers = [("authorization", auth.as_str())];
        let body = edition_choice_body(&self.app, &headers, album, REL_1).await;
        let (status, body) = self
            .app
            .call(
                "PUT",
                &format!("/api/v3/library/albums/{album}/edition"),
                &headers,
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Wait until the album has no identification job open, and check that
    /// exactly `jobs` of its jobs ended since the journey last asked. Jobs
    /// of other albums are not counted.
    pub(super) async fn identified(&self, album: &str, jobs: i64) {
        let since = self.settled_at.borrow().get(album).copied().unwrap_or(0);
        let db = self.app.db();
        let (ended, latest) = self
            .app
            .until("the album's identification settles", || {
                let (open, ended, latest): (i64, i64, i64) = db
                    .query_row(
                        "SELECT COALESCE(SUM(state IN ('queued', 'running')), 0), \
                         COALESCE(SUM(state NOT IN ('queued', 'running') AND updated_at > ?1), 0), \
                         COALESCE(MAX(updated_at), 0) FROM library_identify_jobs \
                         WHERE local_album_id = ?2",
                        rusqlite::params![since, album],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .expect("identify queue reads");
                async move { (open == 0 && ended >= jobs).then_some((ended, latest)) }
            })
            .await;
        assert_eq!(ended, jobs, "identification jobs that ran");
        self.settled_at
            .borrow_mut()
            .insert(album.to_owned(), latest);
    }

    /// Wait until the album has no identification job open.
    pub(super) async fn identification_idle(&self, album: &str) {
        let db = self.app.db();
        self.app
            .until("the album's identification is idle", || {
                let open: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM library_identify_jobs \
                         WHERE local_album_id = ?1 AND state IN ('queued', 'running')",
                        [album],
                        |row| row.get(0),
                    )
                    .expect("identify queue reads");
                async move { (open == 0).then_some(()) }
            })
            .await;
    }

    /// Wait until the app is done with the edition a person chose for the
    /// album. Approving a candidate that names only a release queues the
    /// placing of the album's files for the operations loop. When it gets
    /// there it places them, or keeps the choice and says why they are not
    /// on it, and either way moves the catalog revision: a preview sealed
    /// before then is stale. A tag write asked for before then is refused
    /// with the message a person sees, so a journey waits here before it
    /// writes.
    pub(super) async fn edition_settled(&self, album: &str) {
        let db = self.app.db();
        self.app
            .until("the chosen edition is placed or kept unplaced", || {
                let waiting: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM library_edition_remap_queue \
                         WHERE local_album_id = ?1",
                        [album],
                        |row| row.get(0),
                    )
                    .expect("remap queue reads");
                async move { (waiting == 0).then_some(()) }
            })
            .await;
    }
}

pub(super) fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library")
}

/// Copy one committed fixture into a sandbox root. The fixture dir is
/// only ever read; the sandbox copy is the scan target.
pub(super) fn plant(root: &Path, relative: &str, fixture: &str) -> PathBuf {
    let dest = root.join(relative);
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join(fixture), &dest).expect("copy fixture");
    dest
}

/// Byte-level snapshot of a root for the purity pin: relative path
/// to (size, mtime_ns, sha256), matching the scan briefs. mtime is
/// pinned because a writer that "restores" content still moves it.
pub(super) fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<String, (u64, i64, String)> {
    let mut snapshot = std::collections::BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).expect("read sandbox dir");
        for entry in entries {
            let entry = entry.expect("sandbox entry");
            let path = entry.path();
            if entry.file_type().expect("file type").is_dir() {
                stack.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .expect("sandbox prefix")
                .to_string_lossy()
                .into_owned();
            // Publisher metadata lives under the hidden prefix; the
            // purity pin covers media files only.
            if relative
                .split('/')
                .any(|part| part.starts_with(".droppedneedle-management-"))
            {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read sandbox file");
            let meta = std::fs::metadata(&path).expect("stat sandbox file");
            let mtime_ns = droppedneedle_library::scan::mtime_ns_from_metadata(&meta);
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let hex: String = hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            snapshot.insert(relative, (bytes.len() as u64, mtime_ns, hex));
        }
    }
    snapshot
}

/// Drive supervisor ticks until no run is current (cap 100).
pub(super) async fn drain_scans(library: &LibrarySetup) {
    library.scans.scan_startup_recovery().await;
    for _ in 0..100 {
        library.scans.supervisor_tick().await;
        if library.coordinator.current().is_empty() {
            break;
        }
    }
    assert!(
        library.coordinator.current().is_empty(),
        "scans drain to idle"
    );
}

/// Two release groups that fit the album's files equally well, built
/// from the facts identification reads: the attempt must file an
/// ambiguous review, never guess. Both answer to the release MBID the
/// files carry (as if MusicBrainz had folded it into each), so the
/// album id cannot pick one.
pub(super) fn ambiguous_recall(store: &SqliteIdentifyStore, album_id: &str) -> RecallResult {
    ambiguous_from(&store.album_facts(album_id).unwrap().expect("album facts"))
}

/// [`ambiguous_recall`] for the album identification is asking about.
pub(super) fn ambiguous_from(facts: &LocalAlbumFacts) -> RecallResult {
    let tagged: Vec<String> = facts
        .tracks
        .iter()
        .filter_map(|track| track.release_mbid.clone())
        .filter(|mbid| mbid != REL_1 && mbid != REL_2)
        .collect();
    let release = |group: &str, id: &str| Release {
        id: id.to_owned(),
        release_group_id: group.to_owned(),
        title: facts.title.clone(),
        artists: vec![CreditedArtist {
            id: "artist-1".to_owned(),
            name: facts.album_artist_name.clone(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: facts
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: track
                    .release_track_mbid
                    .clone()
                    .unwrap_or_else(|| format!("{id}-rt-{index}")),
                recording_id: track
                    .recording_mbid
                    .clone()
                    .unwrap_or_else(|| format!("rec-{index}")),
                title: track.title.clone(),
                artists: Vec::new(),
                disc: track.disc_number.max(1),
                position: track.track_number,
                absolute_position: index as u32 + 1,
                length_ms: track.duration_secs.map(|seconds| seconds * 1000),
            })
            .collect(),
        old_ids: tagged.clone(),
        ..Release::default()
    };
    RecallResult {
        releases: vec![release("rg-1", REL_1), release("rg-2", REL_2)],
        ..RecallResult::default()
    }
}

/// Read an edition's tag write until it is planned, written or failed.
pub(super) async fn settled_tag_write(app: &TestApp, headers: &[(&str, &str)], uri: &str) -> Value {
    app.until("the tag write settles", || async move {
        let (status, body) = app.call("GET", uri, headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        matches!(body["step"].as_str(), Some("ready" | "done" | "failed")).then_some(body)
    })
    .await
}

/// Apply a planned tag write as `headers` and wait until it is written.
pub(super) async fn write_planned(
    app: &TestApp,
    headers: &[(&str, &str)],
    uri: &str,
    token: &Value,
) {
    let planned = settled_tag_write(app, headers, uri).await;
    assert_eq!(planned["step"], json!("ready"), "{planned}");
    assert_eq!(planned["ready_to_apply"], json!(true), "{planned}");
    let (status, body) = app
        .call(
            "POST",
            &format!("{uri}/apply"),
            headers,
            Some(json!({
                "preview_token": token,
                "expected_row_revision": planned["row_revision"],
                "idempotency_key": format!("apply-{uri}"),
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let written = settled_tag_write(app, headers, uri).await;
    assert_eq!(written["step"], json!("done"), "{written}");
}

/// The identification card of the activity feed, shown while albums wait.
pub(super) fn identification_card(activity: &Value) -> Option<&Value> {
    activity["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["kind"] == json!("identification"))
}

/// A library test's scratch folder, the MusicBrainz answers its library
/// identifies with, and the outside sources Library Management plans with
/// (none unless the test scripts them). Derefs to the folder.
pub(super) struct Scratch {
    pub(super) dir: ScratchDir,
    pub(super) identify: Arc<FakeProviders>,
    pub(super) enrichment:
        Option<Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort>>,
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.dir
    }
}

/// A bare library bundle over a migrated scratch database, with its
/// music folder (not yet a root).
pub(super) async fn bare_library(tag: &str) -> (Scratch, LibrarySetup, PathBuf) {
    bare_library_with(tag, None).await
}

/// As [`bare_library`], with Library Management planning through
/// `enrichment`.
pub(super) async fn bare_library_with(
    tag: &str,
    enrichment: Option<Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort>>,
) -> (Scratch, LibrarySetup, PathBuf) {
    bare_library_at(
        tag,
        enrichment,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .await
}

/// As [`bare_library_with`], with the platform on `clock`.
pub(super) async fn bare_library_at(
    tag: &str,
    enrichment: Option<Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort>>,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
) -> (Scratch, LibrarySetup, PathBuf) {
    let scratch = Scratch {
        dir: ScratchDir::new(tag),
        identify: Arc::new(FakeProviders::default()),
        enrichment,
    };
    crate::common::migrated_db(&scratch.join("app.db"));
    let library = open_library_on(&scratch, clock).await;
    let music = scratch.join("music");
    (scratch, library, music)
}

/// A library bundle over the database and settings in `scratch`, as a
/// restart would build it.
pub(super) async fn open_library(scratch: &Scratch) -> LibrarySetup {
    open_library_on(scratch, Arc::new(droppedneedle_kernel::clock::SystemClock)).await
}

/// As [`open_library`], with the platform on `clock`.
pub(super) async fn open_library_on(
    scratch: &Scratch,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
) -> LibrarySetup {
    let config = Arc::new(
        ConfigStore::scratch(
            scratch,
            Crypto::from_key_bytes(&[7u8; 32]).expect("test key"),
        )
        .expect("config opens"),
    );
    let db = droppedneedle_kernel::db::Db::open_for_tests(&scratch.join("app.db"))
        .expect("database opens");
    // The database is `app.db`, so the undo folder sits beside it as it
    // does beside a server's database.
    let mut app_config = droppedneedle_kernel::config::AppConfig::with_root(0, scratch);
    app_config.library_db_path = scratch.join("app.db");
    let platform = crate::common::TestPlatform::on(&db, scratch)
        .settings(config)
        .config(app_config)
        .clock(clock)
        .build()
        .await;
    library_with(
        &platform,
        scratch.identify.clone(),
        scratch.enrichment.clone(),
    )
}

/// Add `music` as the only root and scan it.
pub(super) async fn add_music_root(library: &LibrarySetup, music: &Path) {
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            music.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("root adds");
    drain_scans(library).await;
}

/// Scan every root again and wait for it.
pub(super) async fn rescan(library: &LibrarySetup) {
    use droppedneedle_library::scan::{ScanKind, ScanRequest, ScanTrigger};
    let registry = library.core.live_registry();
    library
        .coordinator
        .request_run(&ScanRequest {
            kind: ScanKind::Incremental,
            trigger: ScanTrigger::Manual,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        })
        .expect("scan requested");
    drain_scans(library).await;
}

/// The track's row revision now, which a removal sends back.
pub(super) fn seen_track(library: &LibrarySetup, track: &str) -> i64 {
    library
        .scan_store
        .db()
        .query_i64(&format!(
            "SELECT row_revision FROM local_tracks WHERE id = '{track}'"
        ))
        .expect("track revision reads")
}

/// The album's identity revision as its edition status shows it, which an
/// edition action sends back.
pub(super) fn shown_revision(library: &LibrarySetup, album: &str) -> i64 {
    crate::common::library::operations(library)
        .edition_status(album)
        .expect("edition status reads")
        .map_or(0, |status| status.identity_revision)
}

/// A person chooses `rel-1` as the album's edition.
pub(super) async fn choose_first_edition(library: &LibrarySetup, album: &str) {
    crate::common::library::operations(library)
        .choose_edition(
            album,
            REL_1,
            shown_revision(library, album),
            Some("curator"),
            false,
        )
        .await
        .expect("edition chosen");
}

/// Preview and apply one managed write; returns the bundle id.
pub(super) fn publish_one(
    library: &LibrarySetup,
    kind: droppedneedle_library::publish::planner::PlanKind,
    album: &str,
    rel_path: &str,
    dest_rel: Option<&str>,
    updates: &[(&str, &str)],
) -> String {
    use droppedneedle_library::publish::session::PreviewItemInput;
    let sealed = library
        .publishing
        .plan_preview(
            kind,
            album,
            vec![PreviewItemInput {
                root_id: "music".to_owned(),
                rel_path: rel_path.to_owned(),
                dest_rel: dest_rel.map(str::to_owned),
                managed_updates: updates
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), vec![(*value).to_owned()]))
                    .collect(),
            }],
        )
        .expect("preview seals");
    library
        .publishing
        .apply_preview(&sealed.token, None)
        .expect("apply publishes")
        .bundle_id
}

/// The release the planted files name, built from their own tags so every
/// id agrees.
pub(super) fn tagged_release(store: &SqliteIdentifyStore, album_id: &str) -> Release {
    tagged_from(&store.album_facts(album_id).unwrap().expect("album facts"))
}

/// [`tagged_release`] for the album identification is asking about.
pub(super) fn tagged_from(facts: &LocalAlbumFacts) -> Release {
    let first = &facts.tracks[0];
    Release {
        id: first.release_mbid.clone().expect("tagged release"),
        release_group_id: first.release_group_mbid.clone().expect("tagged group"),
        title: facts.title.clone(),
        artists: vec![CreditedArtist {
            id: "a74b1b7f-71a5-4011-9441-d0b5e4122711".to_owned(),
            name: facts.album_artist_name.clone(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: facts
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("release-track-{index}"),
                recording_id: track.recording_mbid.clone().expect("tagged recording"),
                title: track.title.clone(),
                artists: Vec::new(),
                disc: track.disc_number.max(1),
                position: track.track_number,
                absolute_position: index as u32 + 1,
                length_ms: track.duration_secs.map(|seconds| seconds * 1000),
            })
            .collect(),
        ..Release::default()
    }
}

/// One track identity row as `(recording, release, release track, disc,
/// position, decision source)`.
pub(super) type TrackRow = (
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    String,
);

pub(super) fn add_admin(library: &LibrarySetup) {
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
}

pub(super) fn availability_of(conn: &rusqlite::Connection, track: &str) -> String {
    conn.query_row(
        "SELECT availability FROM local_tracks WHERE id = ?1",
        [track],
        |row| row.get(0),
    )
    .expect("track row")
}

pub(super) fn no_hidden_files(dir: &Path) -> bool {
    walk_files(dir).iter().all(|path| {
        path.file_name().is_some_and(|name| {
            !name
                .to_string_lossy()
                .starts_with(".droppedneedle-management-")
        })
    })
}

/// The album's "leave unmanaged" as the album page reads it.
pub(super) async fn management_hold(app: &TestApp, headers: &[(&str, &str)], album: &str) -> Value {
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/albums/{album}"),
            headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["management_hold"].clone()
}

/// Leave the album unmanaged by a person's own hand, as the album page
/// would have it.
/// Leave the album `?1` unmanaged, by the admin's hand.
pub(super) const EXCLUDE_BY_HAND: &str = "INSERT INTO library_management_exclusions (local_album_id, \
     reason, excluded_by_user_id, excluded_at) \
     SELECT ?1, 'manual', id, 5 FROM auth_users WHERE role = 'admin' LIMIT 1";

pub(super) fn exclude_by_hand(db: &rusqlite::Connection, album: &str) {
    db.execute(EXCLUDE_BY_HAND, [album])
        .expect("album left unmanaged");
}

pub(super) fn catalog_actions(db: &rusqlite::Connection, album: &str, kind: &str) -> i64 {
    db.query_row(
        "SELECT COUNT(*) FROM library_catalog_actions \
         WHERE local_album_id = ?1 AND action_kind = ?2",
        [album, kind],
        |row| row.get(0),
    )
    .expect("actions read")
}

pub(super) fn active_manifest(db: &rusqlite::Connection, album: &str) -> Option<String> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT manifest_id FROM library_custom_edition_active WHERE local_album_id = ?1",
        [album],
        |row| row.get(0),
    )
    .optional()
    .expect("active manifest reads")
}

/// A two-file album in `music`, identified as the release its tags name.
/// Returns the album and that release.
pub(super) async fn identified_album(rig: &Rig, music: &Path, folder: &str) -> (String, Release) {
    plant(music, &format!("{folder}/01.flac"), "flac_full_01.flac");
    plant(music, &format!("{folder}/02.flac"), "flac_full_02.flac");
    rig.recall_tagged();
    rig.app.add_library_folder("music", music).await;
    let track_id = rig
        .scan_store
        .track_at("music", &format!("{folder}/01.flac"))
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track_id)
        .unwrap()
        .expect("album");
    let fit = tagged_release(&rig.identify_store, &album);
    rig.identified(&album, 1).await;
    (album, fit)
}

pub(super) async fn edition_status(
    app: &TestApp,
    headers: &[(&str, &str)],
    edition: &str,
) -> Value {
    let (status, body) = app.call("GET", edition, headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The `identity_revision` the album's edition status shows, which an
/// edition action sends back.
pub(super) async fn edition_revision(app: &TestApp, headers: &[(&str, &str)], album: &str) -> i64 {
    let edition = format!("/api/v3/library/albums/{album}/edition");
    edition_status(app, headers, &edition).await["identity_revision"]
        .as_i64()
        .expect("identity revision")
}

/// Turn automatic management on for the `music` folder the way the
/// settings page does: a dry run, then its confirmation. `custom_editions`
/// lets it manage custom editions by itself too.
pub(super) async fn activate_automatic_folder(
    app: &TestApp,
    headers: &[(&str, &str)],
    custom_editions: bool,
) {
    let (status, mut settings) = app
        .call("GET", "/api/v3/settings/library-management", headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    let revision = settings["settings_revision"]
        .as_str()
        .expect("settings revision")
        .to_owned();
    if let Some(fields) = settings.as_object_mut() {
        fields.remove("settings_revision");
    }
    let assignments = settings["root_assignments"]
        .as_array_mut()
        .expect("root assignments");
    match assignments
        .iter_mut()
        .find(|assignment| assignment["root_id"] == json!("music"))
    {
        Some(assignment) => {
            assignment["enabled"] = json!(true);
            assignment["automatic_scan_discovered"] = json!(true);
            assignment["automatic_custom_editions"] = json!(custom_editions);
        }
        None => assignments.push(json!({
            "root_id": "music",
            "profile_id": droppedneedle_library::management::settings::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
            "enabled": true,
            "automatic_scan_discovered": true,
            "automatic_custom_editions": custom_editions,
        })),
    }
    let (status, roots) = app
        .call("GET", "/api/v3/settings/library", headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{roots}");
    let (status, dry_run) = app
        .call(
            "POST",
            "/api/v3/settings/library-management/activation-previews",
            headers,
            Some(json!({
                "root_id": "music",
                "settings": settings,
                "expected_settings_revision": revision,
                "expected_policy_revision": roots["policy_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dry_run}");
    let job = dry_run["job_id"].as_str().expect("dry run job").to_owned();
    let detail = format!("/api/v3/settings/library-management/activation-previews/{job}");
    let detail = detail.as_str();
    app.until("the dry run is ready", || async move {
        let (status, body) = app.call("GET", detail, headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (body["ready_for_confirmation"] == json!(true)).then_some(())
    })
    .await;
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/settings/library-management/activation-confirmations",
            headers,
            Some(json!({
                "settings": settings,
                "proofs": [{
                    "root_id": "music",
                    "job_id": job,
                    "preview_token": dry_run["preview_token"],
                }],
                "expected_settings_revision": revision,
                "confirmation": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Run one Library Management worker step off the async runtime.
/// One look by the automatic worker, on the blocking pool as in
/// production (it may wait for MusicBrainz).
pub(super) async fn automatic_next(library: &LibrarySetup) -> bool {
    let management = droppedneedle_library::management::service::Management::new(library);
    tokio::task::spawn_blocking(move || management.automatic_next())
        .await
        .expect("worker joins")
        .expect("automatic step")
}

pub(super) async fn management_step(library: &LibrarySetup) -> bool {
    let management = droppedneedle_library::management::service::Management::new(library);
    tokio::task::spawn_blocking(move || management.run_next("test-worker"))
        .await
        .expect("worker joins")
        .expect("worker step runs")
}

/// Make a ready preview and apply it; returns the job id once the worker
/// wrote it.
pub(super) async fn management_run(
    library: &LibrarySetup,
    request: droppedneedle_library::management::service::PreviewRequest,
) -> String {
    use droppedneedle_library::management::service::Management;
    let management = Management::new(library);
    let handle = management
        .create_preview(request, "admin")
        .expect("preview queued");
    assert!(management_step(library).await, "planning runs");
    let detail = management.detail(&handle.job_id).expect("detail");
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);
    management
        .apply(
            &handle.job_id,
            apply_request(
                handle.preview_token,
                detail.job.row_revision,
                format!("apply-{}", handle.job_id),
            ),
            "admin",
        )
        .expect("apply queued");
    assert!(management_step(library).await, "apply runs");
    let applied = management.detail(&handle.job_id).expect("detail");
    assert_eq!(applied.job.state.as_str(), "succeeded");
    handle.job_id
}

/// The album a track belongs to, as the reads API serves it.
pub(super) async fn track_album(app: &TestApp, headers: &[(&str, &str)], track: &str) -> String {
    let (status, body) = app
        .call("GET", "/api/v3/library/tracks?limit=200", headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .expect("tracks")
        .iter()
        .find(|row| row["id"] == json!(track))
        .and_then(|row| row["album_id"].as_str())
        .expect("album id")
        .to_owned()
}

/// Apply a ready preview from its handle and run the worker once.
pub(super) async fn management_apply(
    library: &LibrarySetup,
    handle: &droppedneedle_library::management::models::PreviewHandle,
) -> droppedneedle_library::management::models::JobDetail {
    use droppedneedle_library::management::service::Management;
    let management = Management::new(library);
    let detail = management.detail(&handle.job_id).expect("detail");
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);
    let job = management
        .apply(
            &handle.job_id,
            apply_request(
                handle.preview_token.clone(),
                detail.job.row_revision,
                format!("apply-{}", handle.job_id),
            ),
            "admin",
        )
        .expect("apply queued");
    // Other queued work may go first; run the worker until this job ends.
    let mut state = job.state.as_str().to_owned();
    for _ in 0..5 {
        if !matches!(state.as_str(), "queued" | "running") {
            break;
        }
        if !management_step(library).await {
            let results = management
                .results(&handle.job_id, -1, 50, None, false)
                .expect("results");
            panic!(
                "apply stuck at {state}: {:?}",
                results
                    .items
                    .iter()
                    .map(|item| (item.work_state, item.failure.clone()))
                    .collect::<Vec<_>>()
            );
        }
        state = management
            .detail(&handle.job_id)
            .expect("detail")
            .job
            .state
            .as_str()
            .to_owned();
    }
    management.detail(&handle.job_id).expect("detail")
}

/// A library whose `music` folder is managed by the Picard-style profile
/// without asking, once [`ManagedLibrary::activate`] has confirmed a dry
/// run for it.
pub(super) struct ManagedLibrary {
    pub(super) scratch: Scratch,
    pub(super) library: LibrarySetup,
    pub(super) music: PathBuf,
    /// Albums added so far.
    pub(super) albums: Cell<u32>,
}

impl ManagedLibrary {
    /// An empty library with its settings saved; `configure` changes the
    /// profile before anything pins it.
    pub(super) async fn start(
        tag: &str,
        configure: impl Fn(
            &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
        ),
    ) -> Self {
        Self::start_with(tag, configure, None).await
    }

    /// As [`Self::start`], planning through the scripted outside sources.
    pub(super) async fn scripted(
        tag: &str,
        configure: impl Fn(
            &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
        ),
        enrichment: Arc<droppedneedle_library::test_support::ScriptedEnrichment>,
    ) -> Self {
        Self::start_with(tag, configure, Some(enrichment)).await
    }

    pub(super) async fn start_with(
        tag: &str,
        configure: impl Fn(
            &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
        ),
        enrichment: Option<Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort>>,
    ) -> Self {
        Self::start_on(
            tag,
            configure,
            enrichment,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
        .await
    }

    /// As [`Self::start_with`], with the platform on `clock`.
    pub(super) async fn start_on(
        tag: &str,
        configure: impl Fn(
            &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
        ),
        enrichment: Option<Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort>>,
        clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    ) -> Self {
        use droppedneedle_library::management::settings as lm;
        let (scratch, library, music) = bare_library_at(tag, enrichment, clock).await;
        std::fs::create_dir_all(&music).expect("music folder");
        add_music_root(&library, &music).await;
        library
            .scan_store
            .db()
            .run_sql(
                "INSERT INTO auth_users (id, display_name, role, created_at) \
                 VALUES ('admin', 'Admin', 'admin', 0)",
            )
            .expect("admin row");
        save_management_settings(&library, |settings| {
            for profile in settings
                .profiles
                .iter_mut()
                .filter(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
            {
                configure(profile);
            }
        });
        Self {
            scratch,
            library,
            music,
            albums: Cell::new(0),
        }
    }

    pub(super) async fn identify_with(&self, recall: RecallResult) {
        identify_with(&self.library, &self.scratch.identify, recall).await;
    }

    pub(super) async fn identify_unmatched(&self) {
        self.identify_with(RecallResult::default()).await;
    }

    pub(super) async fn identify_and_drain(&self, recall: RecallResult) {
        identify_and_drain(&self.library, &self.scratch.identify, recall).await;
    }

    pub(super) fn preview_request(
        &self,
        kind: droppedneedle_library::management::models::SelectionKind,
        ids: Vec<String>,
        key: impl Into<String>,
    ) -> droppedneedle_library::management::service::PreviewRequest {
        preview_request_on(
            &self.library,
            kind,
            ids,
            Some(
                droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID.to_owned(),
            ),
            key,
        )
    }

    pub(super) fn db(&self) -> rusqlite::Connection {
        droppedneedle_kernel::db::open_connection(&self.scratch.to_path_buf().join("app.db"))
            .expect("db opens")
    }

    pub(super) fn management(&self) -> droppedneedle_library::management::service::Management {
        droppedneedle_library::management::service::Management::new(&self.library)
    }

    pub(super) fn settings_revision(&self) -> String {
        settings_revision_on(&self.library)
    }

    /// Plant `tracks` copies of the fixture as one album in `folder`,
    /// scan, identify it and confirm the match. Returns the album and its
    /// tracks in order.
    pub(super) async fn add_album(&self, folder: &str, tracks: usize) -> (String, Vec<String>) {
        self.add_album_from(folder, &vec!["management_full.flac"; tracks], |_| {})
            .await
    }

    /// Plant `tracks` copies of the fixture as one album in `folder` under a
    /// chosen library root, scan, identify it and confirm the match.
    pub(super) async fn add_album_in_root(
        &self,
        root_id: &str,
        root_dir: &Path,
        folder: &str,
        tracks: usize,
    ) -> (String, Vec<String>) {
        self.add_album_in_root_from(
            root_id,
            root_dir,
            folder,
            &vec!["management_full.flac"; tracks],
            |_| {},
        )
        .await
    }

    /// [`Self::add_album`] from these fixtures, one track each, with the
    /// editions changed by `edition` before the match is confirmed.
    pub(super) async fn add_album_from(
        &self,
        folder: &str,
        fixtures: &[&str],
        edition: impl Fn(&mut Release),
    ) -> (String, Vec<String>) {
        self.add_album_in_root_from("music", &self.music, folder, fixtures, edition)
            .await
    }

    /// [`Self::add_album_from`] into an explicit root id and directory.
    pub(super) async fn add_album_in_root_from(
        &self,
        root_id: &str,
        root_dir: &Path,
        folder: &str,
        fixtures: &[&str],
        edition: impl Fn(&mut Release),
    ) -> (String, Vec<String>) {
        use droppedneedle_library::tags::TagField;
        use droppedneedle_library::tags::save::TagEdit;
        use droppedneedle_library::test_support::save_tags;
        let nth = self.albums.replace(self.albums.get() + 1);
        let mut relative = Vec::new();
        for (index, fixture) in fixtures.iter().enumerate() {
            let number = index + 1;
            let extension = Path::new(fixture)
                .extension()
                .and_then(|extension| extension.to_str())
                .expect("fixture extension");
            let rel = format!("{folder}/{number:02}.{extension}");
            let file = plant(root_dir, &rel, fixture);
            // Its own title, so no two files are named alike.
            let mut edits = vec![TagEdit::verbatim(
                TagField::Title,
                vec![format!("{folder} {number}")],
            )];
            // Every album after the first is an album of its own, not
            // another copy of the fixture's.
            if nth > 0 {
                edits.extend([
                    TagEdit::verbatim(TagField::Album, vec![folder.to_owned()]),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                ]);
            }
            if number > 1 {
                edits.extend([
                    TagEdit::verbatim(TagField::TrackNumber, vec![number.to_string()]),
                    TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                ]);
            }
            save_tags(&file, &edits).expect("track retagged");
            relative.push(rel);
        }
        self.index_album_in_root(root_id, nth, &relative, edition)
            .await
    }

    /// The fixture planted byte for byte, never retagged, as the only file
    /// of the first album, so it keeps the fixture's release and track ids.
    pub(super) async fn add_untouched_album(
        &self,
        folder: &str,
        fixture: &str,
    ) -> (String, Vec<String>) {
        let nth = self.albums.replace(self.albums.get() + 1);
        assert_eq!(nth, 0, "only the first album keeps the fixture's ids");
        let extension = Path::new(fixture)
            .extension()
            .and_then(|extension| extension.to_str())
            .expect("fixture extension");
        let rel = format!("{folder}/01.{extension}");
        plant(&self.music, &rel, fixture);
        self.index_album(nth, &[rel], |_| {}).await
    }

    /// Scan the `nth` album's planted files, identify the album and
    /// confirm the match.
    pub(super) async fn index_album(
        &self,
        nth: u32,
        relative: &[String],
        edition: impl Fn(&mut Release),
    ) -> (String, Vec<String>) {
        self.index_album_in_root("music", nth, relative, edition)
            .await
    }

    /// [`Self::index_album`] for an explicit root id.
    pub(super) async fn index_album_in_root(
        &self,
        root_id: &str,
        nth: u32,
        relative: &[String],
        edition: impl Fn(&mut Release),
    ) -> (String, Vec<String>) {
        rescan(&self.library).await;
        let ids: Vec<String> = relative
            .iter()
            .map(|rel| {
                self.library
                    .scan_store
                    .track_at(root_id, rel)
                    .unwrap()
                    .expect("track indexed")
            })
            .collect();
        let album = self
            .library
            .scan_store
            .album_for_track(&ids[0])
            .unwrap()
            .expect("album");
        // The first album gets `REL_1` and `REL_2`. Every later one gets
        // editions of its own, or all would be named from one release.
        let mut recall = ambiguous_recall(&self.library.identify_store, &album);
        if nth > 0 {
            for (edition, release) in recall.releases.iter_mut().enumerate() {
                release.id = format!("{nth:08x}-{edition:04x}-4111-8111-111111111111");
                release.release_group_id = format!("rg-{nth}-{edition}");
            }
        }
        recall.releases.iter_mut().for_each(&edition);
        self.scratch.identify.set_recall(recall);
        assert_eq!(self.library.identification.identify_tick().await, 1);
        crate::common::library::operations(&self.library)
            .confirm_match(&album, shown_revision(&self.library, &album), "admin")
            .expect("match confirmed");
        (album, ids)
    }

    /// Turn automatic management on for the folder: a dry run, confirmed.
    pub(super) async fn activate(&self) {
        use droppedneedle_library::management::activation::{ActivationConfirm, ActivationProof};
        let (dry_run, proposed) = self.dry_run("dry-run", |_| {}).await;
        self.management()
            .confirm_activation(
                ActivationConfirm {
                    settings: proposed,
                    proofs: vec![ActivationProof {
                        root_id: "music".to_owned(),
                        job_id: dry_run.job_id,
                        preview_token: dry_run.preview_token,
                    }],
                    preflight_proofs: Vec::new(),
                    expected_settings_revision: self.settings_revision(),
                    confirmation: true,
                    organize_existing: false,
                },
                "admin",
            )
            .expect("activation confirmed");
    }

    /// A planned dry run for turning automatic management on for the
    /// folder, with the settings `change` made, and those settings.
    pub(super) async fn dry_run(
        &self,
        key: &str,
        change: impl Fn(&mut droppedneedle_kernel::runtime_config::sections::LibraryManagement),
    ) -> (
        droppedneedle_library::management::models::PreviewHandle,
        droppedneedle_kernel::runtime_config::sections::LibraryManagement,
    ) {
        use droppedneedle_kernel::runtime_config::sections::{
            LibraryManagement, LibraryManagementRootAssignment,
        };
        use droppedneedle_library::management::activation::ActivationRequest;
        let management = self.management();
        // Identification queued the albums while nothing was automatic
        // yet; the worker looks and drops them.
        while automatic_next(&self.library).await {}
        let mut proposed = self
            .library
            .settings
            .store()
            .get::<LibraryManagement>()
            .expect("settings read");
        match proposed
            .root_assignments
            .iter_mut()
            .find(|assignment| assignment.root_id == "music")
        {
            Some(assignment) => {
                assignment.enabled = true;
                assignment.automatic_scan_discovered = true;
            }
            None => proposed
                .root_assignments
                .push(LibraryManagementRootAssignment {
                    root_id: "music".to_owned(),
                    profile_id: Some(
                        droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID
                            .to_owned(),
                    ),
                    enabled: true,
                    automatic_scan_discovered: true,
                    ..Default::default()
                }),
        }
        change(&mut proposed);
        let dry_run = management
            .create_activation(
                ActivationRequest {
                    root_id: "music".to_owned(),
                    settings: proposed.clone(),
                    expected_settings_revision: self.settings_revision(),
                    expected_policy_revision: self
                        .library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    idempotency_key: Some(key.to_owned()),
                },
                "admin",
            )
            .expect("dry run");
        assert!(
            management_step(&self.library).await,
            "dry run planning runs"
        );
        (dry_run, proposed)
    }

    /// Have automatic management look at the album now, and run whatever
    /// it starts to the end.
    pub(super) async fn look(&self, album: &str) {
        self.library
            .identification
            .queue_automatic_management(album);
        self.worker_looks().await;
    }

    /// Let the worker look at every waiting album and finish its runs.
    pub(super) async fn worker_looks(&self) {
        while automatic_next(&self.library).await {}
        while management_step(&self.library).await {}
    }

    /// Where the track's file is now.
    pub(super) fn path(&self, track: &str) -> PathBuf {
        let rel: String = self
            .db()
            .query_row(
                "SELECT relative_path FROM local_tracks WHERE id = ?1",
                [track],
                |row| row.get(0),
            )
            .expect("track path");
        self.music.join(rel)
    }

    /// The bytes the app recorded for the track's file.
    pub(super) fn recorded(&self, track: &str) -> Option<String> {
        self.db()
            .query_row(
                "SELECT written_sha256 FROM library_track_management_state \
                 WHERE local_track_id = ?1",
                [track],
                |row| row.get(0),
            )
            .unwrap_or(None)
    }

    /// The automatic runs so far, oldest first: state and terminal code.
    pub(super) fn automatic_runs(&self) -> Vec<(String, Option<String>)> {
        let (history, _) = self
            .management()
            .history(Default::default())
            .expect("history");
        history
            .iter()
            .rev()
            .filter(|item| item.origin == "scan_discovered")
            .map(|item| {
                (
                    item.job.state.as_str().to_owned(),
                    item.job.terminal_code.clone(),
                )
            })
            .collect()
    }
}

pub(super) fn file_sha256(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::fs::read(path).expect("file reads"));
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl ManagedLibrary {
    /// Why the app stepped back from the album, if it did.
    pub(super) fn mark(&self, album: &str) -> Option<String> {
        use rusqlite::OptionalExtension as _;
        self.db()
            .query_row(
                "SELECT cause FROM library_album_takeovers WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .optional()
            .expect("mark reads")
    }

    pub(super) fn count(&self, sql: &str) -> i64 {
        self.db()
            .query_row(sql, [], |row| row.get(0))
            .expect("count reads")
    }

    /// Change the track's file from outside the app, then scan.
    pub(super) async fn edit_outside(
        &self,
        track: &str,
        edit: droppedneedle_library::tags::TagEdit,
    ) {
        droppedneedle_library::test_support::save_tags(&self.path(track), &[edit])
            .expect("retagged outside the app");
        rescan(&self.library).await;
    }

    /// A person's preview with the folder's profile, planned.
    pub(super) async fn preview(
        &self,
        kind: droppedneedle_library::management::models::SelectionKind,
        ids: &[&str],
        key: &str,
    ) -> (
        droppedneedle_library::management::models::PreviewHandle,
        Vec<droppedneedle_library::management::models::PlannedItem>,
    ) {
        self.preview_with(kind, ids, key, false).await
    }

    /// [`Self::preview`], planning albums already organized too when
    /// `include_organized` says so.
    pub(super) async fn preview_with(
        &self,
        kind: droppedneedle_library::management::models::SelectionKind,
        ids: &[&str],
        key: &str,
        include_organized: bool,
    ) -> (
        droppedneedle_library::management::models::PreviewHandle,
        Vec<droppedneedle_library::management::models::PlannedItem>,
    ) {
        self.preview_as(kind, ids, key, |request| {
            request.include_organized = include_organized;
        })
        .await
    }

    /// [`Self::preview`], with the request changed by `change` first.
    pub(super) async fn preview_as(
        &self,
        kind: droppedneedle_library::management::models::SelectionKind,
        ids: &[&str],
        key: &str,
        change: impl FnOnce(&mut droppedneedle_library::management::service::PreviewRequest),
    ) -> (
        droppedneedle_library::management::models::PreviewHandle,
        Vec<droppedneedle_library::management::models::PlannedItem>,
    ) {
        let management = self.management();
        let mut request =
            self.preview_request(kind, ids.iter().map(|id| (*id).to_owned()).collect(), key);
        change(&mut request);
        let handle = management
            .create_preview(request, "admin")
            .expect("preview queued");
        assert!(management_step(&self.library).await, "planning runs");
        let items = management
            .items(&handle.job_id, -1, 100, &Default::default())
            .expect("items")
            .items;
        (handle, items)
    }
}

pub(super) fn title_edit(value: &str) -> droppedneedle_library::tags::TagEdit {
    droppedneedle_library::tags::TagEdit::verbatim(
        droppedneedle_library::tags::TagField::Title,
        vec![value.to_owned()],
    )
}

impl ManagedLibrary {
    /// Change the stored Library Management settings, then read them as
    /// the settings page does, which migrates and stores them.
    pub(super) fn edit_settings(
        &self,
        change: impl Fn(&mut droppedneedle_kernel::runtime_config::sections::LibraryManagement),
    ) {
        use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
        use droppedneedle_library::management::settings as lm;
        let store = self.library.settings.store();
        let mut settings = store.get::<LibraryManagement>().expect("settings read");
        change(&mut settings);
        store.save_blocking(settings).expect("settings saved");
        lm::service::LibraryManagementService::new(Arc::new(store.clone()))
            .get_settings()
            .expect("settings normalized");
    }

    /// A person's preview of one album with the folder's profile and
    /// `overrides`, planned.
    pub(super) async fn preview_overridden(
        &self,
        album: &str,
        key: &str,
        overrides: droppedneedle_kernel::runtime_config::sections::LibraryManagementRootOverrides,
    ) -> (
        droppedneedle_library::management::models::PreviewHandle,
        Vec<droppedneedle_library::management::models::PlannedItem>,
    ) {
        use droppedneedle_library::management::models::SelectionKind;
        self.preview_as(SelectionKind::Albums, &[album], key, |request| {
            request.overrides = Some(overrides);
        })
        .await
    }
}

/// The MP3 fixture's main text frames as a clean pure ID3v2.3 tag over its
/// audio, written to `path`. Multi-valued `TXXX` frames from the v2.4 fixture
/// are collapsed to single values so the resulting file is genuinely pure
/// ID3v2.3 (`id3_lands_as_v23 == true`).
pub(super) fn clean_v23_mp3(path: &Path) -> String {
    use crate::library_tags::{id3_frames, id3_strings, id3v23_raw, mp3_audio_tail};
    const KEPT: &[&str] = &["TIT2", "TPE1", "TALB", "TPE2", "TRCK", "TPOS", "TXXX"];
    let source = fixtures_dir().join("management_full.mp3");
    let frames: Vec<(String, Vec<u8>)> = id3_frames(&source)
        .1
        .into_iter()
        .filter(|(id, _)| KEPT.contains(&id.as_str()))
        .map(|(id, payload)| {
            let parts = id3_strings(&payload);
            let encoded: Vec<String> = if id == "TXXX" {
                match parts.split_first() {
                    Some((desc, values)) if values.len() > 1 => {
                        vec![desc.clone(), values.join("/")]
                    }
                    _ => parts,
                }
            } else if parts.len() > 1 {
                vec![parts.join("/")]
            } else {
                parts
            };
            let mut utf16 = vec![1];
            for text in encoded {
                utf16.extend_from_slice(&[0xFF, 0xFE]);
                for unit in text.encode_utf16() {
                    utf16.extend_from_slice(&unit.to_le_bytes());
                }
                utf16.extend_from_slice(&[0, 0]);
            }
            (id, utf16)
        })
        .collect();
    let mut refs: Vec<(&str, &[u8])> = frames
        .iter()
        .map(|(id, payload)| (id.as_str(), payload.as_slice()))
        .collect();
    refs.push(("TYER", b"\x002024"));
    let mut bytes = id3v23_raw(&refs);
    bytes.extend_from_slice(mp3_audio_tail(
        &std::fs::read(&source).expect("fixture reads"),
    ));
    std::fs::write(path, bytes).expect("v2.3 file written");
    assert!(
        droppedneedle_library::tags::save::id3_lands_as_v23(track_file(path))
            .expect("v2.3 inspection"),
        "clean_v23_mp3 must produce a pure ID3v2.3 file"
    );
    path.to_string_lossy().into_owned()
}

/// A field's values read from the file's bytes, in its format's home.
pub(super) fn native_values(
    path: &Path,
    field: droppedneedle_library::tags::TagField,
) -> Vec<String> {
    use crate::library_tags::{
        id3_comments, id3_text_values, id3_txxx_values, mp4_freeform, mp4_text, vorbis_key_values,
    };
    use droppedneedle_library::tags::fields::{Id3Target, Mp4Target};
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .expect("extension");
    let id3 = |target: Id3Target| match target {
        Id3Target::Text(id) => id3_text_values(path, id),
        Id3Target::User(description) => id3_txxx_values(path, description),
        Id3Target::Comment => id3_comments(path)
            .into_iter()
            .filter(|(_, description, _)| description.is_empty())
            .map(|(_, _, text)| text)
            .collect(),
        other => panic!("no byte reader for {other:?}"),
    };
    match extension {
        "flac" | "ogg" | "opus" => vorbis_key_values(path, field.vorbis_keys()[0]),
        "mp3" => {
            let v23 = std::fs::read(path).expect("file reads")[3] == 3;
            id3(field.id3(v23))
        }
        "m4a" => match field.mp4().expect("an MP4 home") {
            Mp4Target::Text(kind) => mp4_text(path, &kind),
            Mp4Target::Freeform(name) => mp4_freeform(path, name),
            other => panic!("no byte reader for {other:?}"),
        },
        other => panic!("no byte reader for {other}"),
    }
}

impl ManagedLibrary {
    /// Retag every one of `tracks` to the album `title` outside the app,
    /// then scan.
    pub(super) async fn rename_outside(&self, tracks: &[String], title: &str) {
        use droppedneedle_library::tags::{TagEdit, TagField};
        use droppedneedle_library::test_support::save_tags;
        for track in tracks {
            save_tags(
                &self.path(track),
                &[TagEdit::verbatim(TagField::Album, vec![title.to_owned()])],
            )
            .expect("retagged outside the app");
        }
        rescan(&self.library).await;
    }

    /// The album the track row is on, whether its file is there or not.
    pub(super) fn album_of(&self, track: &str) -> String {
        self.db()
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [track],
                |row| row.get(0),
            )
            .expect("track row")
    }

    /// Whether the album waits for the worker with a scan's stamp that it
    /// was followed across a retag.
    pub(super) fn stamped(&self, album: &str) -> bool {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM library_management_automatic_queue \
                 WHERE local_album_id = ?1 AND retag_followed_at IS NOT NULL",
                [album],
                |row| row.get::<_, i64>(0),
            )
            .expect("stamp reads")
            == 1
    }
}

impl ManagedLibrary {
    /// The track's path inside the music folder.
    pub(super) fn relative(&self, track: &str) -> String {
        self.db()
            .query_row(
                "SELECT relative_path FROM local_tracks WHERE id = ?1",
                [track],
                |row| row.get(0),
            )
            .expect("track path")
    }

    /// Rename the track's file in the app, as the album page does: a move
    /// with no tag values.
    pub(super) fn rename_in_app(&self, album: &str, track: &str, dest_rel: &str) {
        publish_one(
            &self.library,
            droppedneedle_library::publish::planner::PlanKind::Move,
            album,
            &self.relative(track),
            Some(dest_rel),
            &[],
        );
        assert!(self.path(track).ends_with(dest_rel));
    }

    /// Change the folder's rules for when it manages albums by itself.
    pub(super) fn set_automatic(&self, scan_discovered: bool, acquisitions: bool) {
        use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
        let mut settings = self
            .library
            .settings
            .store()
            .get::<LibraryManagement>()
            .expect("settings read");
        for assignment in settings
            .root_assignments
            .iter_mut()
            .filter(|assignment| assignment.root_id == "music")
        {
            assignment.automatic_scan_discovered = scan_discovered;
            assignment.automatic_acquisitions = acquisitions;
        }
        self.library
            .settings
            .store()
            .save_blocking(settings)
            .expect("settings saved");
    }

    /// A person's preview with the folder's profile, planned and applied.
    pub(super) async fn apply(
        &self,
        kind: droppedneedle_library::management::models::SelectionKind,
        ids: &[&str],
        key: &str,
    ) -> String {
        management_run(
            &self.library,
            self.preview_request(kind, ids.iter().map(|id| (*id).to_owned()).collect(), key),
        )
        .await
    }
}

impl ManagedLibrary {
    /// A person's restore-originals preview of whole albums, planned.
    pub(super) async fn restore_preview(
        &self,
        ids: &[&str],
        key: &str,
    ) -> Vec<droppedneedle_library::management::models::PlannedItem> {
        let management = self.management();
        let handle = management
            .create_restore_preview(
                restore_request_on(
                    &self.library,
                    ids.iter().map(|id| (*id).to_owned()).collect(),
                    key,
                ),
                "admin",
            )
            .expect("restore preview queued");
        assert!(management_step(&self.library).await, "planning runs");
        management
            .items(&handle.job_id, -1, 100, &Default::default())
            .expect("items")
            .items
    }
}

/// Every file below `dir`.
pub(super) fn walk_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// One release, `REL_1`, with a track for each title among the files (a
/// second copy of a file adds none), numbered as the files are. Its
/// release tracks are `rt-<track number>`.
pub(super) fn one_track_per_title(facts: &LocalAlbumFacts) -> RecallResult {
    let mut seen = std::collections::BTreeSet::new();
    let tracks = facts
        .tracks
        .iter()
        .filter(|track| seen.insert(track.title.clone()))
        .enumerate()
        .map(|(index, track)| ReleaseTrack {
            isrcs: Vec::new(),
            genres: Vec::new(),
            id: format!("rt-{}", track.track_number),
            recording_id: track
                .recording_mbid
                .clone()
                .unwrap_or_else(|| format!("rec-{}", track.track_number)),
            title: track.title.clone(),
            artists: Vec::new(),
            disc: track.disc_number.max(1),
            position: track.track_number,
            absolute_position: index as u32 + 1,
            length_ms: track.duration_secs.map(|seconds| seconds * 1000),
        })
        .collect();
    RecallResult {
        releases: vec![Release {
            id: REL_1.to_owned(),
            release_group_id: "rg-1".to_owned(),
            title: facts.title.clone(),
            artists: vec![CreditedArtist {
                id: "artist-1".to_owned(),
                name: facts.album_artist_name.clone(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            }],
            tracks,
            ..Release::default()
        }],
        ..RecallResult::default()
    }
}

/// An album's identity row as a person's choice reads it: source,
/// release, chooser, when it was chosen and its revision.
pub(super) type ChoiceRow = (String, Option<String>, Option<String>, f64, i64);

pub(super) fn choice_row(db: &rusqlite::Connection, album: &str) -> ChoiceRow {
    db.query_row(
        "SELECT decision_source, release_mbid, selected_by_user_id, selected_at, row_revision \
         FROM local_album_external_identities WHERE local_album_id = ?1",
        [album],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .expect("identity row")
}

/// A track's placement: release, release track and revision.
pub(super) fn placement(
    db: &rusqlite::Connection,
    track: &str,
) -> (Option<String>, Option<String>, i64) {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT release_mbid, release_track_mbid, row_revision \
         FROM local_track_external_identities WHERE local_track_id = ?1",
        [track],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .expect("placement reads")
    .unwrap_or((None, None, 0))
}

pub(super) fn scratch_db(scratch: &Scratch) -> rusqlite::Connection {
    droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens")
}

/// Queue the album's files for `REL_1` with `origin`.
pub(super) fn queue_remap_row(library: &LibrarySetup, album: &str, origin: &str) {
    library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, \
             queued_at, origin) VALUES ('{album}', '{REL_1}', 1, '{origin}');"
        ))
        .expect("remap queued");
}

/// Answer MusicBrainz with `recall` and run the remap worker once.
pub(super) async fn remap_once(
    library: &LibrarySetup,
    identify: &FakeProviders,
    recall: RecallResult,
) {
    identify.set_recall(recall);
    assert!(
        crate::common::library::operations(library)
            .remap_next()
            .await
            .expect("remap step"),
        "a queued row was handled"
    );
}

/// The album's remap row, as (origin, attempts), if any.
pub(super) fn remap_row(db: &rusqlite::Connection, album: &str) -> Option<(String, i64)> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT origin, attempts FROM library_edition_remap_queue WHERE local_album_id = ?1",
        [album],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .expect("queue reads")
}

/// The album's match state reason, if any.
pub(super) fn match_state(db: &rusqlite::Connection, album: &str) -> Option<String> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
        [album],
        |row| row.get(0),
    )
    .optional()
    .expect("state reads")
}

/// The album's files as MusicBrainz would offer them for `REL_1`.
pub(super) fn fitting_release(library: &LibrarySetup, album: &str) -> RecallResult {
    one_track_per_title(
        &library
            .identify_store
            .album_facts(album)
            .unwrap()
            .expect("facts"),
    )
}

/// An album of `count` tracks scanned into a library with no app around
/// it, `album/01.flac` onwards, each with its own title and number.
/// Returns the scratch folder, the library, the music folder, the album
/// and its tracks.
pub(super) async fn album_at_rest(
    tag: &str,
    count: usize,
) -> (Scratch, LibrarySetup, PathBuf, String, Vec<String>) {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library(tag).await;
    // Every file's release group id is cleared: the fixtures' would name
    // another album than the one the tests script.
    for number in 1..=count {
        let fixture = if number == 1 {
            "flac_full_01.flac"
        } else {
            "flac_full_02.flac"
        };
        let file = plant(&music, &format!("album/{number:02}.flac"), fixture);
        let mut edits = vec![TagEdit::verbatim(
            TagField::MusicBrainzReleaseGroupId,
            Vec::new(),
        )];
        if number > 2 {
            edits.extend([
                TagEdit::verbatim(TagField::Title, vec![format!("Track {number}")]),
                TagEdit::verbatim(TagField::TrackNumber, vec![number.to_string()]),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ]);
        }
        save_tags(&file, &edits).expect("track tagged");
    }
    add_music_root(&library, &music).await;
    let tracks: Vec<String> = (1..=count)
        .map(|number| {
            library
                .scan_store
                .track_at("music", &format!("album/{number:02}.flac"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = library
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    (scratch, library, music, album, tracks)
}

/// The album row a track is on, whether its file is there or not.
pub(super) fn album_row(db: &rusqlite::Connection, track: &str) -> String {
    db.query_row(
        "SELECT local_album_id FROM local_tracks WHERE id = ?1",
        [track],
        |row| row.get(0),
    )
    .expect("track row")
}

pub(super) fn indexed_at(library: &LibrarySetup, relative: &str) -> String {
    library
        .scan_store
        .track_at("music", relative)
        .unwrap()
        .expect("track indexed")
}

/// People with these ids, so their library rows have accounts.
pub(super) fn people(ids: &[&str]) -> String {
    ids.iter()
        .map(|id| {
            format!(
                "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
                 VALUES ('{id}', '{id}', 'user', 1);"
            )
        })
        .collect()
}

/// What people made on one track: plays, stars, playlist entries,
/// bookmarks, saved queue entries and track overrides.
pub(super) fn holdings(db: &rusqlite::Connection, track: &str) -> [i64; 6] {
    [
        "SELECT COUNT(*) FROM library_play_history WHERE local_track_id = ?1",
        "SELECT COUNT(*) FROM catalog_user_favorites WHERE item_kind = 'track' AND item_id = ?1",
        "SELECT COUNT(*) FROM catalog_playlist_tracks WHERE library_file_id = ?1 \
         AND track_source_id = ?1",
        "SELECT COUNT(*) FROM compat_bookmarks WHERE file_id = ?1",
        "SELECT COUNT(*) FROM compat_play_queue_items WHERE file_id = ?1",
        "SELECT COUNT(*) FROM library_management_overrides WHERE local_track_id = ?1",
    ]
    .map(|sql| {
        db.query_row(sql, [track], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    })
}

pub(super) fn continuations(db: &rusqlite::Connection) -> i64 {
    db.query_row(
        "SELECT COUNT(*) FROM library_catalog_actions WHERE action_kind = 'continue_tracks'",
        [],
        |row| row.get(0),
    )
    .expect("actions read")
}

/// An album's history as the route sends it to `caller`.
pub(super) fn album_history(library: &LibrarySetup, album: &str, caller: &str) -> Value {
    use droppedneedle_library::http::history::album_history_view;
    let view = album_history_view(&crate::common::library::operations(library), album, caller)
        .expect("history reads");
    serde_json::to_value(view).expect("history serialises")
}

pub(super) fn retired_into(db: &rusqlite::Connection, album: &str) -> Option<String> {
    db.query_row(
        "SELECT retired_into_album_id FROM local_albums WHERE id = ?1",
        [album],
        |row| row.get(0),
    )
    .expect("album row")
}

impl ManagedLibrary {
    /// Retag every one of `tracks` outside the app to the album "Retagged"
    /// with its MusicBrainz ids removed, rename each into `retagged/`, and
    /// scan. Returns the new rows, in order.
    pub(super) async fn retag_without_ids(&self, tracks: &[String]) -> Vec<String> {
        let moved = self.retag_into(tracks, "Retagged", "retagged");
        rescan(&self.library).await;
        moved
            .iter()
            .map(|path| indexed_at(&self.library, path))
            .collect()
    }

    /// MusicBrainz offering `album`'s files as the one edition `like` is
    /// matched to, each track under the release track id of `like`'s track
    /// of the same title, and identification run until it is idle.
    pub(super) async fn identify_as(&self, album: &str, like: &str) {
        let db = self.db();
        let (release, group): (String, String) = db
            .query_row(
                "SELECT release_mbid, release_group_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [like],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("edition");
        let mut recall = fitting_release(&self.library, album);
        let edition = &mut recall.releases[0];
        edition.id = release;
        edition.release_group_id = group;
        for track in &mut edition.tracks {
            (track.id, track.recording_id) = db
                .query_row(
                    "SELECT i.release_track_mbid, i.recording_mbid FROM local_tracks t \
                     JOIN local_track_external_identities i ON i.local_track_id = t.id \
                     WHERE t.local_album_id = ?1 AND t.title = ?2",
                    [like, &track.title],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("the old album's track");
        }
        self.scratch.identify.set_recall(recall);
        while self.library.identification.identify_tick().await > 0 {}
    }
}

/// The row's path and when it went missing.
pub(super) fn where_gone(db: &rusqlite::Connection, track: &str) -> (String, String, Option<f64>) {
    db.query_row(
        "SELECT relative_path, availability, missing_at FROM local_tracks WHERE id = ?1",
        [track],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("track row")
}

impl ManagedLibrary {
    /// Retag every one of `tracks` outside the app to the album `title`
    /// with its MusicBrainz ids removed, and rename each into `folder`.
    /// Returns the new paths, in order. Nothing is scanned.
    pub(super) fn retag_into(&self, tracks: &[String], title: &str, folder: &str) -> Vec<String> {
        use droppedneedle_library::tags::{TagEdit, TagField};
        use droppedneedle_library::test_support::save_tags;
        let mut moved = Vec::new();
        for (index, track) in tracks.iter().enumerate() {
            let from = self.path(track);
            let mut edits = vec![TagEdit::verbatim(TagField::Album, vec![title.to_owned()])];
            edits.extend(
                [
                    TagField::MusicBrainzReleaseId,
                    TagField::MusicBrainzReleaseGroupId,
                    TagField::MusicBrainzReleaseTrackId,
                    TagField::MusicBrainzRecordingId,
                ]
                .map(|field| TagEdit::verbatim(field, Vec::new())),
            );
            save_tags(&from, &edits).expect("retagged outside the app");
            let to = format!("{folder}/{:02}.flac", index + 1);
            let dest = self.music.join(&to);
            std::fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
            std::fs::rename(&from, &dest).expect("renamed outside the app");
            moved.push(to);
        }
        moved
    }

    /// The skip codes automatic management lists, by album.
    pub(super) fn skipped_codes(&self) -> Vec<(String, String)> {
        self.management()
            .automatic_skipped(50)
            .expect("skipped")
            .into_iter()
            .map(|album| (album.album_id, album.reason.code))
            .collect()
    }

    /// How many runs were made for the album.
    pub(super) fn runs_for(&self, album: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM library_management_job_snapshots s \
                 WHERE EXISTS (SELECT 1 FROM json_each(s.selection_json, '$.ids') \
                   WHERE value = ?1)",
                [album],
                |row| row.get(0),
            )
            .expect("runs read")
    }

    /// Folders a scan holds back.
    pub(super) fn held_scopes(&self) -> Vec<(String, String, i64)> {
        self.db()
            .prepare(
                "SELECT root_id, relative_path, held_at FROM library_scan_held_scopes \
                 ORDER BY root_id, relative_path",
            )
            .expect("held scopes")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("held scopes")
            .collect::<rusqlite::Result<_>>()
            .expect("held scopes")
    }

    /// Whether the latest scan held the whole music folder back.
    pub(super) fn latest_scan_held_back(&self) -> bool {
        self.count(
            "SELECT COUNT(*) FROM library_scan_failures WHERE run_id = \
             (SELECT id FROM library_scan_runs ORDER BY started_at DESC LIMIT 1) \
             AND root_id = 'music' AND relative_path = '.' \
             AND failure_code = 'MASS_MISSING_GUARD'",
        ) > 0
    }
}

impl ManagedLibrary {
    /// Make the album's match the app's own, as automatic identification
    /// leaves it.
    pub(super) fn match_by_the_app(&self, album: &str) {
        let db = self.db();
        db.execute(
            "UPDATE local_album_external_identities SET decision_source = 'automatic', \
             selected_by_user_id = NULL WHERE local_album_id = ?1",
            [album],
        )
        .expect("the app's own match");
        db.execute(
            "UPDATE local_track_external_identities SET decision_source = 'automatic' \
             WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            [album],
        )
        .expect("the app's own match");
    }
}

/// The album's pending reviews, as (reason, candidates).
pub(super) fn pending_reviews(db: &rusqlite::Connection, album: &str) -> Vec<(String, String)> {
    db.prepare(
        "SELECT reason_code, candidates_json FROM library_identify_reviews \
         WHERE local_album_id = ?1 AND state = 'pending'",
    )
    .expect("reviews query")
    .query_map([album], |row| Ok((row.get(0)?, row.get(1)?)))
    .expect("reviews read")
    .collect::<Result<_, _>>()
    .expect("reviews rows")
}

/// One recording's credits from a recorded MusicBrainz answer, by its
/// release-track id.
pub(super) fn probe_credits(
    fixture: &str,
    track_id: &str,
) -> droppedneedle_library::matching::model::RecordingRelations {
    retyped_credits(fixture, track_id, &[])
}

/// [`probe_credits`] with the relationships listed as `(artist, recorded
/// type, new type)` retyped in the JSON first: a type the recordings
/// lack, made from a recorded shape.
pub(super) fn retyped_credits(
    fixture: &str,
    track_id: &str,
    retype: &[(&str, &str, &str)],
) -> droppedneedle_library::matching::model::RecordingRelations {
    fn retype_in(value: &mut Value, retype: &[(&str, &str, &str)]) {
        match value {
            Value::Object(map) => {
                let artist = map
                    .get("artist")
                    .and_then(|artist| artist.get("name"))
                    .and_then(Value::as_str);
                let kind = map.get("type").and_then(Value::as_str);
                if let Some((_, _, to)) = retype
                    .iter()
                    .find(|(name, from, _)| Some(*name) == artist && Some(*from) == kind)
                {
                    map.insert("type".to_owned(), Value::from(*to));
                }
                map.values_mut().for_each(|child| retype_in(child, retype));
            }
            Value::Array(items) => items.iter_mut().for_each(|item| retype_in(item, retype)),
            _ => {}
        }
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/musicbrainz")
        .join(fixture);
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(path).expect("probe reads")).expect("probe parses");
    retype_in(&mut value, retype);
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(value).expect("probe decodes");
    droppedneedle_library::identify::sources::relations_from_wire(&wire, 0)
        .tracks
        .remove(track_id)
        .expect("the probe has the track")
}

/// Gould's piano on Beethoven's concerto (composer, conductor, performer,
/// work).
pub(super) fn concerto_credits() -> droppedneedle_library::matching::model::RecordingRelations {
    probe_credits(
        "release_relations_classical.json",
        "ed4f20f0-61cf-439d-9c64-1d9acb043cbb",
    )
}

/// A remix of "Alejandro" (producer, remixer, composer, lyricist, work).
pub(super) fn remix_credits() -> droppedneedle_library::matching::model::RecordingRelations {
    probe_credits(
        "release_relations_pop.json",
        "aa235c36-5662-3709-ab97-06a1b4757d7e",
    )
}

/// A remix of "Telephone" (remixer, the work's writers), its two vocals
/// retyped to an engineer and a mix credit.
pub(super) fn engineered_credits() -> droppedneedle_library::matching::model::RecordingRelations {
    retyped_credits(
        "release_relations_pop.json",
        "bb546d4a-8eb4-3fec-b554-667a448ff053",
        &[
            ("Beyoncé", "vocal", "engineer"),
            ("Lady Gaga", "vocal", "mix"),
        ],
    )
}

impl ManagedLibrary {
    /// Credits MusicBrainz answers for the album's edition: `pick` gives
    /// the probe credits for the n-th file, moved onto that file's
    /// release track and recording.
    pub(super) fn scripted_credits(
        &self,
        tracks: &[String],
        pick: impl Fn(usize) -> droppedneedle_library::matching::model::RecordingRelations,
    ) -> droppedneedle_library::matching::model::ReleaseRelations {
        let store = &self.library.identify_store;
        let mut relations = droppedneedle_library::matching::model::ReleaseRelations {
            version: droppedneedle_library::matching::model::RELATIONS_VERSION,
            ..Default::default()
        };
        for (index, track) in tracks.iter().enumerate() {
            let identity = store.track_identity(track).unwrap().expect("track mapped");
            let mut credits = pick(index);
            credits.recording_id = identity.recording_mbid.expect("recording");
            relations
                .tracks
                .insert(identity.release_track_mbid.expect("release track"), credits);
        }
        relations
    }
}

impl ManagedLibrary {
    /// Take both AcoustID tags off the tracks' files from outside the app.
    pub(super) async fn strip_acoustid(&self, tracks: &[String]) {
        use droppedneedle_library::tags::{TagEdit, TagField};
        use droppedneedle_library::test_support::save_tags;
        for track in tracks {
            save_tags(
                &self.path(track),
                &[
                    TagEdit::verbatim(TagField::AcoustIdId, Vec::new()),
                    TagEdit::verbatim(TagField::AcoustIdFingerprint, Vec::new()),
                ],
            )
            .expect("AcoustID tags taken off");
        }
        rescan(&self.library).await;
    }
}

/// A print kept as identification keeps one: for the file as it is on
/// disk now, with a real length (the fixtures are shorter than a second,
/// and a print of zero seconds is never looked up).
pub(super) const SEEDED_PRINT: &str = "AQADtEqyPIuWIMwP_Qjl5HA949FhVUdwB4cO40c8";

impl ManagedLibrary {
    pub(super) fn seed_print(&self, track: &str, revision: Option<&str>) {
        use droppedneedle_library::scan::revision::{exact_stat_revision, mtime_ns_from_metadata};
        let meta = std::fs::symlink_metadata(self.path(track)).expect("file stat");
        let on_disk = exact_stat_revision(meta.len(), mtime_ns_from_metadata(&meta));
        self.library
            .identify_store
            .save_fingerprint(track, revision.unwrap_or(&on_disk), SEEDED_PRINT, 218, true)
            .unwrap();
    }

    pub(super) fn recording(&self, track: &str) -> String {
        self.library
            .identify_store
            .track_identity(track)
            .unwrap()
            .and_then(|mapping| mapping.recording_mbid)
            .expect("track mapped to a recording")
    }
}

/// The edition a curator chose for the albums [`ManagedLibrary::chosen_with_ids`]
/// builds. Its tracks are `rt-N` with the recordings `rec-N`.
pub(super) const CHOSEN_REL: &str = "33333333-3333-4333-8333-333333333333";

/// [`CHOSEN_REL`]'s document, with `count` tracks on one disc.
pub(super) fn chosen_release(count: u32) -> Release {
    Release {
        id: CHOSEN_REL.to_owned(),
        release_group_id: "rg-chosen".to_owned(),
        title: "Chosen".to_owned(),
        artists: vec![CreditedArtist {
            id: "artist-1".to_owned(),
            name: "Chosen Artist".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: (1..=count)
            .map(|n| ReleaseTrack {
                id: format!("rt-{n}"),
                recording_id: format!("rec-{n}"),
                title: format!("Chosen {n}"),
                disc: 1,
                position: n,
                absolute_position: n,
                ..ReleaseTrack::default()
            })
            .collect(),
        ..Release::default()
    }
}

/// The edition's ids, as MusicBrainz tools write them, on track `n`.
pub(super) fn chosen_ids(n: usize) -> Vec<droppedneedle_library::tags::TagEdit> {
    use droppedneedle_library::tags::{TagEdit, TagField};
    vec![
        TagEdit::verbatim(TagField::Title, vec![format!("Chosen {n}")]),
        TagEdit::verbatim(TagField::TrackNumber, vec![n.to_string()]),
        TagEdit::verbatim(TagField::DiscNumber, vec!["1".to_owned()]),
        TagEdit::verbatim(TagField::Album, vec!["Chosen".to_owned()]),
        TagEdit::verbatim(TagField::MusicBrainzReleaseId, vec![CHOSEN_REL.to_owned()]),
        // The fixture's release group id would name another album.
        TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, vec![format!("rt-{n}")]),
        TagEdit::verbatim(TagField::MusicBrainzRecordingId, vec![format!("rec-{n}")]),
    ]
}

/// A track's placement as a person's history reads it: release, release
/// track, source, disc and position.
pub(super) type Placed = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

pub(super) fn placed(db: &rusqlite::Connection, track: &str) -> Placed {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT release_mbid, release_track_mbid, decision_source, medium_position, \
         release_track_position FROM local_track_external_identities WHERE local_track_id = ?1",
        [track],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .optional()
    .expect("placement reads")
    .unwrap_or_default()
}

impl ManagedLibrary {
    /// `count` files carrying [`CHOSEN_REL`]'s ids planted in `folder`
    /// and scanned, on an album a curator chose that edition for long
    /// before, its tracks mapped and its document on file. The app has
    /// never written them. Returns the album and its tracks in order.
    pub(super) async fn chosen_with_ids(
        &self,
        folder: &str,
        count: usize,
    ) -> (String, Vec<String>) {
        use droppedneedle_library::test_support::save_tags;
        for n in 1..=count {
            let file = plant(
                &self.music,
                &format!("{folder}/{n:02}.flac"),
                "management_full.flac",
            );
            save_tags(&file, &chosen_ids(n)).expect("ids written");
        }
        rescan(&self.library).await;
        let tracks: Vec<String> = (1..=count)
            .map(|n| indexed_at(&self.library, &format!("{folder}/{n:02}.flac")))
            .collect();
        let album = self
            .library
            .scan_store
            .album_for_track(&tracks[0])
            .unwrap()
            .expect("album");
        let mut sql = format!(
            "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
             VALUES ('curator', 'Curator', 'admin', 0); \
             INSERT OR REPLACE INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
             selected_at, row_revision) VALUES ('{album}', 'musicbrainz', 'rg-chosen', \
             '{CHOSEN_REL}', 'manual', 'curator', 1234500, 7);"
        );
        for (index, track) in tracks.iter().enumerate() {
            let n = index + 1;
            sql.push_str(&format!(
                "INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, medium_position, \
                 release_track_position, decision_source, selected_at) VALUES ('{track}', \
                 'musicbrainz', 'rec-{n}', '{CHOSEN_REL}', 'rt-{n}', 1, {n}, 'manual', 1);"
            ));
        }
        self.db().execute_batch(&sql).expect("edition chosen");
        self.library
            .identify_store
            .save_release(
                &chosen_release(count as u32),
                droppedneedle_kernel::db::Lane::Background,
            )
            .unwrap();
        (album, tracks)
    }

    /// Retitle every file of `tracks` to "Retagged", keeping their ids,
    /// and rename each into `retagged/`, in one go; scan. Returns the
    /// new paths.
    pub(super) async fn retag_keeping_ids(&self, tracks: &[String]) -> Vec<PathBuf> {
        use droppedneedle_library::tags::{TagEdit, TagField};
        use droppedneedle_library::test_support::save_tags;
        let paths: Vec<PathBuf> = tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                let from = self.path(track);
                save_tags(
                    &from,
                    &[TagEdit::verbatim(
                        TagField::Album,
                        vec!["Retagged".to_owned()],
                    )],
                )
                .expect("retagged outside the app");
                let to = self.music.join(format!("retagged/{:02}.flac", index + 1));
                std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
                std::fs::rename(&from, &to).expect("renamed by hand");
                to
            })
            .collect();
        rescan(&self.library).await;
        paths
    }

    pub(super) fn row_at(&self, path: &Path) -> String {
        let relative = path
            .strip_prefix(&self.music)
            .expect("under the root")
            .to_string_lossy()
            .into_owned();
        indexed_at(&self.library, &relative)
    }
}

/// Rows of a query's first column, as text.
pub(super) fn texts(db: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut statement = db.prepare(sql).expect("query prepares");
    statement
        .query_map([], |row| row.get(0))
        .expect("query runs")
        .collect::<Result<_, _>>()
        .expect("rows read")
}

impl ManagedLibrary {
    /// Retag every one of `tracks` outside the app to the album "Retagged"
    /// with its MusicBrainz ids removed, and rename it `NN renamed.flac`:
    /// in its own folder, or in the folder `sibling` next to it. Scans, and
    /// returns the new rows in order.
    pub(super) async fn retag_by_hand(
        &self,
        tracks: &[String],
        sibling: Option<&str>,
    ) -> Vec<String> {
        use droppedneedle_library::tags::{TagEdit, TagField};
        use droppedneedle_library::test_support::save_tags;
        let mut moved = Vec::new();
        for (index, track) in tracks.iter().enumerate() {
            let from = self.path(track);
            let mut edits = vec![TagEdit::verbatim(
                TagField::Album,
                vec!["Retagged".to_owned()],
            )];
            edits.extend(
                [
                    TagField::MusicBrainzReleaseId,
                    TagField::MusicBrainzReleaseGroupId,
                    TagField::MusicBrainzReleaseTrackId,
                    TagField::MusicBrainzRecordingId,
                ]
                .map(|field| TagEdit::verbatim(field, Vec::new())),
            );
            save_tags(&from, &edits).expect("retagged outside the app");
            let folder = from.parent().expect("album folder");
            let folder = match sibling {
                Some(name) => folder.parent().expect("parent folder").join(name),
                None => folder.to_path_buf(),
            };
            let dest = folder.join(format!("{:02} renamed.flac", index + 1));
            std::fs::create_dir_all(&folder).expect("mkdir");
            std::fs::rename(&from, &dest).expect("renamed outside the app");
            moved.push(
                dest.strip_prefix(&self.music)
                    .expect("under the root")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        rescan(&self.library).await;
        moved
            .iter()
            .map(|path| indexed_at(&self.library, path))
            .collect()
    }

    pub(super) fn edition_revision(&self, album: &str) -> i64 {
        use rusqlite::OptionalExtension as _;
        self.db()
            .query_row(
                "SELECT row_revision FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [album],
                |row| row.get(0),
            )
            .optional()
            .expect("edition reads")
            .unwrap_or(0)
    }

    /// Identification of `album` run until it is idle, MusicBrainz
    /// offering two editions its files fit, and the match confirmed.
    pub(super) async fn identify_and_confirm(&self, album: &str) {
        let mut recall = ambiguous_recall(&self.library.identify_store, album);
        for (edition, release) in recall.releases.iter_mut().enumerate() {
            release.id = format!("000000ff-{edition:04x}-4111-8111-111111111111");
            release.release_group_id = format!("rg-ff-{edition}");
        }
        self.scratch.identify.set_recall(recall);
        while self.library.identification.identify_tick().await > 0 {}
        crate::common::library::operations(&self.library)
            .confirm_match(album, shown_revision(&self.library, album), "admin")
            .expect("match confirmed");
    }

    pub(super) fn bytes(&self, tracks: &[String]) -> Vec<String> {
        tracks
            .iter()
            .map(|track| file_sha256(&self.path(track)))
            .collect()
    }
}

/// Approve a review at the revision it is at now, as the review list does.
pub(super) fn approve(library: &LibrarySetup, review_id: &str, candidate_key: &str) {
    let operations = crate::common::library::operations(library);
    let revision = operations.review(review_id).expect("review").row_revision;
    operations
        .approve_review(review_id, revision, candidate_key, "curator")
        .expect("approved");
}

impl ManagedLibrary {
    /// Turn the profile's edition cover on or off.
    pub(super) fn use_edition_cover(&self, on: bool) {
        use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
        use droppedneedle_library::management::settings as lm;
        let store = self.library.settings.store();
        let mut settings = store.get::<LibraryManagement>().expect("settings read");
        for profile in settings
            .profiles
            .iter_mut()
            .filter(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.artwork.use_edition_cover = on;
        }
        store.save_blocking(settings).expect("settings saved");
        lm::service::LibraryManagementService::new(Arc::new(store.clone()))
            .get_settings()
            .expect("settings normalized");
    }

    /// Preview the album and apply it; returns the run's job id and what
    /// its file generated.
    pub(super) async fn run_album(&self, album: &str, key: &str) -> (String, Vec<String>) {
        use droppedneedle_library::management::models::SelectionKind;
        let (handle, items) = self.preview(SelectionKind::Albums, &[album], key).await;
        let generated = items
            .iter()
            .flat_map(|item| &item.diff.generated)
            .map(|file| file.destination_relative_path.clone())
            .collect();
        if items.iter().any(|item| item.diff.changes_anything()) {
            let applied = management_apply(&self.library, &handle).await;
            assert_eq!(
                applied.job.state.as_str(),
                "succeeded",
                "{:?}",
                applied.job.terminal_code
            );
        }
        (handle.job_id, generated)
    }

    /// Preview the undo of run `job_id` and apply it; returns its items.
    pub(super) async fn undo_run(
        &self,
        job_id: &str,
        key: &str,
    ) -> Vec<droppedneedle_library::management::models::PlannedItem> {
        let management = self.management();
        let detail = management.detail(job_id).expect("detail");
        let undo = management
            .undo_preview(job_id, detail.job.row_revision, key, "admin")
            .expect("undo preview");
        assert!(management_step(&self.library).await, "undo planning runs");
        let items = management
            .items(&undo.job_id, -1, 100, &Default::default())
            .expect("items")
            .items;
        let undone = management_apply(&self.library, &undo).await;
        assert_eq!(
            undone.job.state.as_str(),
            "succeeded",
            "{:?}",
            undone.job.terminal_code
        );
        items
    }

    /// Restore the album's originals.
    pub(super) async fn restore_album(&self, album: &str, key: &str) {
        let management = self.management();
        let handle = management
            .create_restore_preview(
                restore_request_on(&self.library, vec![album.to_owned()], key),
                "admin",
            )
            .expect("restore preview queued");
        assert!(
            management_step(&self.library).await,
            "restore planning runs"
        );
        let restored = management_apply(&self.library, &handle).await;
        assert_eq!(
            restored.job.state.as_str(),
            "succeeded",
            "{:?}",
            restored.job.terminal_code
        );
    }

    /// The bytes of every file in the library folder's recycle bin.
    pub(super) fn binned(&self) -> Vec<Vec<u8>> {
        let mut found: Vec<Vec<u8>> = walk_files(&self.music.join(".recycle"))
            .iter()
            .map(|path| std::fs::read(path).expect("bin copy reads"))
            .collect();
        found.sort();
        found
    }
}

impl ManagedLibrary {
    /// The album's automatic queue row: reason, tries and when it is due.
    pub(super) fn queue_row(&self, album: &str) -> Option<(Option<String>, i64, i64)> {
        use rusqlite::OptionalExtension as _;
        self.db()
            .query_row(
                "SELECT last_reason_code, attempts, not_before_at \
                 FROM library_management_automatic_queue WHERE local_album_id = ?1",
                [album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .expect("queue read")
    }

    /// What the last run recorded for the track's file.
    pub(super) fn outcome(&self, track: &str) -> Option<String> {
        self.db()
            .query_row(
                "SELECT last_outcome FROM library_track_management_state \
                 WHERE local_track_id = ?1",
                [track],
                |row| row.get(0),
            )
            .expect("state read")
    }

    /// Whether a preview of the whole folder plans the album again.
    pub(super) async fn folder_plans(&self, album: &str, key: &str) -> bool {
        use droppedneedle_library::management::models::SelectionKind;
        let (_, items) = self.preview(SelectionKind::Roots, &["music"], key).await;
        items.iter().any(|item| item.album_id == album)
    }
}

/// Scripted recall offering `releases`.
pub(super) fn recall_of(releases: Vec<Release>) -> RecallResult {
    RecallResult {
        releases,
        ..RecallResult::default()
    }
}

/// Script `recall` and run one identification tick (expecting 1 job).
pub(super) async fn identify_with(
    library: &LibrarySetup,
    identify: &FakeProviders,
    recall: RecallResult,
) {
    identify.set_recall(recall);
    assert_eq!(library.identification.identify_tick().await, 1);
}

/// Script [`ambiguous_recall`] for `album` and run one identification tick.
pub(super) async fn identify_ambiguous(
    library: &LibrarySetup,
    identify: &FakeProviders,
    album: &str,
) {
    identify_with(
        library,
        identify,
        ambiguous_recall(&library.identify_store, album),
    )
    .await;
}

/// Script `recall` and drain identification ticks until idle.
pub(super) async fn identify_and_drain(
    library: &LibrarySetup,
    identify: &FakeProviders,
    recall: RecallResult,
) {
    identify.set_recall(recall);
    while library.identification.identify_tick().await > 0 {}
}

/// JSON body carrying `album`'s current `expected_identity_revision`.
pub(super) async fn edition_revision_body(
    app: &TestApp,
    headers: &[(&str, &str)],
    album: &str,
) -> Value {
    json!({
        "expected_identity_revision": edition_revision(app, headers, album).await,
    })
}

/// JSON body choosing `release_mbid` with `album`'s current
/// `expected_identity_revision`.
pub(super) async fn edition_choice_body(
    app: &TestApp,
    headers: &[(&str, &str)],
    album: &str,
    release_mbid: &str,
) -> Value {
    json!({
        "release_mbid": release_mbid,
        "expected_identity_revision": edition_revision(app, headers, album).await,
    })
}

/// Current `LibraryManagement` settings revision on `library`.
fn settings_revision_on(library: &LibrarySetup) -> String {
    droppedneedle_library::management::settings::settings_revision(
        &library
            .settings
            .store()
            .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
            .expect("settings read"),
    )
}

/// Current library policy revision on `library`.
fn policy_revision_on(library: &LibrarySetup) -> String {
    library.core.policy_revision().expect("policy revision")
}

/// Build initial settings (with the Picard preset included), run `configure`,
/// save them into `library`, and normalize through `LibraryManagementService`.
fn save_management_settings(
    library: &LibrarySetup,
    configure: impl FnOnce(&mut droppedneedle_kernel::runtime_config::sections::LibraryManagement),
) {
    use droppedneedle_library::management::settings as lm;
    let mut settings = lm::initial_settings();
    settings.profiles.push(lm::picard_style_organizer_profile());
    configure(&mut settings);
    library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");
    lm::service::LibraryManagementService::new(Arc::new(library.settings.store().clone()))
        .get_settings()
        .expect("settings normalized");
}

/// Standard `PreviewRequest` with explicit `expected_settings_revision` and
/// `expected_policy_revision`.
pub(super) fn preview_request_with(
    kind: droppedneedle_library::management::models::SelectionKind,
    ids: Vec<String>,
    profile_id: Option<String>,
    expected_settings_revision: impl Into<String>,
    expected_policy_revision: impl Into<String>,
    key: impl Into<String>,
) -> droppedneedle_library::management::service::PreviewRequest {
    use droppedneedle_library::management::models::Selection;
    use droppedneedle_library::management::service::PreviewRequest;
    PreviewRequest {
        selection: Selection {
            kind,
            ids,
            catalog_filter: None,
        },
        profile_id,
        expected_settings_revision: expected_settings_revision.into(),
        expected_policy_revision: expected_policy_revision.into(),
        idempotency_key: Some(key.into()),
        target_root_id: None,
        overrides: None,
        include_organized: false,
        fetch_online: true,
        stale_rules_only: false,
    }
}

/// Standard `PreviewRequest` carrying `library`'s current settings and policy
/// revisions.
pub(super) fn preview_request_on(
    library: &LibrarySetup,
    kind: droppedneedle_library::management::models::SelectionKind,
    ids: Vec<String>,
    profile_id: Option<String>,
    key: impl Into<String>,
) -> droppedneedle_library::management::service::PreviewRequest {
    preview_request_with(
        kind,
        ids,
        profile_id,
        settings_revision_on(library),
        policy_revision_on(library),
        key,
    )
}

/// Standard `ApplyRequest` for a preview handle at `expected_row_revision`.
pub(super) fn apply_request(
    preview_token: impl Into<String>,
    expected_row_revision: i64,
    key: impl Into<String>,
) -> droppedneedle_library::management::service::ApplyRequest {
    droppedneedle_library::management::service::ApplyRequest {
        preview_token: preview_token.into(),
        expected_row_revision,
        idempotency_key: key.into(),
        confirmation: true,
        selection: None,
    }
}

/// Standard `RestoreRequest` for `albums` carrying `library`'s current
/// revisions.
pub(super) fn restore_request_on(
    library: &LibrarySetup,
    albums: Vec<String>,
    key: impl Into<String>,
) -> droppedneedle_library::management::restore::RestoreRequest {
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::restore::RestoreRequest;
    RestoreRequest {
        selection: Selection {
            kind: SelectionKind::Albums,
            ids: albums,
            catalog_filter: None,
        },
        expected_settings_revision: settings_revision_on(library),
        expected_policy_revision: policy_revision_on(library),
        idempotency_key: key.into(),
    }
}

/// Standard `DirectOrganizeRequest` with default profile/limit/target/overrides.
pub(super) fn direct_organize_request(
    kind: droppedneedle_library::management::models::SelectionKind,
    ids: Vec<String>,
    key: impl Into<String>,
) -> droppedneedle_library::management::service::DirectOrganizeRequest {
    use droppedneedle_library::management::models::Selection;
    use droppedneedle_library::management::service::DirectOrganizeRequest;
    DirectOrganizeRequest {
        selection: Selection {
            kind,
            ids,
            catalog_filter: None,
        },
        profile_id: None,
        limit: None,
        idempotency_key: key.into(),
        target_root_id: None,
        overrides: None,
    }
}

/// Turn off genres and embedded/external artwork on `profile`.
pub(super) fn disable_artwork_and_genres(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    profile.genres.enabled = false;
    profile.artwork.embedded_enabled = false;
    profile.artwork.external_enabled = false;
}

/// Configure `profile` for tag-only tests (no genres, artwork, moves, or
/// renames).
pub(super) fn tags_only_profile(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    disable_artwork_and_genres(profile);
    profile.organization.move_enabled = false;
    profile.organization.rename_enabled = false;
}

/// Configure `profile` without genres, artwork, lyrics, or ReplayGain
/// enrichment.
pub(super) fn bare_organizer_profile(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    disable_artwork_and_genres(profile);
    profile.enrichment.lyrics.enabled = false;
    profile.enrichment.replaygain.enabled = false;
}

/// Enable embedded + external artwork and unmanaged-tag scrubbing on `profile`.
pub(super) fn enable_artwork_and_scrub(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    profile.artwork.embedded_enabled = true;
    profile.artwork.external_enabled = true;
    profile.metadata.scrub_unmanaged_tags = true;
}

/// Queue one catalog album for identification on the foreground lane.
pub(super) fn enqueue_identify(
    library: &LibrarySetup,
    album_id: &str,
    kind: droppedneedle_library::identify::models::IdentifyKind,
    user_id: &str,
) -> droppedneedle_library::identify::models::IdentifyJob {
    assert!(
        library
            .identify_store
            .album_facts(album_id)
            .expect("album facts")
            .is_some(),
        "album {album_id} not in catalog"
    );
    let revision = library
        .identify_store
        .input_revision(album_id)
        .expect("input revision");
    let job_id = library.ids.new_id();
    library
        .identify
        .enqueue_album(
            &job_id,
            album_id,
            kind,
            &revision,
            Some(user_id),
            library.clock.now_ms_u64(),
            droppedneedle_kernel::db::Lane::Foreground,
        )
        .expect("identification queued")
}
