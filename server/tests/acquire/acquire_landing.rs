//! Download import journey: a finished download is verified, matched to
//! the requested release, published into the library, and its request
//! resolved; a download whose files are not the release is held for
//! review, fails over to the next candidate, and settles held once the
//! candidates run out. Real worker, landing, publisher and catalog over
//! one scratch database; MusicBrainz is a scripted release source.

use crate::common::{Probe, track_file};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::SourceTag;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
use droppedneedle_acquire::downloads::queue_rows::Viewer as HeldViewer;
use droppedneedle_acquire::downloads::sources::SourceHandle;
use droppedneedle_acquire::downloads::state::{AttemptState, TaskStatus};
use droppedneedle_acquire::downloads::store::{NewTask, TaskOutcome};
use droppedneedle_acquire::downloads::worker::{DownloadWorker, run_startup_recovery};
use droppedneedle_acquire::downloads::{PlannedAlbum, ReplaceVersion, TaskPlan};
use droppedneedle_acquire::intake::{self, Gate};
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::landing::ports::{
    ImportFailure, ImportReceipt, ImportRequest, LandingLibrary, OwnedCopy, OwnedTracks, VersionRow,
};
use droppedneedle_acquire::landing::specs::{Disposition, Rejection};
use droppedneedle_acquire::landing::{Landed, LandingReport, LandingResult, Reported};
use droppedneedle_acquire::reason::{Reason, ReasonKind};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::{Principal, Role};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_library::identify::models::LocalTrackFacts;
use droppedneedle_library::identify::sources::{
    AcoustIdUnavailable, AudioMatches, Edition, EditionPage, EditionQuery, FingerprintSource,
    HeardAudio, HeardFiles, HeardFilesDetailed, ReleaseHit, ReleaseSource, SourceError,
};
use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::save_tags;
use droppedneedle_library::wiring::LibrarySetup;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::acoustid::AcoustIdEvidence;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use futures_util::future::BoxFuture;

use crate::common::TestPlatform;
use crate::common::acquire::{FixedAlbums, FixedPlugin, save_policy, save_slskd, worker_with};
use crate::common::auth::{test_principal, with_test_principal};
use crate::common::bundles::acquire_serving;
use crate::common::library::TestSql as _;
use crate::common::library::{every_priority, library_at};

const GOOD_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000001";
const GOOD_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000002";
const BAD_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000003";
const BAD_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000004";

pub(crate) use crate::common::library::FixedReleases as Releases;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/library")
        .join(name)
}

/// Copy `fixture_name` to `dir/name` (creating `dir`) and save `edits`.
fn plant_tagged_fixture(dir: &Path, name: &str, fixture_name: &str, edits: &[TagEdit]) -> PathBuf {
    std::fs::create_dir_all(dir).expect("download dir");
    let path = dir.join(name);
    std::fs::copy(fixture(fixture_name), &path).expect("copy fixture");
    save_tags(&path, edits).expect("save tags");
    path
}

/// Scratch landing harness: one `AcquireDb` (with `u-ada`), `ConfigStore`,
/// `TestPlatform`, `LibrarySetup`, optional default library root, and
/// `downloads` directory.
struct LandingRig {
    db: AcquireDb,
    dir: PathBuf,
    platform: droppedneedle_kernel::platform::Platform,
    library: LibrarySetup,
    music: PathBuf,
    downloads: PathBuf,
    root_id: Option<String>,
}

struct LandingRigBuilder {
    db: Option<(AcquireDb, PathBuf)>,
    user_role: Option<&'static str>,
    clock: Option<Arc<dyn droppedneedle_kernel::clock::Clock>>,
    root: Option<(&'static str, &'static str, EffectivePolicy)>,
    key_byte: u8,
    fingerprints: Option<Arc<dyn FingerprintSource>>,
}

impl LandingRigBuilder {
    fn new() -> Self {
        Self {
            db: None,
            user_role: Some("user"),
            clock: None,
            root: Some(("music", "music", EffectivePolicy::Automatic)),
            key_byte: 7,
            fingerprints: None,
        }
    }

    fn on_db(mut self, db: AcquireDb, dir: PathBuf) -> Self {
        self.db = Some((db, dir));
        self
    }

    fn user_role(mut self, role: &'static str) -> Self {
        self.user_role = Some(role);
        self
    }

    fn clock(mut self, clock: Arc<dyn droppedneedle_kernel::clock::Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    fn root(mut self, name: &'static str, subdir: &'static str, policy: EffectivePolicy) -> Self {
        self.root = Some((name, subdir, policy));
        self
    }

    fn no_root(mut self) -> Self {
        self.root = None;
        self
    }

    fn key_byte(mut self, byte: u8) -> Self {
        self.key_byte = byte;
        self
    }

    fn fingerprints(mut self, fingerprints: Arc<dyn FingerprintSource>) -> Self {
        self.fingerprints = Some(fingerprints);
        self
    }

    async fn build(self) -> LandingRig {
        let (db, dir) = match self.db {
            Some(pair) => pair,
            None => {
                let db = AcquireDb::scratch().expect("scratch db");
                let dir = db.path().parent().expect("scratch dir").to_path_buf();
                (db, dir)
            }
        };
        if let Some(role) = self.user_role {
            db.add_user("u-ada", "Ada", role).await.expect("user");
        }
        let config = Arc::new(
            ConfigStore::scratch(
                &dir,
                Crypto::from_key_bytes(&[self.key_byte; 32]).expect("key"),
            )
            .expect("config"),
        );
        let mut builder = TestPlatform::on(db.db(), &dir).settings(config);
        if let Some(clock) = self.clock {
            builder = builder.clock(clock);
        }
        let platform = builder.build().await;
        let (mut library, _) = library_at(&platform);
        if let Some(fingerprints) = self.fingerprints {
            library.imports.fingerprints = fingerprints;
        }
        let (music, root_id) = match self.root {
            Some((name, subdir, policy)) => {
                let music = dir.join(subdir);
                std::fs::create_dir_all(&music).expect("music root");
                let (root, _) = library
                    .scans
                    .add_root(
                        Some(name.to_owned()),
                        music.to_string_lossy().into_owned(),
                        policy,
                    )
                    .expect("root adds");
                (music, Some(root.id))
            }
            None => (dir.join("music"), None),
        };
        let downloads = dir.join("downloads");
        LandingRig {
            db,
            dir,
            platform,
            library,
            music,
            downloads,
            root_id,
        }
    }
}

impl LandingRig {
    async fn new() -> Self {
        LandingRigBuilder::new().build().await
    }

    async fn without_root() -> Self {
        LandingRigBuilder::new().no_root().build().await
    }

    async fn with_releases(
        releases: Vec<Release>,
    ) -> (Self, droppedneedle_acquire::AcquireSetup, FixedPlugin) {
        let rig = Self::new().await;
        let (acquire, fixed) = rig.serving_releases(releases);
        (rig, acquire, fixed)
    }

    fn builder() -> LandingRigBuilder {
        LandingRigBuilder::new()
    }

    fn add_root(&self, name: &str, subdir: &str, policy: EffectivePolicy) -> PathBuf {
        let folder = self.dir.join(subdir);
        std::fs::create_dir_all(&folder).expect("root");
        self.library
            .scans
            .add_root(
                Some(name.to_owned()),
                folder.to_string_lossy().into_owned(),
                policy,
            )
            .expect("root adds");
        folder
    }

    fn set_import_write_tags(&self, enabled: bool) {
        use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
        let mut lib_cfg = (**self
            .platform
            .settings
            .live::<TypedLibrary>()
            .read()
            .expect("library settings"))
        .clone();
        lib_cfg.import_write_tags = enabled;
        self.platform
            .settings
            .save_secret_blocking(lib_cfg)
            .expect("save import_write_tags");
    }

    fn serving(
        &self,
        releases: Arc<dyn ReleaseSource>,
    ) -> (droppedneedle_acquire::AcquireSetup, FixedPlugin) {
        acquire_serving(
            &self.platform,
            &self.library,
            Arc::new(LibraryLanding::new(&self.library, every_priority(releases))),
        )
    }

    fn serving_releases(
        &self,
        releases: Vec<Release>,
    ) -> (droppedneedle_acquire::AcquireSetup, FixedPlugin) {
        self.serving(Arc::new(Releases(releases)))
    }

    fn acquire_over(
        &self,
        releases: Arc<dyn ReleaseSource>,
    ) -> droppedneedle_acquire::AcquireSetup {
        acquire_over(
            &self.platform,
            &self.library,
            Arc::new(LibraryLanding::new(&self.library, every_priority(releases))),
        )
    }
}

/// A landed file: a fixture copy tagged as one track, with no
/// MusicBrainz ids of its own.
pub(crate) fn land_file(
    dir: &Path,
    name: &str,
    fixture_name: &str,
    title: &str,
    track: u32,
) -> PathBuf {
    let mut edits = vec![
        TagEdit::new(TagField::Title, vec![title.to_owned()]),
        TagEdit::new(TagField::Artist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::AlbumArtist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::Album, vec!["Dummy".to_owned()]),
        TagEdit::new(TagField::TrackNumber, vec![track.to_string()]),
        TagEdit::new(TagField::DiscNumber, vec!["1".to_owned()]),
    ];
    for field in [
        TagField::MusicBrainzRecordingId,
        TagField::MusicBrainzReleaseTrackId,
        TagField::MusicBrainzReleaseId,
        TagField::MusicBrainzReleaseGroupId,
    ] {
        edits.push(TagEdit::new(field, Vec::new()));
    }
    plant_tagged_fixture(dir, name, fixture_name, &edits)
}

/// Put a zlib-compressed `COMM` frame (frame flags compression and data
/// length indicator, as some older taggers write) at the front of the
/// ID3v2.4 tag of the MP3 at `path`. Reading takes the frame; the tag
/// writer cannot keep it byte for byte and refuses the file.
pub(crate) fn compress_a_comment(path: &Path) {
    use std::io::Write as _;

    let syncsafe = |size: usize| {
        [
            ((size >> 21) & 0x7F) as u8,
            ((size >> 14) & 0x7F) as u8,
            ((size >> 7) & 0x7F) as u8,
            (size & 0x7F) as u8,
        ]
    };
    let unsyncsafe = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0usize, |size, byte| (size << 7) | usize::from(*byte & 0x7F))
    };
    let mut bytes = std::fs::read(path).expect("mp3 reads");
    assert_eq!(&bytes[..4], b"ID3\x04", "an ID3v2.4 tag leads the file");
    assert_eq!(bytes[5], 0, "no unsynchronisation or extended header");
    let comment = [b"\x03eng\x00".as_slice(), b"Ripped long ago"].concat();
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zlib.write_all(&comment).expect("compress");
    let packed = zlib.finish().expect("compress");
    let mut frame = b"COMM".to_vec();
    frame.extend_from_slice(&syncsafe(4 + packed.len()));
    frame.extend_from_slice(&[0x00, 0x09]);
    frame.extend_from_slice(&syncsafe(comment.len()));
    frame.extend_from_slice(&packed);
    let size = unsyncsafe(&bytes[6..10]) + frame.len();
    bytes[6..10].copy_from_slice(&syncsafe(size));
    bytes.splice(10..10, frame);
    std::fs::write(path, bytes).expect("mp3 writes");
}

pub(crate) fn length_ms(path: &Path) -> Option<u64> {
    let format = droppedneedle_library::tags::format_for_path(path).expect("format");
    let (_, header) =
        droppedneedle_library::tags::read::read_scan_metadata(track_file(path), format)
            .expect("header");
    header
        .duration_seconds
        .map(|seconds| (seconds * 1000.0) as u64)
}

pub(crate) fn release(id: &str, group: &str, titles: &[&str], lengths: &[Option<u64>]) -> Release {
    let artist = CreditedArtist {
        id: "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11".to_owned(),
        name: "Portishead".to_owned(),
        sort_name: Some("Portishead".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    Release {
        id: id.to_owned(),
        release_group_id: group.to_owned(),
        title: "Dummy".to_owned(),
        artists: vec![artist],
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: titles.len() as u32,
        }],
        tracks: titles
            .iter()
            .zip(lengths)
            .enumerate()
            .map(|(index, (title, length))| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("{}{:x}", &id[..id.len() - 1], 8 + index),
                recording_id: format!("{}{:x}", &group[..group.len() - 1], 8 + index),
                title: (*title).to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: *length,
            })
            .collect(),
        ..Release::default()
    }
}

fn new_task(id: &str, group: &str) -> NewTask {
    NewTask {
        id: id.to_owned(),
        user_id: "u-ada".to_owned(),
        artist_name: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        release_group_mbid: group.to_owned(),
        origin: "user".to_owned(),
        retry_count: 0,
    }
}

#[tokio::test]
async fn finished_downloads_land_in_the_library_or_wait_for_review() {
    let LandingRig {
        db: _db,
        platform,
        library,
        music,
        downloads,
        ..
    } = LandingRig::new().await;
    let good = vec![
        land_file(
            &downloads.join("good"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        ),
        land_file(
            &downloads.join("good"),
            "02 - Sour Times.flac",
            "flac_full_02.flac",
            "Sour Times",
            2,
        ),
    ];
    let bad = vec![
        land_file(
            &downloads.join("bad"),
            "01.flac",
            "flac_full_01.flac",
            "Glory Box",
            1,
        ),
        land_file(
            &downloads.join("bad"),
            "02.flac",
            "flac_full_02.flac",
            "Roads",
            2,
        ),
    ];
    let lengths: Vec<Option<u64>> = good.iter().map(|path| length_ms(path)).collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![
        release(
            GOOD_RELEASE,
            GOOD_GROUP,
            &["Mysterons", "Sour Times"],
            &lengths,
        ),
        release(
            BAD_RELEASE,
            BAD_GROUP,
            &["It Could Be Sweet", "Wandering Star"],
            &lengths,
        ),
    ]));
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    let worker = |paths: Vec<PathBuf>| {
        fixed.serve(&downloads, &paths);
        acquire.worker.clone()
    };

    // The good download, with the album request it serves.
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-good", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    acquire
        .db
        .write("test.request", |tx| {
            tx.execute(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, status, user_id, download_task_id, request_kind) \
                 VALUES (?1, ?1, 'Portishead', 'Dummy', 1700000000000, 'downloading', 'u-ada', \
                 't-good', 'album')",
                [GOOD_GROUP],
            )?;
            Ok(())
        })
        .await
        .expect("request");
    let good_worker = worker(good.clone());
    good_worker.run_once(1).await;
    good_worker.wait_for_landings().await;

    let task = acquire.journal.read_task("t-good").await.unwrap().unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Completed,
        "{:?}",
        task.error_message
    );
    let placed = music.join("Portishead/Dummy/0101 Mysterons.flac");
    assert!(placed.is_file(), "published by the naming template");
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file()
    );
    assert!(
        good.iter().all(|path| !path.exists()),
        "sources leave the download dir"
    );
    let (tracks, sealed): (i64, i64) = acquire.db.db().row(
        "SELECT COUNT(*), SUM(i.release_mbid = ?1) FROM local_tracks t \
         JOIN local_album_external_identities i ON i.local_album_id = t.local_album_id \
         WHERE t.availability = 'indexed'",
        rusqlite::params![GOOD_RELEASE],
    );
    assert_eq!(
        (tracks, sealed),
        (2, 2),
        "in the catalog with the matched identity"
    );
    let request: String = acquire.db.db().one(
        "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
        rusqlite::params![GOOD_GROUP],
    );
    assert_eq!(request, "imported");
    assert!(
        acquire.flows.library.contains(GOOD_GROUP).await,
        "the wanted watcher sees the album as owned"
    );

    // A download whose files name other tracks is held, not imported.
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-bad", BAD_GROUP), 2.0)
        })
        .await
        .expect("task");
    // Each candidate lands the same files and is held; once the failover
    // attempts are spent the task settles held.
    let bad_worker = worker(bad.clone());
    for pass in 2..10 {
        bad_worker.run_once(pass).await;
        bad_worker.wait_for_landings().await;
        let task = acquire.journal.read_task("t-bad").await.unwrap().unwrap();
        if task.status.is_terminal() {
            break;
        }
    }

    let task = acquire.journal.read_task("t-bad").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert!(
        task.error_message
            .as_deref()
            .unwrap_or_default()
            .starts_with("Held for review"),
        "{:?}",
        task.error_message
    );
    let held: Vec<String> = acquire.db.db().column(
        "SELECT path FROM acquire_held_files WHERE source_task_id = 't-bad' AND state = 'held'",
        [],
    );
    assert_eq!(held.len(), 2);
    let held_dir = &acquire.held.folders().held;
    assert!(held.iter().all(|path| held_dir.join(path).is_file()));
    let outcomes: Vec<String> = acquire.db.db().column(
        "SELECT outcome FROM download_import_decisions WHERE task_id = 't-bad'",
        [],
    );
    assert!(outcomes.len() > 1, "failed over: {outcomes:?}");
    assert!(outcomes.iter().all(|outcome| outcome == "held"));
    // Every copy landed short is blocklisted, the last one too: nothing
    // replaces it, but the retry of the task must not fetch it again.
    let blocked: Vec<String> = acquire.db.db().column(
        "SELECT reason_code FROM download_quarantine WHERE release_group_mbid = ?1",
        [BAD_GROUP],
    );
    assert_eq!(
        blocked.len(),
        outcomes.len(),
        "one block per copy: {blocked:?}"
    );
    assert!(
        blocked.iter().all(|code| code == "tracks_missing"),
        "{blocked:?}"
    );
    // Every hold and decision stores a reason this version knows, and the
    // task's outcome is that hold, typed: the sentence comes from it.
    let codes: Vec<String> = acquire.db.db().column(
        "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-bad' \
         UNION ALL SELECT reason_code FROM download_import_decisions WHERE task_id = 't-bad'",
        [],
    );
    assert!(
        codes.iter().all(|code| Reason::from_code(code).is_some()),
        "{codes:?}"
    );
    assert!(
        task.outcome_code
            .is_some_and(|reason| reason.kind() == ReasonKind::Hold),
        "{:?}",
        task.outcome_code
    );
    assert!(!acquire.flows.library.contains(BAD_GROUP).await);
}

/// The retry of a task whose last copy landed short takes the other
/// release on offer, not the blocklisted one again.
#[tokio::test]
async fn the_retry_of_a_copy_that_landed_short_takes_another_release() {
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let LandingRig {
        db: _db,
        platform,
        library,
        downloads,
        ..
    } = LandingRig::builder()
        .clock(Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>)
        .build()
        .await;
    save_policy(&platform.settings, |policy| {
        policy.max_failover_attempts = 1;
        policy.auto_retry_base_interval_minutes = 1;
    });
    // Two of the album's three songs: each import takes its files away, so
    // they are laid down again before every pass.
    let lay_files = || {
        vec![
            land_file(
                &downloads.join("short"),
                "01 - Mysterons.flac",
                "flac_full_01.flac",
                "Mysterons",
                1,
            ),
            land_file(
                &downloads.join("short"),
                "02 - Sour Times.flac",
                "flac_full_02.flac",
                "Sour Times",
                2,
            ),
        ]
    };
    let files = lay_files();
    let lengths = [length_ms(&files[0]), length_ms(&files[1]), None];
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times", "Glory Box"],
        &lengths,
    )]));
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    // Every search offers both releases; both land the same two songs.
    fixed.offer(&["rel-a", "rel-b"]);
    fixed.serve(&downloads, &files);
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-short", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");

    // With one attempt each, the task settles on the first copy and its
    // automatic retry starts a new task, which has no list of tried
    // releases of its own.
    for pass in 1..10 {
        lay_files();
        acquire.worker.run_once(pass).await;
        acquire.worker.wait_for_landings().await;
        clock.advance(30 * 60_000);
    }
    let tried: Vec<String> = acquire.db.db().column(
        "SELECT json_extract(handle_json, '$.release_identity') FROM download_attempts \
         ORDER BY rowid",
        [],
    );
    assert_eq!(tried, ["rel-a", "rel-b"], "each release is fetched once");
}

/// A download the import checks turn down blocklists its source with the
/// check that failed and what it found, and the blocklist route answers
/// both: the check's sentence, not the general one.
#[tokio::test]
async fn a_blocklisted_source_says_which_check_failed() {
    let (rig, acquire, fixed) = LandingRig::with_releases(Vec::new()).await;
    let downloads = rig.downloads.clone();
    std::fs::create_dir_all(downloads.join("job")).expect("job folder");
    let notes = downloads.join("job/notes.txt");
    std::fs::write(&notes, "no music here").expect("notes");
    fixed.serve(&downloads, &[notes]);
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-empty", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");

    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;

    let (status, body) = {
        let principal = test_principal("u-root", Role::Admin, "sess-test", SessionKind::Standard);
        let router = droppedneedle_acquire::test_support::downloads_router(acquire.worker.clone())
            .expect("router builds");
        let response = tower::ServiceExt::oneshot(
            with_test_principal(router, principal),
            axum::http::Request::get("/api/v3/downloads/quarantine")
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("answer");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        (status, body)
    };
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(
        (
            items[0]["reason_text"].as_str(),
            items[0]["detail"].as_str()
        ),
        (
            Some(Reason::NoAudio.message()),
            Some("the download holds no audio tracks"),
        ),
        "{body}"
    );
}

/// A download whose files sit outside the quality range blocklists its
/// release as it fails over, so the retry takes the other release on offer
/// instead of the blocklisted one again; retrying the album by hand lifts
/// the blocks.
#[tokio::test]
async fn the_retry_of_a_copy_outside_the_quality_range_takes_another_release() {
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let rig = LandingRig::builder()
        .clock(Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>)
        .no_root()
        .build()
        .await;
    save_policy(&rig.platform.settings, |policy| {
        policy.max_failover_attempts = 1;
        policy.auto_retry_base_interval_minutes = 1;
    });
    let (acquire, fixed) = rig.serving_releases(Vec::new());
    // Every search offers both releases; both are 192 kbps MP3, outside
    // the default range.
    fixed.offer(&["rel-a", "rel-b"]);
    let downloads = rig.downloads.clone();
    let mp3 = land_file(
        &downloads.join("job"),
        "01.mp3",
        "management_full.mp3",
        "Mysterons",
        1,
    );
    fixed.serve(&downloads, &[mp3]);
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-low", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");

    // The first copy is turned down and its release blocklisted at once.
    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;
    let blocked: Vec<(String, String, String)> = acquire.db.db().rows(
        "SELECT reason, reason_code, release_group_mbid FROM download_quarantine",
        [],
    );
    assert_eq!(
        blocked,
        [(
            "verify_failed".to_owned(),
            "quality_rejected".to_owned(),
            GOOD_GROUP.to_owned()
        )],
        "{blocked:?}"
    );
    let detail: String = acquire
        .db
        .db()
        .one("SELECT detail FROM download_quarantine", []);
    assert!(detail.contains("outside mp3_320 to lossless"), "{detail}");
    clock.advance(30 * 60_000);

    // With one attempt each, the task fails on the first copy and its
    // automatic retry starts a new task, which has no list of tried
    // releases of its own.
    for pass in 2..10 {
        acquire.worker.run_once(pass).await;
        acquire.worker.wait_for_landings().await;
        clock.advance(30 * 60_000);
    }
    let tried: Vec<String> = acquire.db.db().column(
        "SELECT json_extract(handle_json, '$.release_identity') FROM download_attempts \
         ORDER BY rowid",
        [],
    );
    assert_eq!(tried, ["rel-a", "rel-b"], "each release is fetched once");
    let blocked: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(blocked, 2, "one block for each release tried");

    // A hand retry of the album lifts them, for a quality range widened.
    let newest_id: String = acquire.db.db().one(
        "SELECT id FROM download_tasks ORDER BY rowid DESC LIMIT 1",
        [],
    );
    let failed = acquire
        .journal
        .read_task(&newest_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.status, TaskStatus::Failed);
    acquire
        .worker
        .retry_now(
            &failed,
            false,
            &droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: failed.user_id.clone(),
                admin: false,
            },
        )
        .await
        .expect("a hand retry starts");
    let blocked: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(blocked, 0, "the retry lifts the album's blocks");
}

/// MusicBrainz as [`Releases`], where one retired recording id was merged
/// into another. Like the live client, it refuses an id that is not a
/// MusicBrainz id.
struct Merged {
    releases: Releases,
    retired: &'static str,
    kept: String,
}

impl ReleaseSource for Merged {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.releases.search(title, artist)
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.releases.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        let answer = if !is_valid_mbid(mbid) {
            Err(SourceError("not a MusicBrainz id".to_owned()))
        } else if mbid == self.retired {
            Ok(Some(self.kept.clone()))
        } else {
            Ok(Some(mbid.to_owned()))
        };
        Box::pin(async move { answer })
    }
}

/// A recording id MusicBrainz merged into the second track's recording.
const RETIRED: &str = "6d0b7a1e-0000-4000-8000-0000000000ff";

/// Land a two-file download of Dummy whose first file carries the
/// release's own recording id and whose second carries `second`, one
/// worker pass. Answers the bundle, the music folder and what it runs
/// on.
async fn land_with_recording(
    task_id: &'static str,
    second: &str,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    let LandingRig {
        db,
        platform,
        library,
        music,
        downloads,
        ..
    } = LandingRig::new().await;
    let files = vec![
        land_file(
            &downloads.join("dummy"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        ),
        land_file(
            &downloads.join("dummy"),
            "02 - Sour Times.flac",
            "flac_full_02.flac",
            "Sour Times",
            2,
        ),
    ];
    let lengths: Vec<Option<u64>> = files.iter().map(|path| length_ms(path)).collect();
    let good = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &lengths,
    );
    let tagged = [good.tracks[0].recording_id.as_str(), second];
    for (path, recording) in files.iter().zip(tagged) {
        let edit = TagEdit::new(TagField::MusicBrainzRecordingId, vec![recording.to_owned()]);
        save_tags(path, &[edit]).expect("recording id saves");
    }
    let releases: Arc<dyn ReleaseSource> = Arc::new(Merged {
        kept: good.tracks[1].recording_id.clone(),
        releases: Releases(vec![good]),
        retired: RETIRED,
    });
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task(task_id, GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    fixed.serve(&downloads, &files);
    let worker = acquire.worker.clone();
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    (acquire, music, (platform, db))
}

/// What a landing's names, tags and folders prove decides whether a file
/// imports or is held: recording ids, untagged rips, folders, remote names,
/// the group's listing and artist tags.
#[tokio::test]
async fn landing_name_and_tag_evidence_decides() {
    // A recording id MusicBrainz has since merged into the release's
    // recording is followed; an unresolved id would veto the release.
    let case = "merged recording id";
    let (acquire, music, _platform) = land_with_recording("t-merged", RETIRED).await;
    let task = acquire
        .journal
        .read_task("t-merged")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Completed,
        "{case}: {:?}",
        task.error_message
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file(),
        "{case}"
    );

    // A recording id that is not a MusicBrainz id counts as no id: the
    // download imports on its other evidence, without a lookup or a wait.
    let case = "junk recording id";
    let (acquire, music, _platform) = land_with_recording("t-junk", "not-an-id").await;
    let decisions_junk: Vec<(String, Option<String>)> = acquire.db.db().rows(
        "SELECT outcome, reason_code FROM download_import_decisions WHERE task_id = 't-junk'",
        [],
    );
    assert_eq!(
        decisions_junk,
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file(),
        "{case}"
    );

    // The July wrong single, untagged: named like the requested single, as
    // long as it, from a folder naming another artist. With no artist tag,
    // path or fingerprint, only the request's own names agree: held.
    let case = "untagged file without artist evidence";
    let task = NewTask {
        artist_name: "Yan Qing".to_owned(),
        album_title: "The Arrival".to_owned(),
        ..new_task("t-untagged-wrong", GOOD_GROUP)
    };
    let (acquire, music, _platform) = land_for(
        task,
        |downloads| {
            let path = land_file(
                &downloads.join("Dan Romer - Original Score"),
                "01 - The Arrival.flac",
                "flac_full_01.flac",
                "The Arrival",
                1,
            );
            untag(&path);
            vec![path]
        },
        |lengths| {
            let mut single = release(GOOD_RELEASE, GOOD_GROUP, &["The Arrival"], lengths);
            single.title = "The Arrival".to_owned();
            single.artists[0].name = "Yan Qing".to_owned();
            single
        },
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-untagged-wrong"),
        vec![("held".to_owned(), Some("no_artist_evidence".to_owned()))],
        "{case}"
    );
    assert!(
        files_under(&music, "flac").is_empty(),
        "{case}: nothing imported"
    );
    // The held file keeps the track matching paired it with, so its owner
    // can import it, through the import's own checks.
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200, "{case}: {body}");
    let entry = &body["items"][0];
    let file = &entry["files"][0];
    assert_eq!(
        file["actions"],
        serde_json::json!(["import"]),
        "{case}: {body}"
    );
    assert_eq!(file["file_format"], "flac", "{case}: {body}");
    assert!(
        file["sample_rate"].as_i64().is_some_and(|rate| rate > 0),
        "{case}: held file must expose positive sample_rate: {body}"
    );
    assert!(
        file["bit_depth"].as_i64().is_some_and(|depth| depth > 0),
        "{case}: held lossless file must expose positive bit_depth: {body}"
    );
    assert!(
        file.get("bit_rate").is_some(),
        "{case}: held file response must include bit_rate field: {body}"
    );
    let import = format!("/api/v3/held/{}/import", entry["id"]);
    let only = serde_json::json!({ "file_ids": [file["id"]] });
    let (status, body) = held_call(&acquire, "POST", &import, Some(only), ada).await;
    assert_eq!(status, 200, "{case}: {body}");
    assert_eq!(body["imported"], 1, "{case}: {body}");
    assert_eq!(files_under(&music, "flac").len(), 1, "{case}: imported");

    // Files whose titles name other songs pair with the release's tracks
    // only past the track gate: held as a whole, with no track to import to.
    let case = "whole hold paired only past the track gate";
    let (acquire, _music, _platform) = land_for(
        new_task("t-far-pairs", GOOD_GROUP),
        |downloads| {
            let folder = downloads.join("Portishead - Dummy");
            vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ]
        },
        |lengths| release(GOOD_RELEASE, GOOD_GROUP, &["Akka", "Jazz"], lengths),
    )
    .await;
    let decided = decisions(&acquire, "t-far-pairs");
    assert_eq!(decided.len(), 1, "{case}: {decided:?}");
    assert_eq!(decided[0].0, "held", "{case}: {decided:?}");
    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200, "{case}: {body}");
    let files = body["items"][0]["files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(files.len(), 2, "{case}: {body}");
    assert!(
        files
            .iter()
            .all(|file| file["actions"] == serde_json::json!([])),
        "{case}: {body}"
    );

    // An untagged album in the usual "Artist - Album" folder: the folder
    // names the artist, so it imports.
    let case = "untagged album in its artist's folder";
    let (acquire, music, _platform) = land_for(
        new_task("t-untagged-right", GOOD_GROUP),
        |downloads| {
            let folder = downloads.join("Portishead - Dummy (1994) [FLAC]");
            let files = vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ];
            files.iter().for_each(|path| untag(path));
            files
        },
        |lengths| {
            release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons", "Sour Times"],
                lengths,
            )
        },
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-untagged-right"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file(),
        "{case}"
    );

    // Without a pinned edition the landing reads the group's editions from
    // its listing, closest track count first, so the files' edition is
    // found even when a title search ranks three others above it.
    let case = "edition from the group's listing";
    let (acquire, music, _platform) = land_through(
        new_task("t-listed", GOOD_GROUP),
        &[],
        |downloads| {
            let folder = downloads.join("Portishead - Dummy");
            vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ]
        },
        |lengths| {
            let others = [
                "Strangers",
                "It Could Be Sweet",
                "Wandering Star",
                "Numb",
                "Roads",
                "Pedestal",
                "Biscuit",
                "Glory Box",
                "Undenied",
                "Elysium",
            ];
            let mut releases: Vec<Release> = (0..3)
                .map(|index| {
                    release(
                        &format!("6d0b7a1e-0000-4000-8000-0000000001{index}0"),
                        GOOD_GROUP,
                        &others,
                        &[None; 10],
                    )
                })
                .collect();
            releases.push(release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons", "Sour Times"],
                lengths,
            ));
            Arc::new(Listed {
                releases: Releases(releases),
                searched: 3,
            })
        },
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-listed"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file(),
        "{case}"
    );

    // Soulseek keeps only the last folder of a share
    // (`Music\Portishead\Singles` lands as `downloads/Singles`); the remote
    // name still names the artist, so an untagged single imports.
    let case = "untagged single whose remote folder names the artist";
    let (acquire, music, _platform) = land_reported(
        new_task("t-untagged-remote", GOOD_GROUP),
        &[r"@@x\Music\Portishead\Singles\01 - Glory Box.flac"],
        |downloads| {
            let path = land_file(
                &downloads.join("Singles"),
                "01 - Glory Box.flac",
                "flac_full_01.flac",
                "Glory Box",
                1,
            );
            untag(&path);
            vec![path]
        },
        |lengths| release(GOOD_RELEASE, GOOD_GROUP, &["Glory Box"], lengths),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-untagged-remote"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert!(
        music.join("Portishead/Dummy/0101 Glory Box.flac").is_file(),
        "{case}"
    );

    // A file whose artist tag names someone else and whose length is not
    // the track's is another song: held as a tag conflict, the rest imports.
    let case = "artist tag names someone else";
    let (acquire, music, _platform) = land_for(
        new_task("t-other-artist", GOOD_GROUP),
        |downloads| {
            let folder = downloads.join("dummy");
            let files = vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ];
            let other = TagEdit::new(TagField::Artist, vec!["Dan Romer".to_owned()]);
            save_tags(&files[1], &[other]).expect("artist saves");
            files
        },
        |lengths| {
            let mut lengths = lengths.to_vec();
            lengths[1] = lengths[1].map(|ms| ms + 25_000);
            release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons", "Sour Times"],
                &lengths,
            )
        },
    )
    .await;
    assert!(
        music.join("Portishead/Dummy/0101 Mysterons.flac").is_file(),
        "{case}"
    );
    assert!(
        !music.join("Portishead/Dummy/0102 Sour Times.flac").exists(),
        "{case}"
    );
    let held: Vec<(String, String)> = acquire.db.db().rows(
        "SELECT reason, COALESCE(reason_detail, '') FROM acquire_held_files \
         WHERE source_task_id = 't-other-artist'",
        [],
    );
    assert_eq!(held.len(), 1, "{case}: {held:?}");
    assert_eq!(held[0].0, "tag_mismatch", "{case}");
    assert!(held[0].1.contains("Dan Romer"), "{case}: {held:?}");

    // A flat file put straight in the downloads folder: once imported, the
    // downloads folder itself stays, even though it is empty.
    let case = "flat file landed alone";
    let (acquire, music, _platform) = land_for(
        new_task("t-flat", GOOD_GROUP),
        |downloads| {
            vec![land_file(
                downloads,
                "01 - Mysterons.flac",
                "flac_full_01.flac",
                "Mysterons",
                1,
            )]
        },
        |lengths| release(GOOD_RELEASE, GOOD_GROUP, &["Mysterons"], lengths),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-flat"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(
        files_under(&music, "flac").len(),
        1,
        "{case}: the file is imported"
    );
    let downloads = music.parent().expect("scratch dir").join("downloads");
    assert!(downloads.is_dir(), "{case}: the downloads folder stays");
}

/// Land two files by Fleetwood Mac for the album `wanted`, whose album tag
/// says `album`, carrying `group` as their release-group id when given,
/// matched against a release of `wanted` that fits their lengths.
async fn land_album_tagged(
    task_id: &str,
    wanted: &str,
    album: &str,
    group: Option<&str>,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    let task = NewTask {
        artist_name: "Fleetwood Mac".to_owned(),
        album_title: wanted.to_owned(),
        ..new_task(task_id, GOOD_GROUP)
    };
    land_for(
        task,
        |downloads| {
            let folder = downloads.join("album");
            let files = vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ];
            for path in &files {
                let mut edits = vec![
                    TagEdit::new(TagField::Artist, vec!["Fleetwood Mac".to_owned()]),
                    TagEdit::new(TagField::AlbumArtist, vec!["Fleetwood Mac".to_owned()]),
                    TagEdit::new(TagField::Album, vec![album.to_owned()]),
                ];
                if let Some(group) = group {
                    edits.push(TagEdit::new(
                        TagField::MusicBrainzReleaseGroupId,
                        vec![group.to_owned()],
                    ));
                }
                save_tags(path, &edits).expect("tags save");
            }
            files
        },
        |lengths| {
            let mut found = release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons", "Sour Times"],
                lengths,
            );
            found.title = wanted.to_owned();
            found.artists[0].name = "Fleetwood Mac".to_owned();
            found
        },
    )
    .await
}

/// Files whose album tag spells the requested title another way, or that
/// carry the requested release group, are the requested album; another
/// album by the artist, a numbered sequel, or the album's live album is
/// still turned down.
#[tokio::test]
async fn an_album_tag_spelled_another_way_is_still_the_album() {
    let case = "album tag spelled another way";
    let (acquire, music, _platform) =
        land_album_tagged("t-rumors", "Rumours", "Rumors", None).await;
    assert_eq!(
        decisions(&acquire, "t-rumors"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "flac").len(), 2, "{case}");
    let quarantined: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(quarantined, 0, "{case}");

    let not_wrong_album = [
        (
            "files tagged with the requested group",
            "t-rumoured",
            "Rumours",
            "Rumoured Hearts",
            Some(GOOD_GROUP),
        ),
        (
            "an apostrophe left out",
            "t-whats",
            "What's Going On",
            "Whats Going On",
            None,
        ),
        (
            "volume spelled out",
            "t-volume",
            "Kill Bill Vol. 1",
            "Kill Bill Volume 1",
            None,
        ),
    ];
    for (case, task_id, wanted, album, group) in not_wrong_album {
        let (acquire, _music, _platform) = land_album_tagged(task_id, wanted, album, group).await;
        let decided = decisions(&acquire, task_id);
        assert!(
            !decided
                .iter()
                .any(|(_, code)| code.as_deref() == Some("wrong_album")),
            "{case}: {decided:?}"
        );
    }

    let refused = [
        (
            "another album by the artist",
            "t-tusk",
            "Rumours",
            "Tusk",
            "wrong_album",
        ),
        (
            "the next volume",
            "t-illusion",
            "Use Your Illusion I",
            "Use Your Illusion II",
            "wrong_album",
        ),
        (
            "a numbered sequel",
            "t-hits",
            "Greatest Hits",
            "Greatest Hits II",
            "wrong_album",
        ),
        (
            "the album's live album",
            "t-live",
            "Rumours",
            "Rumours Live",
            "wrong_edition",
        ),
    ];
    let mut not_refused = Vec::new();
    for (case, task_id, wanted, album, code) in refused {
        let (acquire, music, _platform) = land_album_tagged(task_id, wanted, album, None).await;
        let decided = decisions(&acquire, task_id);
        if decided != vec![("rejected".to_owned(), Some(code.to_owned()))]
            || !files_under(&music, "flac").is_empty()
        {
            not_refused.push((case, decided));
        }
    }
    assert!(not_refused.is_empty(), "{not_refused:?}");
}

/// Remove a landed file's names and numbers, as a rip that was never
/// tagged comes: only the file name and its folders say what it is.
fn untag(path: &Path) {
    let edits: Vec<TagEdit> = [
        TagField::Title,
        TagField::Artist,
        TagField::AlbumArtist,
        TagField::Album,
        TagField::TrackNumber,
        TagField::DiscNumber,
    ]
    .into_iter()
    .map(|field| TagEdit::new(field, Vec::new()))
    .collect();
    save_tags(path, &edits).expect("tags clear");
}

/// Land `files` for `task`, matched against the release `release` builds
/// from the files' lengths, in one worker pass. Answers the bundle, the
/// music folder and what it runs on.
async fn land_for(
    task: NewTask,
    downloads: impl FnOnce(&Path) -> Vec<PathBuf>,
    release: impl FnOnce(&[Option<u64>]) -> Release,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    land_reported(task, &[], downloads, release).await
}

/// [`land_for`], where the client reported the files under the remote
/// names `remote` (as Soulseek does). With names, the landing runs once
/// directly, for an attempt whose journaled handle records them.
async fn land_reported(
    task: NewTask,
    remote: &[&str],
    downloads: impl FnOnce(&Path) -> Vec<PathBuf>,
    release: impl FnOnce(&[Option<u64>]) -> Release,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    land_through(task, remote, downloads, |lengths| {
        Arc::new(Releases(vec![release(lengths)]))
    })
    .await
}

/// [`land_reported`] over the MusicBrainz `source` builds from the files'
/// lengths.
async fn land_through(
    task: NewTask,
    remote: &[&str],
    downloads: impl FnOnce(&Path) -> Vec<PathBuf>,
    source: impl FnOnce(&[Option<u64>]) -> Arc<dyn ReleaseSource>,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    land_heard(task, remote, downloads, source, None).await
}

/// [`land_through`], with AcoustID answering from `heard` when given.
async fn land_heard(
    task: NewTask,
    remote: &[&str],
    downloads: impl FnOnce(&Path) -> Vec<PathBuf>,
    source: impl FnOnce(&[Option<u64>]) -> Arc<dyn ReleaseSource>,
    heard: Option<Arc<dyn FingerprintSource>>,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    let mut builder = LandingRig::builder();
    if let Some(heard) = heard {
        builder = builder.fingerprints(heard);
    }
    let rig = builder.build().await;
    let files = downloads(&rig.downloads);
    let lengths: Vec<Option<u64>> = files.iter().map(|path| length_ms(path)).collect();
    let releases = source(&lengths);
    let (acquire, fixed) = rig.serving(releases);
    let LandingRig {
        db,
        platform,
        music,
        downloads: downloads_dir,
        ..
    } = rig;
    let task_id = task.id.clone();
    acquire
        .journal
        .run("test.seed", move |store| store.insert_task(&task, 1.0))
        .await
        .expect("task");
    if !remote.is_empty() {
        let handle = serde_json::json!({
            "source": "soulseek", "username": "peer", "filenames": remote, "job_name": "",
        })
        .to_string();
        let attempt = format!("{task_id}-a0");
        let (row_task, row_attempt) = (task_id.clone(), attempt.clone());
        acquire
            .journal
            .run("test.attempt", move |store| {
                store.insert_attempt(
                    &row_attempt,
                    &row_task,
                    "soulseek",
                    0,
                    "",
                    &handle,
                    AttemptState::InUse,
                    1.0,
                )
            })
            .await
            .expect("attempt");
        let row = acquire.journal.read_task(&task_id).await.unwrap().unwrap();
        let landed = Landed {
            mounts: vec![downloads_dir.clone().into()],
            files: files.into_iter().map(Reported::path).collect(),
        };
        acquire
            .landing
            .land(&row, Some(&attempt), landed, false)
            .await;
        return (acquire, music, (platform, db));
    }
    fixed.serve(&downloads_dir, &files);
    let worker = acquire.worker.clone();
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    (acquire, music, (platform, db))
}

/// The landing decisions recorded for `task_id`: outcome and reason.
fn decisions(
    acquire: &droppedneedle_acquire::AcquireSetup,
    task_id: &str,
) -> Vec<(String, Option<String>)> {
    acquire.db.db().rows(
        "SELECT outcome, reason_code FROM download_import_decisions WHERE task_id = ?1 \
         ORDER BY decided_at",
        rusqlite::params![task_id],
    )
}

/// MusicBrainz where a title search ranks other editions of the group
/// first, and the group's listing holds them all.
struct Listed {
    releases: Releases,
    /// What the title search answers: every release but the last.
    searched: usize,
}

impl ReleaseSource for Listed {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        let searched = self.searched;
        Box::pin(async move {
            let mut hits = self.releases.search(title, artist).await?;
            hits.truncate(searched);
            Ok(hits)
        })
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.releases.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.releases.canonical_recording(mbid)
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        let items: Vec<Edition> = self
            .releases
            .0
            .iter()
            .filter(|release| {
                query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| release.release_group_id == group)
            })
            .map(|release| Edition {
                release_mbid: release.id.clone(),
                release_group_mbid: release.release_group_id.clone(),
                title: release.title.clone(),
                track_count: release.tracks.len() as u32,
                score: 100,
                ..Edition::default()
            })
            .skip(query.offset as usize)
            .collect();
        let total = items.len() as u64;
        Box::pin(async move {
            Ok(EditionPage {
                items,
                total,
                offset: 0,
            })
        })
    }
}

/// AcoustID hearing one recording in every file, as a landing test
/// scripts it.
struct HearsEverywhere(&'static str);

impl FingerprintSource for HearsEverywhere {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            Ok(files
                .iter()
                .map(|(id, _)| (id.clone(), vec![self.0.to_owned()]))
                .collect())
        })
    }
}

/// AcoustID failing as `down` says until that is cleared, then hearing one
/// recording in every file.
pub(crate) struct Outage {
    pub(crate) down: std::sync::Mutex<Option<AcoustIdUnavailable>>,
    pub(crate) heard: String,
}

impl Outage {
    pub(crate) fn new(down: AcoustIdUnavailable) -> Arc<Self> {
        Arc::new(Self {
            down: Some(down).into(),
            heard: "fe000616-c72c-43d4-8cba-a4083e99636b".to_owned(),
        })
    }

    pub(crate) fn end(&self) {
        *self.down.lock().expect("outage") = None;
    }
}

impl FingerprintSource for Outage {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            if let Some(down) = *self.down.lock().expect("outage") {
                return Err(down);
            }
            Ok(files
                .iter()
                .map(|(id, _)| (id.clone(), vec![self.heard.clone()]))
                .collect())
        })
    }
}

/// A worker holding one finished download of one tagged track, with AcoustID
/// as `outage` says.
async fn landing_during(
    outage: Arc<Outage>,
) -> (
    droppedneedle_acquire::AcquireSetup,
    Arc<DownloadWorker>,
    PathBuf,
    Grounds,
) {
    let LandingRig {
        db,
        platform,
        library,
        music,
        downloads,
        ..
    } = LandingRig::builder().fingerprints(outage).build().await;
    let files = vec![land_file(
        &downloads.join("job"),
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    )];
    let lengths: Vec<Option<u64>> = files.iter().map(|path| length_ms(path)).collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &lengths,
    )]));
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    fixed.serve(&downloads, &files);
    let worker = acquire.worker.clone();
    let handle = serde_json::to_string(&SourceHandle {
        filenames: files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        job_name: "fixed-landing-0".to_owned(),
        ..SourceHandle::new(SourceTag::Plugin("fixed".to_owned()))
    })
    .expect("handle");
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task("landing", GOOD_GROUP), 1.0)?;
            store.insert_attempt(
                "landing-a0",
                "landing",
                "plugin:fixed",
                0,
                "fixed-landing-0",
                &handle,
                AttemptState::InUse,
                1.0,
            )?;
            store.transition_task("landing", TaskStatus::Downloading, 1.0, None)
        })
        .await
        .expect("seed");
    (acquire, worker, music, (platform, db))
}

/// An AcoustID outage makes a tagged download wait (no waits spent, the wait
/// recorded once, nothing against the source) and it lands once AcoustID
/// answers; a steady error may never end, so it spends the landing's waits.
#[tokio::test]
async fn acoustid_errors_wait_or_spend_the_waits() {
    let case = "outage";
    let outage = Outage::new(AcoustIdUnavailable::Unreachable);
    let (acquire, worker, music, _grounds) = landing_during(outage.clone()).await;
    for pass in 1..=12 {
        worker.run_once(pass).await;
        worker.wait_for_landings().await;
    }
    assert_eq!(
        decisions(&acquire, "landing"),
        vec![(
            "deferred".to_owned(),
            Some("acoustid_unavailable".to_owned())
        )],
        "{case}"
    );
    assert!(
        files_under(&music, "flac").is_empty(),
        "{case}: nothing imported"
    );
    let task = acquire.journal.read_task("landing").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Processing, "{case}: it waits");

    outage.end();
    worker.run_once(13).await;
    worker.wait_for_landings().await;
    let task = acquire.journal.read_task("landing").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Completed, "{case}");
    assert_eq!(files_under(&music, "flac").len(), 1, "{case}: it landed");

    let case = "steady error";
    let outage = Outage::new(AcoustIdUnavailable::Refused);
    let (acquire, worker, music, _grounds) = landing_during(outage).await;
    for pass in 1..=12 {
        worker.run_once(pass).await;
        worker.wait_for_landings().await;
    }
    let task = acquire.journal.read_task("landing").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Failed, "{case}");
    assert!(
        files_under(&music, "flac").is_empty(),
        "{case}: nothing imported"
    );
}

/// What AcoustID hears decides an untagged or mismatched file: a failed
/// merge lookup waits, a merged id is audio proof, and a file heard as
/// another recording imports only within 3 s of the track's length.
#[tokio::test]
async fn landing_audio_evidence_decides() {
    // A merge lookup that failed while nothing else proves the files is an
    // outage, not evidence: the landing waits instead of holding them.
    let case = "merge lookup fails";
    let task = NewTask {
        artist_name: "Yan Qing".to_owned(),
        album_title: "The Arrival".to_owned(),
        ..new_task("t-merge-down", GOOD_GROUP)
    };
    let (acquire, music, _platform) = land_heard(
        task,
        &[],
        |downloads| {
            let path = land_file(
                &downloads.join("Some Other Folder"),
                "01 - The Arrival.flac",
                "flac_full_01.flac",
                "The Arrival",
                1,
            );
            untag(&path);
            vec![path]
        },
        |lengths| {
            let mut single = release(GOOD_RELEASE, GOOD_GROUP, &["The Arrival"], lengths);
            single.title = "The Arrival".to_owned();
            single.artists[0].name = "Yan Qing".to_owned();
            Arc::new(Merged {
                releases: Releases(vec![single]),
                retired: RETIRED,
                kept: String::new(),
            })
        },
        // The fake refuses this id, as MusicBrainz down would.
        Some(Arc::new(HearsEverywhere("not-a-musicbrainz-id"))),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-merge-down"),
        vec![(
            "deferred".to_owned(),
            Some("musicbrainz_unavailable".to_owned())
        )],
        "{case}"
    );
    assert!(
        files_under(&music, "flac").is_empty(),
        "{case}: nothing imported"
    );

    // An untagged file heard under an id MusicBrainz merged into the paired
    // track's recording has audio proof of who it is by.
    let case = "heard under a merged id";
    let task = NewTask {
        artist_name: "Yan Qing".to_owned(),
        album_title: "The Arrival".to_owned(),
        ..new_task("t-untagged-merged", GOOD_GROUP)
    };
    let (acquire, music, _platform) = land_heard(
        task,
        &[],
        |downloads| {
            let path = land_file(
                &downloads.join("Some Other Folder"),
                "01 - The Arrival.flac",
                "flac_full_01.flac",
                "The Arrival",
                1,
            );
            untag(&path);
            vec![path]
        },
        |lengths| {
            let mut single = release(GOOD_RELEASE, GOOD_GROUP, &["The Arrival"], lengths);
            single.title = "The Arrival".to_owned();
            single.artists[0].name = "Yan Qing".to_owned();
            let kept = single.tracks[0].recording_id.clone();
            Arc::new(Merged {
                releases: Releases(vec![single]),
                retired: RETIRED,
                kept,
            })
        },
        Some(Arc::new(HearsEverywhere(RETIRED))),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-untagged-merged"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "flac").len(), 1, "{case}");

    // A file heard as another recording imports only within 3 s of the
    // track's length, as copies of one master are: 2 s off imports, 5 s off
    // is held.
    let case = "heard as another recording";
    let (acquire, music, _platform) = land_heard(
        new_task("t-heard", GOOD_GROUP),
        &[],
        |downloads| {
            let folder = downloads.join("dummy");
            vec![
                land_file(
                    &folder,
                    "01 - Mysterons.flac",
                    "flac_full_01.flac",
                    "Mysterons",
                    1,
                ),
                land_file(
                    &folder,
                    "02 - Sour Times.flac",
                    "flac_full_02.flac",
                    "Sour Times",
                    2,
                ),
            ]
        },
        |lengths| {
            let lengths = [
                lengths[0].map(|ms| ms + 5_000),
                lengths[1].map(|ms| ms + 2_000),
            ];
            Arc::new(Releases(vec![release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons", "Sour Times"],
                &lengths,
            )]))
        },
        // The recording in the recorded AcoustID answer
        // (fixtures/acoustid/batch_lookup.json).
        Some(Arc::new(HearsEverywhere(
            "fe000616-c72c-43d4-8cba-a4083e99636b",
        ))),
    )
    .await;
    assert!(
        !music.join("Portishead/Dummy/0101 Mysterons.flac").exists(),
        "{case}"
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file(),
        "{case}"
    );
    let held: Vec<(String,)> = acquire.db.db().rows(
        "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-heard'",
        [],
    );
    assert_eq!(held, vec![("fingerprint_mismatch".to_owned(),)], "{case}");
}

/// POST or GET one held-import route as `principal`.
async fn held_call(
    acquire: &droppedneedle_acquire::AcquireSetup,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    principal: &Principal,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt as _;
    let mut request = axum::http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            axum::body::Body::from(body.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let request = request.body(body).expect("request");
    let router = droppedneedle_acquire::held::http::routes()
        .with_state(acquire.held.clone())
        .into_router();
    let response = with_test_principal(router, principal.clone())
        .oneshot(request)
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

pub(crate) fn files_under(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path, extension));
        } else if path.extension().is_some_and(|ext| ext == extension) {
            found.push(path);
        }
    }
    found
}

// A held upgrade file a person imports replaces the library's weaker copy,
// which goes to the recycle bin (never deleted); another user's held file
// answers 404; a discarded file is deleted and leaves the list.
#[tokio::test]
async fn held_files_import_as_upgrades_or_discard() {
    let release = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &[None, None],
    );
    let first = release.tracks[0].clone();
    let (rig, acquire, fixed) = LandingRig::with_releases(vec![release]).await;
    rig.db.add_user("u-bob", "Bob", "user").await.expect("user");
    // Cid never chose a display name, so their name stays private.
    rig.db.add_user("u-cid", "Cid", "user").await.expect("user");
    rig.db
        .write("test.names", |tx| {
            tx.execute(
                "UPDATE auth_users SET display_name_chosen = 1 WHERE id IN ('u-ada', 'u-bob')",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("names");
    let LandingRig {
        db: _db,
        dir,
        platform: _platform,
        library: _library,
        music,
        ..
    } = rig;
    let worker = |paths: Vec<PathBuf>| {
        fixed.serve(&dir.join("downloads"), &paths);
        acquire.worker.clone()
    };

    // The library holds an MP3 of the first track, from an earlier download.
    let mp3 = land_file(
        &dir.join("downloads/mp3"),
        "01 - Mysterons.mp3",
        "mp3_full_01.mp3",
        "Mysterons",
        1,
    );
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-mp3", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    let mp3_worker = worker(vec![mp3]);
    for pass in 1..10 {
        mp3_worker.run_once(pass).await;
        mp3_worker.wait_for_landings().await;
        let task = acquire.journal.read_task("t-mp3").await.unwrap().unwrap();
        if task.status.is_terminal() {
            break;
        }
    }
    let old_copy = music.join("Portishead/Dummy/0101 Mysterons.mp3");
    assert!(old_copy.is_file(), "the MP3 is in the library");

    // A better FLAC of that track waits as a held upgrade file, plus one
    // held file of someone else's and one to discard.
    let held_dir = acquire.held.folders().held.clone();
    let flac = land_file(&held_dir, "up.flac", "flac_full_01.flac", "Mysterons", 1);
    let spare = land_file(&held_dir, "spare.flac", "flac_full_02.flac", "Roads", 2);
    // And an upgrade file that cannot be read as audio.
    let broken = held_dir.join("broken.flac");
    std::fs::write(&broken, b"not audio").expect("broken file");
    let (track_id, recording_id) = (first.id.clone(), first.recording_id.clone());
    let name = |path: &PathBuf| {
        path.file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned()
    };
    let (flac, spare, broken) = (name(&flac), name(&spare), name(&broken));
    let seeded: Vec<(i64, i64)> = acquire
        .db
        .write("test.held", move |tx| {
            let mut ids = Vec::new();
            for (entry, user, path, reason) in [
                (1, "u-ada", &flac, "no_better_than_yours"),
                (2, "u-bob", &flac, "no_better_than_yours"),
                (1, "u-ada", &spare, "tag_mismatch"),
                (1, "u-ada", &broken, "no_better_than_yours"),
            ] {
                tx.execute(
                    "INSERT OR IGNORE INTO acquire_held_entries (id, user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) \
                     VALUES (?1, ?2, 'download', ?3, ?4, 'held', 1, 2)",
                    rusqlite::params![entry, user, format!("album:{GOOD_GROUP}"), GOOD_GROUP],
                )?;
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, track_number, \
                     disc_number, reason, source, source_task_id, state, created_at) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, ?6, 'soulseek', 't-up', \
                     'held', 1)",
                    rusqlite::params![entry, path, GOOD_RELEASE, track_id, recording_id, reason],
                )?;
                ids.push((entry, tx.last_insert_rowid()));
            }
            // Entries with no files still carry their owner's label.
            for (id, owner, origin) in [(3, Some("u-cid"), "download"), (4, None, "import_folder")]
            {
                tx.execute(
                    "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'held', 1, \
                             CASE WHEN ?3 = 'import_folder' THEN NULL ELSE 2 END)",
                    rusqlite::params![id, owner, origin, format!("album:{GOOD_GROUP}"), GOOD_GROUP],
                )?;
            }
            Ok(ids)
        })
        .await
        .expect("held rows");
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let admin = &test_principal("u-root", Role::Admin, "sess-root", SessionKind::Standard);
    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?all=true", None, admin).await;
    assert_eq!(status, 200, "{body}");
    let entries = body["items"].as_array().expect("items");
    let bob = entries
        .iter()
        .find(|entry| entry["id"] == 2)
        .expect("bobs entry");
    assert_eq!(bob["user_id"], "u-bob", "{body}");
    assert_eq!(bob["user_name"], "Bob", "{body}");
    let own = entries
        .iter()
        .find(|entry| entry["id"] == 1)
        .expect("adas entry");
    assert_eq!(own["user_id"], "u-ada", "{body}");
    assert_eq!(own["user_name"], "Ada", "{body}");
    let private = entries
        .iter()
        .find(|entry| entry["id"] == 3)
        .expect("cids entry");
    assert_eq!(private["user_id"], "u-cid", "{body}");
    assert_eq!(private["user_name"], "No display name", "{body}");
    let import_folder = entries
        .iter()
        .find(|entry| entry["id"] == 4)
        .expect("import folder entry");
    assert!(import_folder["user_id"].is_null(), "{body}");
    assert!(import_folder["user_name"].is_null(), "{body}");
    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?all=true", None, ada).await;
    assert_eq!(status, 200, "{body}");
    let ada_entries = body["items"].as_array().expect("items");
    assert_eq!(
        ada_entries.len(),
        1,
        "non-admin ?all=true stays scoped: {body}"
    );
    assert_eq!(ada_entries[0]["id"], 1, "{body}");
    assert_eq!(ada_entries[0]["user_id"], "u-ada", "{body}");
    assert_eq!(ada_entries[0]["user_name"], "Ada", "{body}");
    let only = |file: i64| Some(serde_json::json!({ "file_ids": [file] }));

    let import = |entry: i64| format!("/api/v3/held/{entry}/import");
    let (status, _) = held_call(
        &acquire,
        "POST",
        &import(seeded[1].0),
        only(seeded[1].1),
        ada,
    )
    .await;
    assert_eq!(status, 404, "someone else's held file is not found");

    let (status, body) = held_call(
        &acquire,
        "POST",
        &import(seeded[0].0),
        only(seeded[0].1),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    let new_copy = music.join("Portishead/Dummy/0101 Mysterons.flac");
    assert!(new_copy.is_file(), "the FLAC replaced it: {body}");
    assert!(!old_copy.exists(), "the MP3 left the album folder");
    let recycled = files_under(&music.join(".recycle"), "mp3");
    assert_eq!(recycled.len(), 1, "the MP3 went to the recycle bin");
    let formats: Vec<String> = acquire.db.db().column(
        "SELECT file_format FROM local_tracks WHERE availability = 'indexed' \
         AND relative_path LIKE '%Mysterons%'",
        [],
    );
    assert_eq!(formats, vec!["flac".to_owned()]);

    let discard = format!("/api/v3/held/{}/discard", seeded[2].0);
    let (status, body) = held_call(&acquire, "POST", &discard, only(seeded[2].1), ada).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !held_dir.join("spare.flac").exists(),
        "discarded file deleted"
    );

    // An upgrade file whose quality cannot be read is refused, never taken
    // for "no better" and deleted: the file and its row stay.
    let (status, body) = held_call(
        &acquire,
        "POST",
        &import(seeded[3].0),
        only(seeded[3].1),
        ada,
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert!(
        held_dir.join("broken.flac").is_file(),
        "unreadable file kept"
    );
    assert!(new_copy.is_file(), "the library copy is untouched");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200);
    let entries = body["items"].as_array().cloned().unwrap_or_default();
    assert_eq!(entries.len(), 1, "one entry for the album: {body}");
    let left: Vec<i64> = entries[0]["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file["id"].as_i64())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(left, vec![seeded[3].1], "{body}");

    // Re-check asks AcoustID once and forwards the answer into intake: a
    // length-vouched replacing file is strictly re-held as
    // fingerprint_unconfirmed, and the response names that reason.
    let flac_ms = length_ms(&fixture("flac_full_01.flac"));
    let recheck_release =
        crate::acquire_landing::release(GOOD_RELEASE, GOOD_GROUP, &["Mysterons"], &[flac_ms]);
    let recheck_track = recheck_release.tracks[0].clone();
    let wrong = "fe000616-c72c-43d4-8cba-a4083e99636b".to_owned();
    let fingerprints = CountingFingerprints::new(HashMap::from([(String::new(), vec![wrong])]));
    let recheck_rig = LandingRigBuilder::new()
        .fingerprints(fingerprints.clone())
        .build()
        .await;
    let (recheck_acquire, recheck_fixed) = recheck_rig.serving_releases(vec![recheck_release]);
    let recheck_mp3 = land_file(
        &recheck_rig.dir.join("downloads/mp3"),
        "01 - Mysterons.mp3",
        "mp3_full_01.mp3",
        "Mysterons",
        1,
    );
    recheck_acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-recheck-mp3", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    recheck_fixed.serve(&recheck_rig.dir.join("downloads"), &[recheck_mp3]);
    for pass in 1..10 {
        recheck_acquire.worker.run_once(pass).await;
        recheck_acquire.worker.wait_for_landings().await;
        let task = recheck_acquire
            .journal
            .read_task("t-recheck-mp3")
            .await
            .unwrap()
            .unwrap();
        if task.status.is_terminal() {
            break;
        }
    }
    let recheck_old = recheck_rig
        .music
        .join("Portishead/Dummy/0101 Mysterons.mp3");
    assert!(recheck_old.is_file(), "the mp3 is in the library");
    let recheck_held_dir = recheck_acquire.held.folders().held.clone();
    let recheck_flac = land_file(
        &recheck_held_dir,
        "recheck.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let recheck_name = recheck_flac
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    let seconds = flac_ms.map(|ms| ms as f64 / 1000.0);
    let (recheck_entry, recheck_file): (i64, i64) = recheck_acquire
        .db
        .write("test.held", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) \
                 VALUES (1, 'u-ada', 'download', ?1, ?2, 'held', 1, 2)",
                rusqlite::params![format!("album:{GOOD_GROUP}"), GOOD_GROUP],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 release_mbid, release_track_mbid, recording_mbid, track_number, \
                 disc_number, reason, source, source_task_id, state, created_at, \
                 duration_seconds, expected_duration_seconds) \
                 VALUES (1, 'held', ?1, ?1, ?2, ?3, ?4, 1, 1, 'fingerprint_mismatch', \
                 'soulseek', 't-recheck-mp3', 'held', 1, ?5, ?6)",
                rusqlite::params![
                    recheck_name,
                    GOOD_RELEASE,
                    recheck_track.id,
                    recheck_track.recording_id,
                    seconds,
                    seconds
                ],
            )?;
            Ok((1, tx.last_insert_rowid()))
        })
        .await
        .expect("held row");
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let before_recheck = fingerprints.calls();
    let (status, body) = held_call(
        &recheck_acquire,
        "POST",
        &format!("/api/v3/held/{recheck_entry}/recheck"),
        Some(serde_json::json!({ "file_ids": [recheck_file] })),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["still_held"], 1, "{body}");
    assert_eq!(
        body["message"],
        format!(
            "{} {}",
            Reason::FingerprintUnconfirmed.message(),
            Reason::FingerprintUnconfirmed.action()
        ),
        "{body}"
    );
    assert_eq!(
        fingerprints.calls() - before_recheck,
        1,
        "Re-check must ask AcoustID once and forward the answer into intake"
    );
    assert!(recheck_old.is_file(), "the library copy stays");
    let stored: String = recheck_acquire.db.db().one(
        "SELECT reason FROM acquire_held_files WHERE id = ?1",
        rusqlite::params![recheck_file],
    );
    assert_eq!(stored, "fingerprint_unconfirmed");
}

// Bulk import takes only the files an entry offers Import or Retry for, and
// those no better than yours. A single found only on its album and a file
// paired with no track stay held, and an entry with nothing it can take is
// left alone with its reason. A file AcoustID does not confirm never replaces
// a library copy in bulk: it waits for its own "Use this file".
#[tokio::test]
async fn bulk_import_takes_only_the_files_it_may() {
    let release = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times", "Strangers", "Roads", "Glory Box"],
        &[None, None, None, None, None],
    );
    let (first, second, third, fourth, fifth) = (
        release.tracks[0].clone(),
        release.tracks[1].clone(),
        release.tracks[2].clone(),
        release.tracks[3].clone(),
        release.tracks[4].clone(),
    );
    let (rig, acquire, fixed) = LandingRig::with_releases(vec![release]).await;
    let LandingRig {
        db: _db,
        dir,
        platform: _platform,
        library: _library,
        music,
        ..
    } = rig;

    // The library holds MP3s of the first and fourth tracks.
    let mp3 = land_file(
        &dir.join("downloads/mp3"),
        "01 - Mysterons.mp3",
        "mp3_full_01.mp3",
        "Mysterons",
        1,
    );
    let roads_mp3 = land_file(
        &dir.join("downloads/mp3-roads"),
        "04 - Roads.mp3",
        "mp3_full_01.mp3",
        "Roads",
        4,
    );
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-mp3", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    fixed.serve(&dir.join("downloads"), &[mp3, roads_mp3]);
    for pass in 1..10 {
        acquire.worker.run_once(pass).await;
        acquire.worker.wait_for_landings().await;
        let task = acquire.journal.read_task("t-mp3").await.unwrap().unwrap();
        if task.status.is_terminal() {
            break;
        }
    }
    assert!(music.join("Portishead/Dummy/0101 Mysterons.mp3").is_file());
    assert!(music.join("Portishead/Dummy/0104 Roads.mp3").is_file());

    // Entry 1, an upload: the third track, which the library lacks (Import),
    // the second track found only as its album's (Get it from the album) and
    // a file paired with no track (Match). Entry 2: only a single found on
    // its album. Entry 3: a better FLAC of the first track, held because
    // AcoustID heard another recording. Entry 4: two files held for
    // AcoustID's doubt, one replacing the fourth track and one adding the
    // second. Entry 5: a replacing file held for AcoustID's doubt plus a
    // weak-match file adding the fifth track.
    let held_dir = acquire.held.folders().held.clone();
    land_file(&held_dir, "new.flac", "flac_full_01.flac", "Strangers", 3);
    land_file(&held_dir, "up.flac", "flac_full_01.flac", "Mysterons", 1);
    land_file(
        &held_dir,
        "single.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    land_file(&held_dir, "loose.flac", "flac_full_02.flac", "Roads", 3);
    land_file(
        &held_dir,
        "other.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    land_file(&held_dir, "up-roads.flac", "flac_full_01.flac", "Roads", 4);
    land_file(
        &held_dir,
        "new-sour.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    land_file(
        &held_dir,
        "mixed-up.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    land_file(
        &held_dir,
        "mixed-new.flac",
        "flac_full_02.flac",
        "Glory Box",
        5,
    );
    let [one, two, three, four, five] =
        [(first, 1), (second, 2), (third, 3), (fourth, 4), (fifth, 5)]
            .map(|(track, position)| (track.id, track.recording_id, position));
    let files: Vec<i64> = acquire
        .db
        .write("test.held", move |tx| {
            for (entry, origin, key) in [
                (1, "upload", format!("album:{GOOD_GROUP}")),
                (2, "download", "track:2".to_owned()),
                (3, "download", "track:1".to_owned()),
                (4, "download", "track:4".to_owned()),
                (5, "download", "track:5".to_owned()),
            ] {
                tx.execute(
                    "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) \
                     VALUES (?1, 'u-ada', ?2, ?3, ?4, 'held', 1, 2)",
                    rusqlite::params![entry, origin, key, GOOD_GROUP],
                )?;
            }
            let mut ids = Vec::new();
            for (entry, path, track, reason) in [
                (1, "new.flac", Some(&three), "weak_match"),
                (1, "single.flac", Some(&two), "album_version_only"),
                (1, "loose.flac", None, "tag_mismatch"),
                (2, "other.flac", Some(&two), "album_version_only"),
                (3, "up.flac", Some(&one), "fingerprint_mismatch"),
                (4, "up-roads.flac", Some(&four), "fingerprint_unconfirmed"),
                (4, "new-sour.flac", Some(&two), "fingerprint_unconfirmed"),
                (5, "mixed-up.flac", Some(&one), "fingerprint_unconfirmed"),
                (5, "mixed-new.flac", Some(&five), "weak_match"),
            ] {
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, track_number, \
                     disc_number, reason, source, source_task_id, state, created_at) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, ?6, 1, ?7, 'soulseek', 't-up', \
                     'held', 1)",
                    rusqlite::params![
                        entry,
                        path,
                        GOOD_RELEASE,
                        track.map(|t| t.0.clone()),
                        track.map(|t| t.1.clone()),
                        track.map(|t| t.2),
                        reason
                    ],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            Ok(ids)
        })
        .await
        .expect("held rows");
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);

    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/bulk",
        Some(serde_json::json!({ "entry_ids": [1, 2, 3], "action": "import" })),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let results = body["results"].as_array().cloned().unwrap_or_default();
    assert_eq!(results.len(), 3, "{body}");
    assert_eq!(results[0]["status"], "done", "{body}");
    assert_eq!(results[0]["done"]["imported"], 1, "{body}");
    assert_eq!(results[1]["status"], "failed", "{body}");
    assert!(
        results[1]["done"].is_null(),
        "nothing taken from entry 2: {body}"
    );
    assert_eq!(results[2]["status"], "failed", "{body}");
    let (yours, better) = (
        music.join("Portishead/Dummy/0101 Mysterons.mp3"),
        music.join("Portishead/Dummy/0101 Mysterons.flac"),
    );
    assert!(yours.is_file() && !better.exists(), "your copy stays");
    assert!(music.join("Portishead/Dummy/0103 Strangers.flac").is_file());
    let second_copies: Vec<String> = acquire.db.db().column(
        "SELECT relative_path FROM local_tracks WHERE availability = 'indexed' \
         AND relative_path LIKE '%Sour Times%'",
        [],
    );
    assert!(second_copies.is_empty(), "{second_copies:?}");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200);
    let entries = body["items"].as_array().cloned().unwrap_or_default();
    let entry3 = entries
        .iter()
        .find(|entry| entry["id"] == 3)
        .expect("entry 3");
    assert_eq!(entry3["bulk_importable"], false, "{body}");
    let still: Vec<serde_json::Value> = entries
        .iter()
        .flat_map(|entry| entry["files"].as_array().cloned().unwrap_or_default())
        .collect();
    let mut left: Vec<i64> = still
        .iter()
        .filter_map(|file| file["id"].as_i64())
        .collect();
    left.sort_unstable();
    assert_eq!(left, files[1..].to_vec(), "{body}");
    for name in ["single.flac", "loose.flac", "other.flac"] {
        assert!(held_dir.join(name).is_file(), "{name} kept");
    }

    // An empty body names no files: it must not overrule AcoustID.
    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/3/import",
        Some(serde_json::json!({})),
        ada,
    )
    .await;
    assert_eq!(
        status, 409,
        "an empty-body import does not overrule AcoustID: {body}"
    );
    assert!(yours.is_file() && !better.exists(), "your copy stays");

    // Its own button replaces the copy.
    let doubted = still.iter().find(|file| file["original_name"] == "up.flac");
    assert_eq!(
        doubted.map(|file| file["reason"].clone()),
        Some(serde_json::json!("fingerprint_unconfirmed")),
        "{body}"
    );
    assert_eq!(
        doubted.map(|file| file["actions"].clone()),
        Some(serde_json::json!(["use_this_file", "recheck"])),
        "{body}"
    );

    // A mixed selection does not overrule AcoustID for the doubted file.
    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/5/import",
        Some(serde_json::json!({ "file_ids": [files[7], files[8]] })),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    assert_eq!(body["still_held"], 1, "{body}");
    assert!(
        yours.is_file() && !better.exists(),
        "mixed file_ids do not overrule AcoustID"
    );
    assert!(music.join("Portishead/Dummy/0105 Glory Box.flac").is_file());

    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/3/import",
        Some(serde_json::json!({ "file_ids": [files[4]] })),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    assert!(better.is_file() && !yours.exists(), "the file replaced it");

    // Multi-file Use anyway replaces the fourth track and adds the second
    // in one confirmation.
    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/4/import",
        Some(serde_json::json!({ "file_ids": [files[5], files[6]] })),
        ada,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["imported"], 2, "{body}");
    assert!(music.join("Portishead/Dummy/0104 Roads.flac").is_file());
    assert!(
        !music.join("Portishead/Dummy/0104 Roads.mp3").exists(),
        "the mp3 left the album folder"
    );
    assert!(
        music
            .join("Portishead/Dummy/0102 Sour Times.flac")
            .is_file()
    );
}

/// An import a restart cut off after the library took the file: once the
/// library's writes settle, the prune marks that file imported and gives
/// the entry back with the file that did not go in. Nothing is placed a
/// second time. Ada, whose adds wait for an admin, pressed it herself, so
/// the album waits as her ask; an admin's press of the other file
/// approves it.
#[tokio::test]
async fn a_held_import_cut_off_by_a_restart_never_places_its_file_twice() {
    let rig = LandingRig::new().await;
    rig.db
        .add_user("u-admin", "Admin", "admin")
        .await
        .expect("admin");
    rig.db
        .write("test.restricted", |tx| {
            tx.execute(
                "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 \
                 WHERE id = 'u-ada'",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("restricted");
    let release = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &[None, None],
    );
    let tracks = release.tracks.clone();
    let acquire = rig.acquire_over(Arc::new(Releases(vec![release])));
    let LandingRig {
        db: _db,
        platform: _platform,
        library: _library,
        music,
        ..
    } = rig;
    let held_dir = acquire.held.folders().held.clone();
    let first = land_file(&held_dir, "first.flac", "flac_full_01.flac", "Mysterons", 1);
    land_file(
        &held_dir,
        "second.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    let bytes = std::fs::read(&first).expect("held copy");
    let seeded: Vec<i64> = acquire
        .db
        .write("test.held", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) VALUES (1, 'u-ada', \
                 'download', ?1, ?2, 'held', 1, 9999999999999)",
                rusqlite::params![format!("album:{GOOD_GROUP}"), GOOD_GROUP],
            )?;
            // Ada picked the album in a search, so she waits for it.
            tx.execute(
                "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
                 album_title, status, origin, retry_count, created_at, updated_at) VALUES \
                 ('t-picked', 'u-ada', ?1, 'Portishead', 'Dummy', 'completed', 'user', 0, 1, 1)",
                [GOOD_GROUP],
            )?;
            tx.execute(
                "INSERT INTO acquire_album_waits (request_key, user_id, \
                 approved, asked_at) VALUES (?1, 'u-ada', 0, 1)",
                [GOOD_GROUP],
            )?;
            let mut ids = Vec::new();
            for (name, track) in [("first.flac", &tracks[0]), ("second.flac", &tracks[1])] {
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, disc_number, \
                     track_number, reason, source, state, created_at, source_task_id) \
                     VALUES (1, 'held', ?1, ?1, ?2, ?3, ?4, 1, ?5, 'weak_match', 'soulseek', \
                     'held', 1, 't-picked')",
                    rusqlite::params![
                        name,
                        GOOD_RELEASE,
                        track.id,
                        track.recording_id,
                        track.position
                    ],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            Ok(ids)
        })
        .await
        .expect("held rows");
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: false,
    };
    acquire
        .held
        .import(&viewer, 1, Some(vec![seeded[0]]), "u-ada")
        .await
        .expect("imported");
    let placed = music.join("Portishead/Dummy/0101 Mysterons.flac");
    assert!(placed.is_file(), "the file went in");
    let holding = |db: &AcquireDb| -> String {
        db.db().one(
            "SELECT group_concat(user_id || ' ' || state) FROM (SELECT user_id, state \
             FROM library_user_albums ORDER BY user_id)",
            [],
        )
    };
    assert_eq!(holding(&acquire.db), "u-ada asked", "her own press waits");

    // The server stopped after the library took the file and before the
    // held list recorded it: the entry is still claimed, the file still
    // held, its copy still there.
    std::fs::write(&first, &bytes).expect("held copy back");
    acquire
        .db
        .write("test.crash", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'placing', resolved_at = NULL",
                [],
            )?;
            tx.execute(
                "UPDATE acquire_held_files SET state = 'held', resolved_at = NULL",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("cut off");

    acquire.held.recover().await;
    acquire.held.tend().await;
    let states: Vec<(String, String)> = acquire.db.db().rows(
        "SELECT f.state, e.state FROM acquire_held_files f \
         JOIN acquire_held_entries e ON e.id = f.entry_id ORDER BY f.id",
        [],
    );
    assert_eq!(
        states,
        vec![
            ("imported".to_owned(), "held".to_owned()),
            ("held".to_owned(), "held".to_owned()),
        ],
        "the file that went in is imported; the other waits"
    );
    assert!(!first.exists(), "the placed file's held copy is removed");
    assert!(held_dir.join("second.flac").is_file());
    let copies: i64 = acquire.db.db().one(
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed' \
         AND title = 'Mysterons'",
        [],
    );
    assert_eq!(copies, 1, "placed once");
    assert!(files_under(&music.join(".recycle"), "flac").is_empty());

    let admin = HeldViewer {
        user_id: "u-admin".to_owned(),
        admin: true,
    };
    acquire
        .held
        .import(&admin, 1, Some(vec![seeded[1]]), "u-admin")
        .await
        .expect("imported by an admin");
    assert_eq!(
        holding(&acquire.db),
        "u-ada added,u-admin added",
        "an admin's press approves the album for everyone it lands for"
    );
}

/// AcoustID that says when a call arrives and answers (unreachable) only
/// once let through, so a test can cut a request off in the middle.
#[derive(Default)]
struct HeldUp {
    arrived: tokio::sync::Notify,
    through: tokio::sync::Notify,
}

impl FingerprintSource for HeldUp {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            self.arrived.notify_one();
            self.through.notified().await;
            Err(AcoustIdUnavailable::Unreachable)
        })
    }
}

/// A Re-check whose request goes away while AcoustID is still answering
/// (a closed tab, a proxy giving up) runs to its end and gives the entry
/// back, so its buttons are not refused as already being handled.
#[tokio::test]
async fn a_held_action_its_request_dropped_still_gives_the_entry_back() {
    let acoustid = Arc::new(HeldUp::default());
    let rig = LandingRig::builder()
        .no_root()
        .fingerprints(acoustid.clone())
        .build()
        .await;
    let release = release(GOOD_RELEASE, GOOD_GROUP, &["Mysterons"], &[None]);
    let track = release.tracks[0].clone();
    let acquire = rig.acquire_over(Arc::new(Releases(vec![release])));
    let held_dir = acquire.held.folders().held.clone();
    land_file(&held_dir, "heard.flac", "flac_full_01.flac", "Mysterons", 1);
    let file: i64 = acquire
        .db
        .write("test.held", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) VALUES (1, 'u-ada', \
                 'download', ?1, ?2, 'held', 1, 9999999999999)",
                rusqlite::params![format!("album:{GOOD_GROUP}"), GOOD_GROUP],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 release_mbid, release_track_mbid, recording_mbid, disc_number, \
                 track_number, reason, source, state, created_at) VALUES (1, 'held', \
                 'heard.flac', 'heard.flac', ?1, ?2, ?3, 1, 1, 'fingerprint_mismatch', \
                 'soulseek', 'held', 1)",
                rusqlite::params![GOOD_RELEASE, track.id, track.recording_id],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .await
        .expect("held rows");
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let entry_state = || -> String {
        acquire
            .db
            .db()
            .one("SELECT state FROM acquire_held_entries WHERE id = 1", [])
    };

    let recheck = held_call(
        &acquire,
        "POST",
        "/api/v3/held/1/recheck",
        Some(serde_json::json!({ "file_ids": [file] })),
        ada,
    );
    tokio::select! {
        (status, body) = recheck => panic!("answered before AcoustID did: {status} {body}"),
        () = acoustid.arrived.notified() => {}
    }
    assert_eq!(entry_state(), "placing", "the re-check holds its claim");

    // The request is gone; AcoustID answers now.
    let mut commits = acquire.db.db().commits();
    acoustid.through.notify_one();
    let given_back = async {
        while entry_state() == "placing" {
            commits.changed().await.expect("write lane");
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), given_back)
        .await
        .expect("the entry is given back once the re-check ends");
    assert_eq!(entry_state(), "held");
}

/// A discard a restart cut off after it removed the copy: the row is
/// discarded with it. While the held folder itself is not there nothing is
/// judged gone.
#[tokio::test]
async fn a_cut_off_entry_loses_a_row_whose_copy_is_gone() {
    let rig = SingleRig::new(0, None).await;
    let acquire = &rig.acquire;
    let held_dir = acquire.held.folders().held.clone();
    acquire
        .db
        .write("test.held", |tx| {
            tx.execute_batch(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) VALUES (1, 'u-ada', \
                 'download', 'album:g', 'g', 'placing', 1, 9999999999999); \
                 INSERT INTO acquire_held_files (entry_id, root, path, original_name, reason, \
                 source, state, created_at) VALUES (1, 'held', 'gone.flac', 'gone.flac', \
                 'weak_match', 'soulseek', 'held', 1);",
            )?;
            Ok(())
        })
        .await
        .expect("held rows");
    let state = || async {
        let state: String = acquire
            .db
            .db()
            .one("SELECT state FROM acquire_held_files", []);
        state
    };

    let _ = std::fs::remove_dir_all(&held_dir);
    acquire.held.recover().await;
    acquire.held.tend().await;
    assert_eq!(state().await, "held", "no folder says nothing about a file");

    std::fs::create_dir_all(&held_dir).expect("held folder back");
    acquire
        .db
        .write("test.claim", |tx| {
            tx.execute("UPDATE acquire_held_entries SET state = 'placing'", [])?;
            Ok(())
        })
        .await
        .expect("claimed");
    acquire.held.recover().await;
    acquire.held.tend().await;
    assert_eq!(state().await, "discarded");
}

/// The 90-day prune: an entry past its expiry loses its held copies and
/// nothing else, a library file and a downloads folder file of the same
/// name stay, an entry an action holds is skipped, and an expired upload
/// leaves its drop item discarded.
#[tokio::test]
async fn expired_entries_lose_their_held_copies_and_nothing_else() {
    let (acquire, dir, _auth) = bare_acquire().await;
    let folders = acquire.held.folders().clone();
    for (folder, name) in [
        (folders.held.clone(), "old.flac"),
        (folders.held.clone(), "busy.flac"),
        (dir.join("music"), "old.flac"),
        (dir.join("downloads"), "old.flac"),
        (folders.drop.join("job-old"), "up.flac"),
    ] {
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join(name), b"audio").expect("file");
    }
    let staging = folders.drop.join("job-old").to_string_lossy().into_owned();
    acquire
        .db
        .write("test.held", move |tx| {
            tx.execute_batch(
                "INSERT INTO drop_import_jobs (id, user_id, user_name, status, created_at, \
                 upload_name, staging_dir) VALUES ('job-old', 'u-ada', 'Ada', 'completed', 1.0, \
                 'up.zip', 'STAGING'); \
                 INSERT INTO drop_import_items (id, job_id, folder_name, status, updated_at) \
                 VALUES (7, 'job-old', 'Up', 'needs_review', 1.0); \
                 INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, \
                 drop_item_id, created_at, expires_at) VALUES \
                 (1, 'u-ada', 'download', 'album:rg-old', 'held', NULL, 1, 2), \
                 (2, 'u-ada', 'download', 'album:rg-busy', 'placing', NULL, 1, 2), \
                 (3, 'u-ada', 'upload', 'upload:7', 'held', 7, 1, 2), \
                 (4, 'u-ada', 'download', 'album:rg-new', 'held', NULL, 1, 9999999999999); \
                 INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, \
                 reason, state, created_at) VALUES \
                 (1, 'held', 'old.flac', 'old.flac', 'soulseek', 'weak_match', 'held', 1), \
                 (2, 'held', 'busy.flac', 'busy.flac', 'soulseek', 'weak_match', 'held', 1), \
                 (3, 'drop', 'job-old/up.flac', 'up.flac', 'upload', 'no_album_match', 'held', 1), \
                 (4, 'held', 'new.flac', 'new.flac', 'soulseek', 'weak_match', 'held', 1);"
                    .replace("STAGING", &staging)
                    .as_str(),
            )?;
            Ok(())
        })
        .await
        .expect("held rows");

    assert_eq!(acquire.held.tend().await, 2);
    let states: Vec<(i64, String)> = acquire
        .db
        .db()
        .rows("SELECT id, state FROM acquire_held_entries ORDER BY id", []);
    assert_eq!(
        states,
        vec![
            (1, "expired".to_owned()),
            (2, "placing".to_owned()),
            (3, "expired".to_owned()),
            (4, "held".to_owned()),
        ]
    );
    assert!(
        !folders.held.join("old.flac").exists(),
        "the held copy went"
    );
    assert!(dir.join("music/old.flac").is_file(), "a library file stays");
    assert!(dir.join("downloads/old.flac").is_file(), "a download stays");
    assert!(
        folders.held.join("busy.flac").is_file(),
        "an entry in use is skipped"
    );
    assert!(
        !folders.drop.join("job-old/up.flac").exists(),
        "the upload went"
    );
    let item: String = acquire
        .db
        .db()
        .one("SELECT status FROM drop_import_items WHERE id = 7", []);
    assert_eq!(item, "discarded");
    assert_eq!(
        acquire.held.tend().await,
        0,
        "a second pass changes nothing"
    );
}

/// What a bundle from [`acquire_over`] runs on and must not outlive: its
/// platform, and the scratch database whose folder goes with the last
/// handle.
type Grounds = (droppedneedle_kernel::platform::Platform, AcquireDb);

/// The production acquire bundle over `platform`, finished downloads
/// landing through `landing`.
fn acquire_over(
    platform: &droppedneedle_kernel::platform::Platform,
    library: &LibrarySetup,
    landing: Arc<dyn LandingLibrary>,
) -> droppedneedle_acquire::AcquireSetup {
    crate::common::bundles::acquire_on(platform, library, landing)
}

/// An acquire bundle over a library with no folder, its scratch folder,
/// and the scratch database that must live as long as the bundle.
async fn bare_acquire() -> (droppedneedle_acquire::AcquireSetup, PathBuf, AcquireDb) {
    let rig = LandingRig::without_root().await;
    let landing = Arc::new(LibraryLanding::new(
        &rig.library,
        rig.library.imports.releases.clone(),
    ));
    let acquire = acquire_over(&rig.platform, &rig.library, landing);
    (acquire, rig.dir, rig.db)
}

/// Land `landed` for a fresh task and return the rejection code, if any.
async fn rejection_code(
    acquire: &droppedneedle_acquire::AcquireSetup,
    task_id: &'static str,
    landed: Landed,
) -> Option<Reason> {
    rejection(acquire, task_id, landed, false)
        .await
        .map(|rejection| rejection.code)
}

/// Land `landed` for a fresh task and return the rejection, if any.
async fn rejection(
    acquire: &droppedneedle_acquire::AcquireSetup,
    task_id: &'static str,
    landed: Landed,
    patient: bool,
) -> Option<Rejection> {
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task(task_id, GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    let task = acquire.journal.read_task(task_id).await.unwrap().unwrap();
    match acquire
        .landing
        .land(&task, None, landed, patient)
        .await
        .result
    {
        LandingResult::Rejected(rejection) => Some(rejection),
        _ => None,
    }
}

/// A finished download is only read from inside its client's downloads
/// folder. A link standing in for the download, a path somewhere else, a
/// `..` path and a path under a linked folder are each refused with the
/// reason that is given before anything is read. (Reading or removing the
/// file cannot be seen here: this rig has no library to import into.)
#[cfg(unix)]
#[tokio::test]
async fn a_download_outside_its_clients_folder_is_refused() {
    use std::os::unix::fs::symlink;
    let (acquire, dir, _auth) = bare_acquire().await;
    let mount = dir.join("downloads");
    let outside = dir.join("elsewhere");
    let secret = land_file(&outside, "01.flac", "flac_full_01.flac", "Mysterons", 1);
    std::fs::create_dir_all(&mount).expect("mount");
    symlink(&secret, mount.join("01.flac")).expect("file link");
    symlink(&outside, mount.join("job")).expect("folder link");

    let cases = [
        ("t-link", mount.join("01.flac")),
        ("t-linked-folder", mount.join("job")),
        ("t-linked-parent", mount.join("job/01.flac")),
        ("t-elsewhere", secret.clone()),
        ("t-dotdot", mount.join("../elsewhere/01.flac")),
    ];
    for (task_id, path) in cases {
        let landed = Landed {
            mounts: vec![mount.clone().into()],
            files: vec![Reported::path(path)],
        };
        assert_eq!(
            rejection_code(&acquire, task_id, landed).await,
            Some(Reason::OutsideDownloadsFolder),
            "{task_id}"
        );
    }

    // A downloads folder that cannot be resolved right now (a share that
    // is not answering, a folder not there yet) says nothing against the
    // path: the files read as missing and the landing waits.
    let unmounted = dir.join("not-mounted");
    let landed = Landed {
        mounts: vec![unmounted.clone().into()],
        files: vec![Reported::path(unmounted.join("job"))],
    };
    let waiting = rejection(&acquire, "t-unmounted", landed, true)
        .await
        .expect("rejected");
    assert_eq!(
        (waiting.code, waiting.disposition),
        (Reason::FilesMissing, Disposition::Temporary)
    );

    // The same file inside the folder gets past the path check (and stops
    // at the next one: this rig's MusicBrainz is closed).
    let inside = land_file(
        &mount.join("real"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let landed = Landed {
        mounts: vec![mount.clone().into()],
        files: vec![Reported::path(inside)],
    };
    assert_eq!(
        rejection_code(&acquire, "t-inside", landed).await,
        Some(Reason::MusicbrainzUnavailable)
    );
}

/// Confinement places a download's files as real paths. An album folder
/// swapped for a link after that is never read through: the probe opens
/// every folder on the way without following a link, so the same-named
/// file the link leads to stays unread.
#[test]
fn a_folder_swapped_for_a_link_after_confinement_is_not_read() {
    let scratch = crate::common::ScratchDir::new("probe-link");
    let dir = scratch.canonicalize().expect("scratch dir");
    let downloads = dir.join("downloads");
    let real = land_file(
        &downloads.join("Real"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    land_file(
        &dir.join("outside"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let album = downloads.join("Album");
    std::os::unix::fs::symlink(dir.join("outside"), &album).expect("link");
    let swapped = album.join("01.flac");

    let probed =
        droppedneedle_acquire::landing::probe::probe_landed(&[real.clone(), swapped.clone()], &[]);
    let read: Vec<&Path> = probed
        .audio
        .iter()
        .map(|file| file.path.as_path())
        .collect();
    assert_eq!(read, vec![real.as_path()], "only the real folder is read");
    assert_eq!(probed.unreadable, vec![swapped]);
}

/// A recycle bin inside the client's downloads folder holds the person's
/// copies, so a landing never reads from it. One set to a folder that holds
/// the downloads folder is refused as the bin, and the download inside it
/// is read as usual.
#[tokio::test]
async fn a_landing_skips_only_a_bin_inside_the_downloads_folder() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;

    let (acquire, dir, _auth) = bare_acquire().await;
    let mount = dir.join("downloads");
    let file = land_file(
        &mount.join("bin").join("job"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    for (case, bin, code) in [
        ("inside", mount.join("bin"), Reason::FilesMissing),
        ("holding", dir.clone(), Reason::MusicbrainzUnavailable),
    ] {
        let settings = dir.join(format!("settings-{case}"));
        std::fs::create_dir_all(&settings).expect("settings dir");
        let store =
            droppedneedle_acquire::test_support::scratch_settings(&settings).expect("settings");
        store
            .save_blocking(LibraryManagement {
                recycle_bin_path: bin.to_string_lossy().into_owned(),
                ..LibraryManagement::default()
            })
            .expect("bin saves");
        let landing = droppedneedle_acquire::landing::LandingService::new(
            acquire.journal.clone(),
            acquire.landing.library().clone(),
            store.live(),
            dir.join("held"),
            store.live(),
            store.live(),
        );
        let task_id = format!("t-bin-{case}");
        let task = new_task(&task_id, GOOD_GROUP);
        acquire
            .journal
            .run("test.seed", move |store| store.insert_task(&task, 1.0))
            .await
            .expect("task");
        let task = acquire.journal.read_task(&task_id).await.unwrap().unwrap();
        let landed = Landed {
            mounts: vec![mount.clone().into()],
            files: vec![Reported::path(file.clone())],
        };
        let LandingResult::Rejected(rejection) =
            landing.land(&task, None, landed, false).await.result
        else {
            panic!("{case}: this rig's MusicBrainz is closed, so the landing stops");
        };
        assert_eq!(rejection.code, code, "{case}");
        assert!(file.exists(), "{case}");
    }
}

/// A landing whose download policy or chosen edition does not read never
/// takes the default or none: it waits with a temporary rejection, the files
/// stay where they are, and nothing is said against the source.
#[tokio::test]
async fn a_landing_waits_while_what_it_reads_does_not_read() {
    // An unreadable download policy is never the default quality band.
    {
        let case = "download policy";
        let (acquire, dir, _auth) = bare_acquire().await;
        let store = crate::acquire_requests::unreadable_policy_store(&dir.join("broken-settings"));
        let landing = droppedneedle_acquire::landing::LandingService::new(
            acquire.journal.clone(),
            acquire.landing.library().clone(),
            store.live(),
            dir.join("held"),
            store.live(),
            store.live(),
        );
        let mount = dir.join("downloads");
        let file = land_file(
            &mount.join("job"),
            "01.mp3",
            "mp3_full_01.mp3",
            "Mysterons",
            1,
        );
        acquire
            .journal
            .run("test.seed", |store| {
                store.insert_task(&new_task("t-unreadable", GOOD_GROUP), 1.0)
            })
            .await
            .expect("task");
        let task = acquire
            .journal
            .read_task("t-unreadable")
            .await
            .unwrap()
            .unwrap();
        let landed = Landed {
            mounts: vec![mount.into()],
            files: vec![Reported::path(file.clone())],
        };
        let LandingResult::Rejected(rejection) =
            landing.land(&task, None, landed, false).await.result
        else {
            panic!("{case}: the landing went ahead under unreadable settings");
        };
        assert_eq!(
            (rejection.code, rejection.disposition),
            (Reason::SettingsUnreadable, Disposition::Temporary),
            "{case}"
        );
        assert!(file.exists(), "{case}");
        let quarantined: i64 = acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM download_quarantine", []);
        assert_eq!(quarantined, 0, "{case}");
    }

    // The chosen edition decides what a landing is matched against; while
    // it does not read (a busy database), it is never taken as none.
    let case = "chosen edition";
    let LandingRig {
        db: _db,
        platform,
        library,
        downloads: mount,
        ..
    } = LandingRig::new().await;
    let file = land_file(
        &mount.join("job"),
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let releases = Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length_ms(&file)],
    )]);
    let port: Arc<dyn LandingLibrary> = Arc::new(Shaky {
        inner: Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(releases)),
        )),
        changes: 0.into(),
        occupied: 0.into(),
        after_import: None,
        edition_busy: true,
        busy_once: Default::default(),
    });
    let acquire = acquire_over(&platform, &library, port);
    let landed = Landed {
        mounts: vec![mount.into()],
        files: vec![Reported::path(file.clone())],
    };
    let waiting = rejection(&acquire, "t-edition-busy", landed, false)
        .await
        .expect("the landing waits");
    assert_eq!(
        (waiting.code, waiting.disposition),
        (Reason::JournalUnreadable, Disposition::Temporary),
        "{case}"
    );
    assert!(file.exists(), "{case}: the files stay where they are");
    let quarantined: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(quarantined, 0, "{case}");
}

/// An import whose reads find the database busy places nothing and waits
/// like an unreadable journal, so the download is not failed and spends
/// none of its waits; the next landing imports the files.
#[tokio::test(flavor = "multi_thread")]
async fn a_landing_whose_import_finds_the_database_busy_waits_and_lands_next() {
    use droppedneedle_kernel::db::{DbConfig, open_runtime};

    let dir = crate::common::ScratchDir::new("landing-import-busy");
    crate::common::migrated_db(&dir.join("app.db"));
    // One reader and a short wait for it: while a read holds it, the
    // import's reads answer busy at once.
    let mut db_config = DbConfig::new(
        &dir.join("app.db"),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(std::time::Duration::from_millis(100));
    db_config.readers = 1;
    let runtime = open_runtime(&db_config).await.expect("database opens");
    let db = AcquireDb::new(
        runtime.db().clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let LandingRig {
        db,
        platform,
        library,
        music,
        downloads: mount,
        ..
    } = LandingRig::builder()
        .on_db(db, dir.to_path_buf())
        .build()
        .await;
    let file = land_file(
        &mount.join("job"),
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let releases = Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length_ms(&file)],
    )]);
    let port: Arc<dyn LandingLibrary> = Arc::new(Shaky {
        inner: Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(releases)),
        )),
        changes: 0.into(),
        occupied: 0.into(),
        after_import: None,
        edition_busy: false,
        busy_once: std::sync::Mutex::new(Some(runtime.db().clone())),
    });
    let acquire = acquire_over(&platform, &library, port);
    let landed = || Landed {
        mounts: vec![mount.clone().into()],
        files: vec![Reported::path(file.clone())],
    };
    let waiting = rejection(&acquire, "t-import-busy", landed(), false)
        .await
        .expect("the landing waits");
    assert_eq!(
        (waiting.code, waiting.disposition),
        (Reason::JournalUnreadable, Disposition::Temporary),
        "a busy import waits: {}",
        waiting.detail
    );
    assert!(file.exists(), "the files stay where they are");
    assert!(files_under(&music, "flac").is_empty(), "nothing is placed");

    let task = acquire
        .journal
        .read_task("t-import-busy")
        .await
        .expect("task reads")
        .expect("task");
    let again = acquire.landing.land(&task, None, landed(), false).await;
    assert!(
        matches!(again.result, LandingResult::Imported { complete: true }),
        "the next landing imports: {:?}",
        again.result
    );
    assert_eq!(files_under(&music, "flac").len(), 1);
    drop((acquire, library, platform, db));
    runtime.shutdown().await;
}

/// A download whose tags the writer cannot keep (a comment frame an old
/// tagger compressed) is not called damaged or blamed on a full disk: the
/// task fails as unsupported tags, its decision keeps the writer's
/// sentence without leaking temp paths, the files stay for a retry, nothing
/// is blocklisted, and auto-retry reimports the preserved files on disk
/// without spawning a duplicate fresh download successor.
#[tokio::test]
async fn a_download_whose_tags_cannot_be_kept_says_so_and_keeps_its_files() {
    let landed = std::sync::Mutex::new(Vec::new());
    let (acquire, music, (platform, _db)) = land_for(
        new_task("t-tags", GOOD_GROUP),
        |downloads| {
            let file = land_file(
                &downloads.join("job"),
                "01 - Mysterons.mp3",
                "mp3_full_01.mp3",
                "Mysterons",
                1,
            );
            compress_a_comment(&file);
            landed.lock().unwrap().push(file.clone());
            vec![file]
        },
        |lengths| release(GOOD_RELEASE, GOOD_GROUP, &["Mysterons"], lengths),
    )
    .await;

    let decided: Vec<(String, Option<String>, Option<String>)> = acquire.db.db().rows(
        "SELECT outcome, reason_code, detail FROM download_import_decisions \
         WHERE task_id = 't-tags'",
        [],
    );
    assert_eq!(decided.len(), 1, "{decided:?}");
    assert_eq!(
        decided[0].1.as_deref(),
        Some(Reason::TagsUnsupported.code()),
        "{decided:?}"
    );
    let detail = decided[0].2.as_deref().unwrap_or_default();
    assert!(
        detail.contains("cannot preserve"),
        "the writer's sentence stays: {decided:?}"
    );
    assert!(
        !detail.contains(".droppedneedle"),
        "no temp path in decision detail: {decided:?}"
    );
    let task = acquire.journal.read_task("t-tags").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert_eq!(task.outcome_code, Some(Reason::TagsUnsupported));
    assert!(
        landed.lock().unwrap().iter().all(|file| file.is_file()),
        "the files stay for a retry"
    );
    assert!(files_under(&music, "mp3").is_empty(), "nothing is placed");
    let blocked: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(blocked, 0, "the source is not blocklisted");

    // Auto-retry retries importing the preserved files on disk and never
    // spawns a duplicate fresh download successor.
    crate::common::acquire::save_policy(&platform.settings, |policy| {
        policy.auto_retry_max_attempts = 3;
        policy.auto_retry_base_interval_minutes = 1;
    });
    acquire
        .db
        .db()
        .run_sql(
            "UPDATE download_tasks SET completed_at = 1.0, updated_at = 1.0 WHERE id = 't-tags'",
        )
        .expect("backdate failed task");
    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;

    let tasks_for_group: i64 = acquire.db.db().one(
        "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = ?1",
        [GOOD_GROUP],
    );
    assert_eq!(
        tasks_for_group, 1,
        "tags_unsupported auto-retry must reimport preserved files, never spawn a successor download"
    );
    let task_after = acquire.journal.read_task("t-tags").await.unwrap().unwrap();
    assert_eq!(
        task_after.retry_count, 1,
        "auto-reimport must bump retry_count"
    );
    assert_eq!(task_after.status, TaskStatus::Failed);
    assert_eq!(task_after.outcome_code, Some(Reason::TagsUnsupported));
}

/// A publish a busy database stopped leaves open journal rows. The next
/// landing of that download recovers it and waits, and the one after
/// imports; only a bundle that needs a person stops the landing.
#[tokio::test]
async fn a_landing_waits_out_its_own_stopped_publish() {
    let LandingRig {
        db,
        platform,
        library,
        music,
        downloads: mount,
        ..
    } = LandingRig::new().await;
    let file = land_file(
        &mount.join("job"),
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let releases = Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length_ms(&file)],
    )]);
    let port = Arc::new(LibraryLanding::new(
        &library,
        every_priority(Arc::new(releases)),
    ));
    let acquire = acquire_over(&platform, &library, port);
    let landed = || Landed {
        mounts: vec![mount.clone().into()],
        files: vec![Reported::path(file.clone())],
    };
    let seed = |task: &str, state: &str| {
        let source = format!(
            "{}import/{task}/01.flac",
            droppedneedle_library::publish::HIDDEN_PREFIX
        );
        let staged = music.join(&source);
        let staged = staged.display();
        db.db()
            .run_sql(&format!(
                "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, \
                 source_rel, dest_root, dest_rel, staged, staged_sha256, state) VALUES \
                 ('{task}-000', '{task}', 'audio', 'music', '{source}', 'music', \
                 'gone/01.flac', '{staged}', 'abc', '{state}')"
            ))
            .expect("journal row");
    };

    seed("t-attention", "needs_attention");
    let stuck = rejection(&acquire, "t-attention", landed(), false)
        .await
        .expect("a person must act");
    assert_eq!(
        (stuck.code, stuck.disposition),
        (Reason::LocalFault, Disposition::LocalFault),
        "{}",
        stuck.detail
    );

    seed("t-stopped", "prepared");
    let waiting = rejection(&acquire, "t-stopped", landed(), false)
        .await
        .expect("the landing waits");
    assert_eq!(
        (waiting.code, waiting.disposition),
        (Reason::JournalUnreadable, Disposition::Temporary),
        "{}",
        waiting.detail
    );
    assert!(file.exists(), "the files stay where they are");
    let task = acquire
        .journal
        .read_task("t-stopped")
        .await
        .expect("task reads")
        .expect("task");
    assert_ne!(task.status, TaskStatus::Failed);
    let again = acquire.landing.land(&task, None, landed(), false).await;
    assert!(
        matches!(again.result, LandingResult::Imported { complete: true }),
        "the next landing imports: {:?}",
        again.result
    );
    assert_eq!(files_under(&music, "flac").len(), 1);
}

/// A complete album that arrives with a bonus file in a format the recipe
/// does not list (a Usenet or plugin release, fetched whole) is imported
/// without that file, which pairs with no track.
#[tokio::test]
async fn a_bonus_file_the_recipe_does_not_list_is_left_out() {
    let LandingRig {
        db: _db,
        dir,
        platform,
        library,
        music,
        ..
    } = LandingRig::new().await;
    let job = dir.join("downloads").join("job");
    let titles = &TITLES[..];
    let tracks: Vec<PathBuf> = TITLES
        .iter()
        .zip(FIXTURES)
        .zip(1u32..)
        .map(|((title, fixture), number)| {
            let file = land_file(
                &job,
                &format!("{number:02} - {title}.flac"),
                fixture,
                title,
                number,
            );
            // The tracks name their release, as a scene release's do.
            save_tags(
                &file,
                &[TagEdit::new(
                    TagField::MusicBrainzReleaseId,
                    vec![GOOD_RELEASE.to_owned()],
                )],
            )
            .expect("release id");
            file
        })
        .collect();
    let bonus = land_file(
        &job,
        "99 - Interview.ogg",
        "management_full.ogg",
        "Interview",
        99,
    );
    let lengths: Vec<_> = tracks.iter().map(|track| length_ms(track)).collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        titles,
        &lengths,
    )]));
    let acquire = acquire_over(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-bonus", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    let task = acquire.journal.read_task("t-bonus").await.unwrap().unwrap();
    let report = acquire
        .landing
        .land(
            &task,
            None,
            Landed {
                mounts: vec![dir.join("downloads").into()],
                files: tracks
                    .into_iter()
                    .chain([bonus])
                    .map(Reported::path)
                    .collect(),
            },
            false,
        )
        .await;
    assert!(
        matches!(report.result, LandingResult::Imported { complete: true }),
        "{:?}",
        report.result
    );
    assert_eq!(files_under(&music, "flac").len(), 2);
    assert!(
        files_under(&music, "ogg").is_empty(),
        "the bonus is left out"
    );
}

/// A person confirmed a pick outside the quality band: the attempt that
/// fetched exactly that pick imports its files, while the same files from
/// any other attempt of the task (a failover) are refused on quality.
#[tokio::test]
async fn a_quality_waiver_keeps_only_the_pinned_attempts_files() {
    for (pinned, kept) in [(true, true), (false, false)] {
        let LandingRig {
            db: _db,
            dir,
            platform,
            library,
            music,
            downloads,
            ..
        } = LandingRig::new().await;
        let file = land_file(
            &downloads.join("job"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        );
        let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
            GOOD_RELEASE,
            GOOD_GROUP,
            &["Mysterons"],
            &[length_ms(&file)],
        )]));
        let acquire = acquire_over(
            &platform,
            &library,
            Arc::new(LibraryLanding::new(&library, every_priority(releases))),
        );
        // Lossy only: the FLAC files are outside the band.
        let band = dir.join("band");
        std::fs::create_dir_all(&band).expect("settings dir");
        std::fs::write(
            band.join("config.json"),
            serde_json::json!({"download_policy": {"quality_min": "low", "quality_max": "mp3_320"}})
                .to_string(),
        )
        .expect("config.json");
        let store = droppedneedle_acquire::test_support::scratch_settings(&band).expect("settings");
        let landing = droppedneedle_acquire::landing::LandingService::new(
            acquire.journal.clone(),
            acquire.landing.library().clone(),
            store.live(),
            dir.join("held"),
            store.live(),
            store.live(),
        );
        let handle = serde_json::json!({
            "source": "soulseek", "username": "peer", "job_name": "", "pinned": pinned,
            "filenames": ["@@music\\Portishead\\Dummy\\01 - Mysterons.flac"],
        })
        .to_string();
        acquire
            .journal
            .run("test.seed", move |store| {
                store.insert_task(&new_task("t-waived", GOOD_GROUP), 1.0)?;
                store.set_task_plan(
                    "t-waived",
                    &TaskPlan {
                        quality_waived: true,
                        ..TaskPlan::default()
                    },
                    1.0,
                )?;
                store.insert_attempt(
                    "t-waived-a0",
                    "t-waived",
                    "soulseek",
                    0,
                    "",
                    &handle,
                    AttemptState::InUse,
                    1.0,
                )
            })
            .await
            .expect("task");
        let task = acquire
            .journal
            .read_task("t-waived")
            .await
            .unwrap()
            .unwrap();
        let landed = Landed {
            mounts: vec![downloads.into()],
            files: vec![Reported::path(file)],
        };
        let result = landing
            .land(&task, Some("t-waived-a0"), landed, false)
            .await
            .result;
        if kept {
            assert!(
                matches!(result, LandingResult::Imported { .. }),
                "the pinned attempt keeps its files: {result:?}"
            );
            assert_eq!(files_under(&music, "flac").len(), 1);
        } else {
            let LandingResult::Held { code, .. } = result else {
                panic!("an attempt that is not the pick was kept: {result:?}");
            };
            assert_eq!(code.code(), "format_not_listed");
            assert!(files_under(&music, "flac").is_empty());
        }
    }
}

/// An attempt that imported its files and then had a landing wait (a busy
/// database) is still answered as imported when the next landing finds
/// nothing: the wait never hides the import.
#[tokio::test]
async fn a_wait_after_an_import_does_not_hide_it() {
    let (acquire, dir, _auth) = bare_acquire().await;
    let mount = dir.join("downloads");
    std::fs::create_dir_all(&mount).expect("mount");
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-again", GOOD_GROUP), 1.0)?;
            store.insert_attempt(
                "t-again-a0",
                "t-again",
                "soulseek",
                0,
                "",
                "",
                AttemptState::InUse,
                1.0,
            )?;
            for (outcome, at) in [
                (ImportOutcome::Imported, 2.0),
                (ImportOutcome::Deferred, 3.0),
            ] {
                store.record_import_decision(&ImportDecisionRow {
                    task_id: "t-again".to_owned(),
                    attempt_id: Some("t-again-a0".to_owned()),
                    outcome,
                    files_total: 2,
                    files_imported: if outcome == ImportOutcome::Imported {
                        2
                    } else {
                        0
                    },
                    checks_json: "[]".to_owned(),
                    missing_positions: "[]".to_owned(),
                    decided_at: at,
                    ..ImportDecisionRow::default()
                })?;
            }
            Ok(())
        })
        .await
        .expect("seed");
    let task = acquire.journal.read_task("t-again").await.unwrap().unwrap();
    let landed = Landed {
        mounts: vec![mount.into()],
        files: Vec::new(),
    };
    let report = acquire
        .landing
        .land(&task, Some("t-again-a0"), landed, false)
        .await;
    assert!(
        matches!(report.result, LandingResult::Imported { complete: true }),
        "the earlier import is answered again, got {:?}",
        report.result
    );
}

/// A plugin's finished download is confined to the plugin's own folders
/// (its data folder and its `downloads_dir` setting), whatever workspace
/// the plugin itself names.
#[tokio::test]
async fn a_plugin_download_is_confined_to_the_plugins_folders() {
    use crate::common::plugin_fakes::FakeLauncher;
    use droppedneedle_acquire::downloads::{DownloadSource, SourceHandle, SourceTag};
    use droppedneedle_acquire::plugin_source::{PluginDownloadSource, ReleasePolicy};
    use droppedneedle_acquire::usenet::policy::UsenetPolicy;
    use droppedneedle_plugins::host::PluginHost;
    use droppedneedle_plugins::protocol::methods;

    let (acquire, dir, _auth) = bare_acquire().await;
    let plugin_dir = dir.join("plugins/toy");
    std::fs::create_dir_all(&plugin_dir).expect("plugin dir");
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "[plugin]\n\
         name = \"toy\"\n\
         version = \"1.0.0\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Toy\"\n\
         capabilities = [\"download_client\"]\n\
         [[capability]]\n\
         id = \"download_client\"\n\
         source = \"toy\"\n\
         display_name = \"Toy\"\n\
         [[settings]]\n\
         key = \"downloads_dir\"\n\
         label = \"Downloads directory\"\n",
    )
    .expect("manifest");
    let config = crate::common::config_store(&dir.join("plugin-config"));
    let launcher = Arc::new(FakeLauncher::new());
    crate::common::migrated_db(&dir.join("library.db"));
    let db = droppedneedle_kernel::db::Db::open_for_tests(&dir.join("library.db")).expect("db");
    let platform = TestPlatform::on(&db, &dir).build().await;
    let library = crate::common::library::library_core(
        &platform,
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            db,
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    );
    let host = PluginHost::new(
        dir.join("plugins"),
        config,
        launcher.clone(),
        droppedneedle_plugins::wiring::tick_store(&platform),
        library,
    );
    host.load_all();
    let allowed = dir.join("plugin-downloads");
    // Both folders exist, as they do once a real plugin has started.
    std::fs::create_dir_all(&allowed).expect("downloads dir");
    std::fs::create_dir_all(host.data_dir("toy")).expect("data dir");
    host.update_settings(
        "toy",
        true,
        std::collections::HashMap::from([(
            "downloads_dir".to_owned(),
            allowed.to_string_lossy().into_owned(),
        )]),
    )
    .expect("plugin enabled");
    let runtime = launcher.runtime("toy");
    let source = PluginDownloadSource::new(
        host,
        "plugin:toy".to_owned(),
        acquire.journal.clone(),
        ReleasePolicy {
            usenet: UsenetPolicy::v2_defaults(),
            ignored_terms: Vec::new(),
            required_terms: Vec::new(),
            auto_accept: 0.70,
            manual_min: 0.50,
        },
        Arc::new(droppedneedle_acquire::target::Targets::new(
            acquire.journal.clone(),
            Arc::new(FixedAlbums::default()),
            crate::common::bundles::closed_catalog(acquire.journal.db().db()).await,
        )),
    );
    let handle = SourceHandle::new(SourceTag::plugin("toy"));

    // The plugin names a workspace of its own choosing, and a file in it.
    let outside = dir.join("elsewhere");
    let secret = land_file(&outside, "01.flac", "flac_full_01.flac", "Mysterons", 1);
    runtime.answer(
        methods::INSPECT,
        Ok(serde_json::json!({
            "state": "completed",
            "workspace_path": outside,
            "file_paths": [secret],
        })),
    );
    let landed = source.landed(&handle).await.expect("inspect");
    assert_eq!(
        rejection_code(&acquire, "t-plugin-out", landed).await,
        Some(Reason::OutsideDownloadsFolder)
    );

    // A file in the folder the admin set gets past the path check.
    let inside = land_file(
        &allowed.join("job"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    runtime.answer(
        methods::INSPECT,
        Ok(serde_json::json!({
            "state": "completed",
            "workspace_path": allowed.join("job"),
            "file_paths": [inside],
        })),
    );
    let landed = source.landed(&handle).await.expect("inspect");
    assert_eq!(
        rejection_code(&acquire, "t-plugin-in", landed).await,
        Some(Reason::MusicbrainzUnavailable)
    );
}

/// The bundle's worker with SABnzbd on, at a mock that no longer knows any
/// job, its finished-download folder `complete` swept as SABnzbd's. The
/// guard keeps the mock serving.
async fn sab_sweeper(
    platform: &droppedneedle_kernel::platform::Platform,
    acquire: &droppedneedle_acquire::AcquireSetup,
    complete: &Path,
) -> (
    Arc<DownloadWorker>,
    droppedneedle_testkit::usenet::ServerGuard,
) {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, SabnzbdConnection,
    };
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    let mock = SabnzbdMock::new();
    let (base, server) = serve_loopback(mock.router()).await.expect("mock serves");
    platform
        .settings
        .save_secret(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: base,
                api_key: "SABKEY".into(),
                downloads_mount: complete.to_string_lossy().into_owned(),
                ..SabnzbdConnection::default()
            },
            ..DownloadClients::default()
        })
        .await
        .expect("sabnzbd connection saves");
    (acquire.worker.clone(), server)
}

/// The hourly sweep of finished download folders keeps a folder while the
/// publish putting its files into the library is unfinished or needs an
/// administrator, and a failed download's files kept for "Retry import"
/// until they have been kept for 90 days.
#[tokio::test]
async fn the_orphan_sweep_keeps_folders_still_needed() {
    use droppedneedle_acquire::landing::ports::{ImportFile, ImportOrigin};
    use std::time::{Duration, SystemTime};

    // The sweep asks the publisher first, and the folder goes once the
    // write is done.
    {
        let case = "publish";
        const PUBLISHED: &str = "0123456789abcdef0123456789abcdef";

        let LandingRig {
            db: _db,
            dir,
            platform,
            library,
            music,
            ..
        } = LandingRig::new().await;

        // A finished job's folder, old enough to be cleaned up.
        let complete = dir.join("complete");
        let folder = complete.join(format!("droppedneedle-{PUBLISHED}-0"));
        let file = land_file(&folder, "01.flac", "flac_full_01.flac", "Mysterons", 1);
        let release = release(
            GOOD_RELEASE,
            GOOD_GROUP,
            &["Mysterons"],
            &[length_ms(&file)],
        );
        std::fs::File::open(&folder)
            .and_then(|dir| dir.set_modified(SystemTime::now() - Duration::from_secs(7 * 3600)))
            .expect("folder aged");

        let port: Arc<dyn LandingLibrary> = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(Releases(vec![release.clone()]))),
        ));
        let acquire = acquire_over(&platform, &library, port.clone());
        let receipt = port
            .import(ImportRequest {
                task_id: PUBLISHED.to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                read_beneath: None,
                release,
                join: None,
                files: vec![ImportFile {
                    path: file,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: Some("u-ada".to_owned()),
                holders: Vec::new(),
                sidecars: Vec::new(),
                require_tag_write: false,
            })
            .await
            .expect("import publishes");
        assert!(
            music.join("Portishead/Dummy/0101 Mysterons.flac").is_file(),
            "{case}"
        );

        let (worker, _server) = sab_sweeper(&platform, &acquire, &complete).await;

        // The publish journal as a stopped server leaves it at each step.
        for (state, kept) in [
            ("prepared", true),
            ("staged", true),
            ("published", true),
            ("committed", true),
            ("needs_attention", true),
            ("cleaned", false),
        ] {
            let bundle = receipt.bundle_id.clone();
            let changed = acquire
                .db
                .write("test.journal_state", move |tx| {
                    Ok(tx.execute(
                        "UPDATE library_publish_journal SET state = ?1 WHERE bundle_id = ?2",
                        [state, bundle.as_str()],
                    )?)
                })
                .await
                .expect("journal state set");
            assert_eq!(changed, 1, "{case}: the import wrote one journal row");
            // Pass 0 is one of the passes the cleanup runs on.
            worker.run_once(0).await;
            assert_eq!(folder.is_dir(), kept, "{case}: publish {state}");
        }
    }

    // A failed download's kept files outlive the sweep however old the
    // folder, and go to cleanup once kept for 90 days.
    let case = "kept for a retry";
    const TASK: &str = "0123456789abcdef0123456789abcdee";

    let rig = LandingRig::without_root().await;
    let acquire = rig.acquire_over(Arc::new(Releases(Vec::new())));
    let LandingRig {
        db, dir, platform, ..
    } = rig;
    let complete = dir.join("complete");
    let job = format!("droppedneedle-{TASK}-0");
    let folder = complete.join(&job);
    land_file(&folder, "01.flac", "flac_full_01.flac", "Mysterons", 1);
    std::fs::File::open(&folder)
        .and_then(|dir| dir.set_modified(SystemTime::now() - Duration::from_secs(7 * 3600)))
        .expect("folder aged");
    let handle = serde_json::to_string(&SourceHandle {
        job_name: job.clone(),
        ..SourceHandle::new(SourceTag::Usenet)
    })
    .expect("handle");
    let now = db.now_unix_f64();
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task(TASK, GOOD_GROUP), now)?;
            store.insert_attempt(
                "kept-a0",
                TASK,
                "usenet",
                0,
                &job,
                &handle,
                AttemptState::Preserved,
                now,
            )?;
            store.transition_task(
                TASK,
                TaskStatus::Failed,
                now,
                Some(TaskOutcome::new(Reason::LocalFault, "kept for a retry")),
            )
        })
        .await
        .expect("seed");

    let (worker, _server) = sab_sweeper(&platform, &acquire, &complete).await;

    // Pass 0 is one of the passes the hourly sweep runs on.
    worker.run_once(0).await;
    assert!(
        folder.is_dir(),
        "{case}: kept files outlive the 6-hour sweep"
    );
    assert!(
        acquire
            .dispatch
            .reimportable(TASK)
            .await
            .expect("reimportable"),
        "{case}: and can still be imported again"
    );

    // Kept 90 days: the sweep hands them to cleanup, which removes them.
    acquire
        .db
        .write("test.age", |tx| {
            Ok(tx.execute(
                "UPDATE download_attempts SET completed_at = 1.0, updated_at = 1.0",
                [],
            )?)
        })
        .await
        .expect("attempt aged");
    worker.run_once(0).await;
    worker.run_once(0).await;
    assert!(
        !folder.exists(),
        "{case}: expired kept files are cleaned up"
    );
    assert!(
        !acquire
            .dispatch
            .reimportable(TASK)
            .await
            .expect("reimportable"),
        "{case}"
    );
}

/// A library over one Automatic folder and a worker over a finished
/// two-file download, seeded with "landing" (its transfer done) and
/// "queued" (not started). With `unmounted`, the library folder is gone.
struct WaitRig {
    acquire: droppedneedle_acquire::AcquireSetup,
    library: LibrarySetup,
    worker: Arc<DownloadWorker>,
    queue: droppedneedle_acquire::downloads::queue::DownloadQueue,
    viewer: HeldViewer,
    music: PathBuf,
    downloads: PathBuf,
    files: Vec<PathBuf>,
    _grounds: Grounds,
}

async fn wait_rig(unmounted: bool) -> WaitRig {
    use droppedneedle_acquire::downloads::queue::DownloadQueue;

    let LandingRig {
        db,
        dir: _dir,
        platform,
        library,
        music,
        downloads,
        ..
    } = LandingRig::new().await;
    if unmounted {
        std::fs::remove_dir(&music).expect("music root unmounted");
    }
    let files = vec![
        land_file(
            &downloads.join("job"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        ),
        land_file(
            &downloads.join("job"),
            "02 - Sour Times.flac",
            "flac_full_02.flac",
            "Sour Times",
            2,
        ),
    ];
    let lengths: Vec<Option<u64>> = files.iter().map(|path| length_ms(path)).collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &lengths,
    )]));
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    fixed.serve(&downloads, &files);
    let worker = acquire.worker.clone();
    let queue = DownloadQueue::new(
        acquire.journal.clone(),
        worker.clone(),
        acquire.probe_cache.clone(),
    );
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let handle = serde_json::to_string(&SourceHandle {
        filenames: files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        job_name: "fixed-landing-0".to_owned(),
        ..SourceHandle::new(SourceTag::Plugin("fixed".to_owned()))
    })
    .expect("handle");
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task("landing", GOOD_GROUP), 1.0)?;
            store.insert_attempt(
                "landing-a0",
                "landing",
                "plugin:fixed",
                0,
                "fixed-landing-0",
                &handle,
                AttemptState::InUse,
                1.0,
            )?;
            store.transition_task("landing", TaskStatus::Downloading, 1.0, None)?;
            store.insert_task(&new_task("queued", BAD_GROUP), 1.0)
        })
        .await
        .expect("seed");
    WaitRig {
        acquire,
        library,
        worker,
        queue,
        viewer,
        music,
        downloads,
        files,
        _grounds: (platform, db),
    }
}

/// While the library folder is not there or the library is switched off, a
/// finished download does not land and a queued one does not start: both
/// wait, the queue says why, nothing is read or decided and the files stay.
/// Both go ahead by themselves once the library can take them again.
#[tokio::test]
async fn downloads_wait_while_the_library_cannot_take_them() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    // The library folder is not there. A landing that meets it gone anyway
    // waits with `library_folder_missing`, naming it.
    {
        let case = "missing folder";
        let rig = wait_rig(true).await;
        let (acquire, worker, queue, viewer, music) = (
            &rig.acquire,
            &rig.worker,
            &rig.queue,
            &rig.viewer,
            &rig.music,
        );
        for pass in 1..=3 {
            worker.run_once(pass).await;
            worker.wait_for_landings().await;
        }
        let waiting = format!("Waiting: library folder {} isn't there.", music.display());
        let queued = task_now(queue, viewer, "queued").await;
        assert_eq!(queued.row.task.status, TaskStatus::Queued, "{case}");
        assert_eq!(queued.facts.attempts, 0, "{case}: nothing was fetched");
        assert_eq!(queued.reason, Some(Reason::LibraryFolderMissing), "{case}");
        assert_eq!(
            queued.reason_text.as_deref(),
            Some(waiting.as_str()),
            "{case}"
        );
        let landing = task_now(queue, viewer, "landing").await;
        assert_eq!(
            landing.row.task.status,
            TaskStatus::Downloading,
            "{case}: it waits"
        );
        assert_eq!(landing.reason, Some(Reason::LibraryFolderMissing), "{case}");
        assert_eq!(
            landing.reason_text.as_deref(),
            Some(waiting.as_str()),
            "{case}"
        );
        let decided: i64 = acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM download_import_decisions", []);
        assert_eq!(decided, 0, "{case}: nothing was landed while it waits");
        assert!(
            rig.files.iter().all(|path| path.is_file()),
            "{case}: files wait in place"
        );

        let task = acquire.journal.read_task("landing").await.unwrap().unwrap();
        let landed = Landed {
            mounts: vec![rig.downloads.clone().into()],
            files: rig.files.iter().cloned().map(Reported::path).collect(),
        };
        let LandingResult::Rejected(rejection) = acquire
            .landing
            .land(&task, None, landed, false)
            .await
            .result
        else {
            panic!("{case}: the landing went ahead without its library folder");
        };
        assert_eq!(
            (rejection.code, rejection.detail.as_str()),
            (Reason::LibraryFolderMissing, music.to_str().unwrap()),
            "{case}"
        );

        // The folder is back: the landing imports and the queued task starts.
        std::fs::create_dir_all(music).expect("music root back");
        worker.run_once(3).await;
        worker.wait_for_landings().await;
        let landed = acquire.journal.read_task("landing").await.unwrap().unwrap();
        assert_eq!(
            landed.status,
            TaskStatus::Completed,
            "{case}: {:?}",
            landed.error_message
        );
        assert!(
            music.join("Portishead/Dummy/0101 Mysterons.flac").is_file(),
            "{case}"
        );
        let started = task_now(queue, viewer, "queued").await;
        assert!(
            started.facts.attempts > 0,
            "{case}: the queued download started"
        );
    }

    // The library is switched off. A person's Import of a held file is told
    // the library is off and the held file is kept.
    let case = "switched off";
    let rig = wait_rig(false).await;
    let (acquire, worker, queue, viewer, music) = (
        &rig.acquire,
        &rig.worker,
        &rig.queue,
        &rig.viewer,
        &rig.music,
    );
    let switch = |on: bool| {
        rig.library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        rig.library.core.refresh_registry();
    };

    switch(false);
    for pass in 1..=2 {
        worker.run_once(pass).await;
        worker.wait_for_landings().await;
    }
    let waiting = "Waiting: the library is switched off.";
    let queued = task_now(queue, viewer, "queued").await;
    assert_eq!(queued.facts.attempts, 0, "{case}: nothing was fetched");
    assert_eq!(queued.reason_text.as_deref(), Some(waiting), "{case}");
    let landing = task_now(queue, viewer, "landing").await;
    assert_eq!(
        landing.row.task.status,
        TaskStatus::Downloading,
        "{case}: it waits"
    );
    assert_eq!(landing.reason_text.as_deref(), Some(waiting), "{case}");
    let decided: i64 = acquire
        .db
        .db()
        .one("SELECT COUNT(*) FROM download_import_decisions", []);
    assert_eq!(
        decided, 0,
        "{case}: nothing was landed while the library is off"
    );
    assert!(
        rig.files.iter().all(|path| path.is_file()),
        "{case}: files wait in place"
    );

    let held_dir = acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held dir");
    std::fs::copy(&rig.files[0], held_dir.join("held.flac")).expect("held copy");
    let local_fault = Reason::LocalFault.code();
    let first_track = format!("{}8", &GOOD_RELEASE[..GOOD_RELEASE.len() - 1]);
    let first_recording = format!("{}8", &GOOD_GROUP[..GOOD_GROUP.len() - 1]);
    let entry: i64 = acquire
        .db
        .write("test.held", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) VALUES ('u-ada', \
                 'download', ?1, ?2, 'held', 1, 2)",
                rusqlite::params![format!("album:{GOOD_GROUP}"), GOOD_GROUP],
            )?;
            let entry = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 release_mbid, release_track_mbid, recording_mbid, track_number, \
                 disc_number, reason, source, source_task_id, state, created_at) VALUES \
                 (?1, 'held', 'held.flac', 'held.flac', ?2, ?3, ?4, 1, 1, ?5, 'soulseek', \
                 't-held', 'held', 1)",
                rusqlite::params![
                    entry,
                    GOOD_RELEASE,
                    first_track,
                    first_recording,
                    local_fault
                ],
            )?;
            Ok(entry)
        })
        .await
        .expect("held row");
    let refused = acquire
        .held
        .import(viewer, entry, None, "u-ada")
        .await
        .expect_err("a held import waits while the library is off");
    assert!(
        refused.to_string().contains("switched off"),
        "{case}: {refused}"
    );
    assert!(
        held_dir.join("held.flac").is_file(),
        "{case}: the held file is kept"
    );

    // Back on: the download lands by itself on the next pass.
    switch(true);
    worker.run_once(3).await;
    worker.wait_for_landings().await;
    let landed = acquire.journal.read_task("landing").await.unwrap().unwrap();
    assert_eq!(
        landed.status,
        TaskStatus::Completed,
        "{case}: {:?}",
        landed.error_message
    );
    assert!(
        music.join("Portishead/Dummy/0101 Mysterons.flac").is_file(),
        "{case}"
    );
    let started = task_now(queue, viewer, "queued").await;
    assert!(
        started.facts.attempts > 0,
        "{case}: the queued download started"
    );
}

/// Downloads wait only for the folder they go to: a read-only first
/// folder that keeps its own tags does not hold downloads bound for an
/// Automatic folder after it.
#[tokio::test]
async fn a_read_only_archive_folder_does_not_hold_downloads() {
    use std::os::unix::fs::PermissionsExt as _;

    let rig = LandingRig::without_root().await;
    let archive = rig.add_root("archive", "archive", EffectivePolicy::LocalMetadata);
    let music = rig.add_root("music", "music", EffectivePolicy::Automatic);
    std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o555))
        .expect("archive read-only");
    let port: Arc<dyn LandingLibrary> = Arc::new(LibraryLanding::new(
        &rig.library,
        every_priority(Arc::new(Releases(Vec::new()))),
    ));
    assert_eq!(port.import_folder(), Some(music.clone()));
    let (acquire, fixed) = acquire_serving(&rig.platform, &rig.library, port);
    let LandingRig {
        db: _db,
        dir,
        platform: _platform,
        ..
    } = rig;
    fixed.serve(&dir.join("downloads"), &[]);
    let worker = acquire.worker.clone();
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-archive", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    std::fs::set_permissions(&archive, std::fs::Permissions::from_mode(0o755))
        .expect("archive writable again");
    assert_eq!(worker.library_wait(), None);
    let attempts = acquire
        .journal
        .run("test.attempts", |store| store.list_attempts("t-archive"))
        .await
        .expect("attempts");
    assert!(!attempts.is_empty(), "the download started");
}

// Files fetched for a library copy: "Get missing tracks" and upgrades.

const TITLES: [&str; 2] = ["Mysterons", "Sour Times"];
const FIXTURES: [&str; 2] = ["flac_full_01.flac", "flac_full_02.flac"];

/// A MusicBrainz id of one scenario: kind 1 is a release group, 2 a
/// release, 3 a recording and 4 a release track.
fn mb(scenario: u16, kind: u16, index: u16) -> String {
    format!("6d0b7a1e-{scenario:04x}-4{kind:03x}-8000-{index:012x}")
}

/// Edition `number` of scenario `scenario`'s album, in release group
/// `group`; `discs` lists the tracks (indexes into [`TITLES`]) per disc.
/// Recordings are shared by every edition of the scenario.
fn edition(
    scenario: u16,
    group: u16,
    number: u16,
    discs: &[&[usize]],
    lengths: &[Option<u64>],
) -> Release {
    let mut tracks = Vec::new();
    for (disc, indexes) in discs.iter().enumerate() {
        for (at, &index) in indexes.iter().enumerate() {
            tracks.push(ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: mb(scenario, 4, number * 16 + index as u16),
                recording_id: mb(scenario, 3, index as u16),
                title: TITLES[index].to_owned(),
                artists: Vec::new(),
                disc: disc as u32 + 1,
                position: at as u32 + 1,
                absolute_position: tracks.len() as u32 + 1,
                length_ms: lengths[index],
            });
        }
    }
    Release {
        id: mb(scenario, 2, number),
        release_group_id: mb(scenario, 1, group),
        title: format!("Dummy {scenario}"),
        artists: vec![CreditedArtist {
            id: "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11".to_owned(),
            name: "Portishead".to_owned(),
            sort_name: Some("Portishead".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        status: Some("Official".to_owned()),
        media: discs
            .iter()
            .enumerate()
            .map(|(disc, indexes)| ReleaseMedium {
                position: disc as u32 + 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: indexes.len() as u32,
            })
            .collect(),
        tracks,
        ..Release::default()
    }
}

/// The editions of one scenario: OLD (the copy's tags, one disc), NEW
/// (two discs, "Sour Times" alone on disc 2), NEW2 (another edition) and
/// OTHER (a release of another album).
struct Editions {
    group: String,
    old: Release,
    new: Release,
    new2: Release,
    other: Release,
}

fn editions(scenario: u16, lengths: &[Option<u64>]) -> Editions {
    Editions {
        group: mb(scenario, 1, 0),
        old: edition(scenario, 0, 1, &[&[0, 1]], lengths),
        new: edition(scenario, 0, 2, &[&[0], &[1]], lengths),
        new2: edition(scenario, 0, 3, &[&[0, 1]], lengths),
        other: edition(scenario, 1, 9, &[&[0, 1]], lengths),
    }
}

fn fixture_lengths() -> Vec<Option<u64>> {
    FIXTURES
        .iter()
        .map(|name| length_ms(&fixture(name)))
        .collect()
}

/// Acquisition's view of the same releases, for the album target rewrite.
struct Lookup(Vec<Release>);

impl droppedneedle_acquire::target::lookup::AlbumLookup for Lookup {
    fn recording_releases<'a>(
        &'a self,
        _recording_mbid: &'a str,
    ) -> BoxFuture<
        'a,
        Result<
            Option<Vec<droppedneedle_acquire::target::lookup::ReleaseCandidate>>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        Box::pin(async { Ok(None) })
    }

    fn release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> BoxFuture<
        'a,
        Result<
            Option<droppedneedle_acquire::target::lookup::AlbumRelease>,
            droppedneedle_acquire::target::lookup::LookupError,
        >,
    > {
        use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack};
        let found = self
            .0
            .iter()
            .find(|release| release.answers_to(release_mbid))
            .map(|release| AlbumRelease {
                id: release.id.clone(),
                title: release.title.clone(),
                release_group_mbid: release.release_group_id.clone(),
                artist: "Portishead".to_owned(),
                various_artists: false,
                year: None,
                barcode: None,
                tracks: release
                    .tracks
                    .iter()
                    .map(|track| AlbumTrack {
                        disc: track.disc,
                        position: track.position,
                        title: track.title.clone(),
                        duration_seconds: track.length_ms.map(|ms| ms as f64 / 1000.0),
                        recording_mbid: track.recording_id.clone(),
                        release_track_mbid: track.id.clone(),
                        isrcs: Vec::new(),
                    })
                    .collect(),
            });
        Box::pin(async move { Ok(found) })
    }

    fn first_release_date<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, droppedneedle_acquire::target::lookup::LookupError>>
    {
        Box::pin(async { Ok(None) })
    }
}

/// The real worker, landing, publisher and catalog over one scratch
/// database, with scripted MusicBrainz.
struct JoinRig {
    acquire: droppedneedle_acquire::AcquireSetup,
    fixed: FixedPlugin,
    library: LibrarySetup,
    targets: Arc<droppedneedle_acquire::target::Targets>,
    music: PathBuf,
    downloads: PathBuf,
    /// Searches and group listings the landing asked MusicBrainz for.
    listed: Arc<std::sync::atomic::AtomicUsize>,
    _grounds: Grounds,
}

/// [`Releases`], counting the searches and group listings asked of it.
struct CountedReleases {
    inner: Releases,
    listed: Arc<std::sync::atomic::AtomicUsize>,
}

impl ReleaseSource for CountedReleases {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.listed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.search(title, artist)
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.inner.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.inner.canonical_recording(mbid)
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        self.listed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.search_editions(query)
    }
}

async fn join_rig(releases: Vec<Release>) -> JoinRig {
    join_rig_from(LandingRig::new().await, releases).await
}

/// [`join_rig`] with AcoustID hearing `recording` in every landed file.
async fn join_rig_hearing(releases: Vec<Release>, recording: String) -> JoinRig {
    let rig = LandingRig::builder()
        .fingerprints(Arc::new(Hears(Some(recording))))
        .build()
        .await;
    join_rig_from(rig, releases).await
}

async fn join_rig_from(rig: LandingRig, releases: Vec<Release>) -> JoinRig {
    let listed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (acquire, fixed) = rig.serving(Arc::new(CountedReleases {
        inner: Releases(releases.clone()),
        listed: listed.clone(),
    }));
    let targets = Arc::new(droppedneedle_acquire::target::Targets::new(
        acquire.journal.clone(),
        Arc::new(Lookup(releases)),
        crate::common::bundles::closed_catalog(acquire.journal.db().db()).await,
    ));
    JoinRig {
        acquire,
        fixed,
        library: rig.library,
        targets,
        music: rig.music,
        downloads: rig.downloads,
        listed,
        _grounds: (rig.platform, rig.db),
    }
}

impl JoinRig {
    fn sql(&self, sql: &str) {
        self.library
            .scan_store
            .db()
            .run_sql(sql)
            .expect("test sql runs");
    }

    async fn scan(&self) {
        use droppedneedle_library::scan::{ScanKind, ScanRequest, ScanTrigger};
        let registry = self.library.core.live_registry();
        self.library
            .coordinator
            .request_run(&ScanRequest {
                kind: ScanKind::Incremental,
                trigger: ScanTrigger::Manual,
                scopes: registry.scheduled_root_scopes(),
                requested_by_user_id: None,
                policy_revision: registry.fingerprint().to_owned(),
            })
            .expect("scan requested");
        self.library.scans.scan_startup_recovery().await;
        for _ in 0..100 {
            self.library.scans.supervisor_tick().await;
            if self.library.coordinator.current().is_empty() {
                break;
            }
        }
        assert!(self.library.coordinator.current().is_empty());
    }

    /// Plant one file of a copy, tagged as track `index` of `release`.
    fn plant(&self, rel: &str, index: usize, release: &Release) -> PathBuf {
        self.plant_from(rel, FIXTURES[index], index, release)
    }

    fn plant_from(&self, rel: &str, from: &str, index: usize, release: &Release) -> PathBuf {
        let path = self.music.join(rel);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("copy folder");
        std::fs::copy(fixture(from), &path).expect("copy fixture");
        let track = release
            .tracks
            .iter()
            .find(|track| track.title == TITLES[index])
            .expect("track on release");
        let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
        save_tags(
            &path,
            &[
                tag(TagField::Title, TITLES[index]),
                tag(TagField::Artist, "Portishead"),
                tag(TagField::AlbumArtist, "Portishead"),
                tag(TagField::Album, &release.title),
                tag(TagField::TrackNumber, &track.position.to_string()),
                tag(TagField::DiscNumber, &track.disc.to_string()),
                tag(TagField::MusicBrainzReleaseId, &release.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &release.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                tag(TagField::MusicBrainzReleaseTrackId, &track.id),
            ],
        )
        .expect("copy tagged");
        path
    }

    fn track_at(&self, rel: &str) -> String {
        self.library
            .scan_store
            .track_at("music", rel)
            .unwrap()
            .expect("track indexed")
    }

    fn album_of(&self, track: &str) -> String {
        self.library
            .scan_store
            .album_for_track(track)
            .unwrap()
            .expect("track has an album")
    }

    /// The album's MusicBrainz match: `source` names `release`, chosen by
    /// u-ada at time 5, on its third revision. No match state.
    fn set_edition(&self, album: &str, group: &str, release: &str, source: &str) {
        self.sql(&format!(
            "DELETE FROM local_album_external_identities WHERE local_album_id = '{album}'; \
             DELETE FROM library_album_match_state WHERE local_album_id = '{album}'; \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_by_user_id, \
             selected_at, row_revision) VALUES ('{album}', 'musicbrainz', '{group}', \
             '{release}', '{source}', 'u-ada', 5, 3);"
        ));
    }

    /// Track `track` placed on `release`'s track `index` by `source`.
    fn place(&self, track: &str, release: &Release, index: usize, source: &str) {
        let on = release
            .tracks
            .iter()
            .find(|on| on.title == TITLES[index])
            .expect("track on release");
        self.sql(&format!(
            "DELETE FROM local_track_external_identities WHERE local_track_id = '{track}'; \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, selected_at) VALUES ('{track}', \
             'musicbrainz', '{}', '{}', '{}', {}, {}, '{source}', 5);",
            on.recording_id, release.id, on.id, on.disc, on.position
        ));
    }

    /// A play and a star on `track` by u-ada.
    fn listen(&self, track: &str) {
        self.sql(&format!(
            "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
             track_name, artist_name, played_at) SELECT 'play-{track}', 'u-ada', id, \
             local_album_id, title, 'Portishead', 1767225600000 FROM local_tracks \
             WHERE id = '{track}'; \
             INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('u-ada', 'track', '{track}', 0);"
        ));
    }

    /// A queued album download of `group` on `release`, fetched for
    /// `planned` (album id, release) when given, asking for `wanted`. Its
    /// plan has no tracklist, so the album target rewrite runs.
    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &self,
        task_id: &str,
        group: &str,
        title: &str,
        origin: &str,
        release: Option<&str>,
        planned: Option<(&str, &str)>,
        wanted: &[(u32, u32)],
    ) {
        self.ask_replacing(task_id, group, title, origin, release, planned, wanted, &[])
            .await;
    }

    /// [`Self::ask`], with the planned copy's `replace` list: (release
    /// track, track) pairs.
    #[allow(clippy::too_many_arguments)]
    async fn ask_replacing(
        &self,
        task_id: &str,
        group: &str,
        title: &str,
        origin: &str,
        release: Option<&str>,
        planned: Option<(&str, &str)>,
        wanted: &[(u32, u32)],
        replace: &[(&str, &str)],
    ) {
        let task = NewTask {
            album_title: title.to_owned(),
            origin: origin.to_owned(),
            ..new_task(task_id, group)
        };
        let details = droppedneedle_acquire::downloads::store::TaskDetails {
            release_mbid: release.map(str::to_owned),
            ..Default::default()
        };
        let plan: TaskPlan = match planned {
            Some((album_id, planned_release)) => serde_json::from_value(serde_json::json!({
                "release_mbid": release,
                "album_wanted": wanted
                    .iter()
                    .map(|(disc, track)| serde_json::json!({"disc": disc, "track": track}))
                    .collect::<Vec<_>>(),
                "planned_album": {
                    "album_id": album_id,
                    "release_mbid": planned_release,
                    "replace": replace
                        .iter()
                        .map(|(on, track)| serde_json::json!({
                            "release_track_mbid": on,
                            "local_track_id": track,
                        }))
                        .collect::<Vec<_>>(),
                },
            }))
            .expect("plan"),
            None => TaskPlan::default(),
        };
        let id = task_id.to_owned();
        self.acquire
            .journal
            .run("test.seed", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details(&id, &details, 1.0)?;
                store.set_task_plan(&id, &plan, 1.0)
            })
            .await
            .expect("task");
        if planned.is_some() {
            let row = self.task(task_id).await;
            self.targets.target(&row).await.expect("album target");
        }
    }

    async fn task(&self, task_id: &str) -> droppedneedle_acquire::downloads::store::TaskRow {
        self.acquire
            .journal
            .read_task(task_id)
            .await
            .expect("task read")
            .expect("task exists")
    }

    async fn plan(&self, task_id: &str) -> TaskPlan {
        let id = task_id.to_owned();
        self.acquire
            .journal
            .read("test.plan", move |store| store.task_plan(&id))
            .await
            .expect("plan reads")
    }

    /// The finished download of scenario `release`'s "Sour Times" (disc 2,
    /// track 1, as on NEW), or of `index` laid out on `release`.
    fn landed(&self, task_id: &str, release: &Release, index: usize, ext_fixture: &str) -> PathBuf {
        let track = release
            .tracks
            .iter()
            .find(|track| track.title == TITLES[index])
            .expect("track on release");
        let dir = self.downloads.join(task_id);
        std::fs::create_dir_all(&dir).expect("download dir");
        let extension = Path::new(ext_fixture)
            .extension()
            .and_then(|ext| ext.to_str())
            .expect("extension");
        let path = dir.join(format!(
            "{:02} - {}.{extension}",
            track.position, TITLES[index]
        ));
        std::fs::copy(fixture(ext_fixture), &path).expect("copy fixture");
        let mut edits = vec![
            TagEdit::new(TagField::Title, vec![TITLES[index].to_owned()]),
            TagEdit::new(TagField::Artist, vec!["Portishead".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, vec!["Portishead".to_owned()]),
            TagEdit::new(TagField::Album, vec![release.title.clone()]),
            TagEdit::new(TagField::TrackNumber, vec![track.position.to_string()]),
            TagEdit::new(TagField::DiscNumber, vec![track.disc.to_string()]),
        ];
        for field in [
            TagField::MusicBrainzRecordingId,
            TagField::MusicBrainzReleaseTrackId,
            TagField::MusicBrainzReleaseId,
            TagField::MusicBrainzReleaseGroupId,
        ] {
            edits.push(TagEdit::new(field, Vec::new()));
        }
        save_tags(&path, &edits).expect("download tagged");
        path
    }

    /// The bundle's worker, the plugin serving `paths`, and failed
    /// downloads retried once their backoff ends when `retry`.
    fn worker(&self, paths: Vec<PathBuf>, retry: bool) -> Arc<DownloadWorker> {
        save_policy(&self._grounds.0.settings, |policy| {
            policy.auto_retry_enabled = retry;
        });
        self.fixed.serve(&self.downloads, &paths);
        self.acquire.worker.clone()
    }

    /// Run the worker until the landing of what it finds settles.
    async fn land(&self, paths: Vec<PathBuf>) {
        let worker = self.worker(paths, false);
        worker.run_once(1).await;
        worker.wait_for_landings().await;
    }

    fn scalar<T>(&self, sql: &str) -> T
    where
        T: rusqlite::types::FromSql,
    {
        self.acquire.db.db().one(sql, [])
    }

    fn album_count(&self) -> i64 {
        self.scalar("SELECT COUNT(*) FROM local_albums WHERE retired_into_album_id IS NULL")
    }

    /// The track at `rel`: id, album, membership (source, locked) and
    /// availability.
    fn row_at(&self, rel: &str) -> (String, String, String, i64, String) {
        self.acquire.db.db().row(
            "SELECT id, local_album_id, membership_source, membership_locked, availability \
             FROM local_tracks WHERE root_id = 'music' AND relative_path = ?1",
            rusqlite::params![rel],
        )
    }

    /// A track's MusicBrainz identity: recording, release, release
    /// track, disc, position and source.
    fn identity(&self, track: &str) -> Option<TrackIdentityRow> {
        self.acquire.db.db().maybe_row(
            "SELECT recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source FROM local_track_external_identities \
             WHERE local_track_id = ?1",
            rusqlite::params![track],
        )
    }

    /// The album's identity row: release, source, chooser, time, revision.
    fn album_identity(&self, album: &str) -> (Option<String>, String, Option<String>, i64, i64) {
        self.acquire.db.db().row(
            "SELECT release_mbid, decision_source, selected_by_user_id, selected_at, \
             row_revision FROM local_album_external_identities WHERE local_album_id = ?1",
            rusqlite::params![album],
        )
    }

    /// A queued health-replace task for `release`'s album `album_id`,
    /// targeting `targets` (`local_track_id`, disc, track, release track index).
    async fn ask_health_replace(
        &self,
        task_id: &str,
        group: &str,
        release: &Release,
        album_id: &str,
        targets: &[(String, u32, u32, usize)],
    ) {
        let task = NewTask {
            album_title: release.title.clone(),
            origin: "edition".to_owned(),
            ..new_task(task_id, group)
        };
        let details = droppedneedle_acquire::downloads::store::TaskDetails {
            release_mbid: Some(release.id.clone()),
            ..Default::default()
        };
        let plan: TaskPlan = serde_json::from_value(serde_json::json!({
            "release_mbid": release.id,
            "album_wanted": targets
                .iter()
                .map(|(_, disc, track, _)| serde_json::json!({"disc": disc, "track": track}))
                .collect::<Vec<_>>(),
            "planned_album": {
                "album_id": album_id,
                "release_mbid": release.id,
                "replace": [],
            },
            "health_replace": {
                "targets": targets
                    .iter()
                    .map(|(track_id, disc, track, index)| {
                        let on = &release.tracks[*index];
                        serde_json::json!({
                            "local_track_id": track_id,
                            "disc": disc,
                            "track": track,
                            "release_track_mbid": on.id,
                            "recording_mbid": on.recording_id,
                        })
                    })
                    .collect::<Vec<_>>(),
            },
        }))
        .expect("health replace plan");
        let id = task_id.to_owned();
        self.acquire
            .journal
            .run("test.seed_health", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details(&id, &details, 1.0)?;
                store.set_task_plan(&id, &plan, 1.0)
            })
            .await
            .expect("task");
    }

    /// Where u-ada's play and star of `track` point: (play track, play
    /// album, starred).
    fn history(&self, track: &str) -> (String, String, bool) {
        self.acquire.db.db().row(
            "SELECT p.local_track_id, p.local_album_id, EXISTS(SELECT 1 FROM \
             catalog_user_favorites f WHERE f.item_kind = 'track' AND f.item_id = ?2) \
             FROM library_play_history p WHERE p.id = ?1",
            rusqlite::params![format!("play-{track}"), track],
        )
    }
}

type TrackIdentityRow = (
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    String,
);

/// The placement `release`'s track `index` gives, as a person's.
fn placed_on(release: &Release, index: usize) -> TrackIdentityRow {
    let on = release
        .tracks
        .iter()
        .find(|on| on.title == TITLES[index])
        .expect("track on release");
    (
        on.recording_id.clone(),
        Some(release.id.clone()),
        Some(on.id.clone()),
        Some(i64::from(on.disc)),
        Some(i64::from(on.position)),
        "manual".to_owned(),
    )
}

/// The names the import gives "Mysterons" and "Sour Times" on NEW.
const MYSTERONS: &str = "0101 Mysterons.flac";
const SOUR_TIMES: &str = "0201 Sour Times.flac";

/// A file of scenario `scenario`'s copy, in a folder of its own. Copy 4
/// sits where the naming template puts its album.
fn copy_rel(scenario: u16, name: &str) -> String {
    if scenario == 4 {
        format!("Portishead/Dummy 4/{name}")
    } else {
        format!("Copy {scenario}/{name}")
    }
}

/// A song request for "Sour Times" resolved to scenario `e`'s NEW, asked
/// by `origin`, whose downloaded file (laid out as on NEW) is tagged with
/// `release` and `group`, and with `recording` as its recording id.
/// Landed directly; answers the landing's decisions.
async fn land_song(
    rig: &JoinRig,
    task_id: &str,
    e: &Editions,
    (release, group): (&str, &str),
    recording: Option<&str>,
    origin: &str,
) -> Vec<(String, Option<String>)> {
    let song = rig.landed(task_id, &e.new, 1, FIXTURES[1]);
    let mut tags = vec![
        TagEdit::new(TagField::MusicBrainzReleaseId, vec![release.to_owned()]),
        TagEdit::new(TagField::MusicBrainzReleaseGroupId, vec![group.to_owned()]),
    ];
    if let Some(recording) = recording {
        tags.push(TagEdit::new(
            TagField::MusicBrainzRecordingId,
            vec![recording.to_owned()],
        ));
    }
    save_tags(&song, &tags).expect("tags save");
    let task = NewTask {
        album_title: e.new.title.clone(),
        origin: origin.to_owned(),
        ..new_task(task_id, &e.group)
    };
    let details = droppedneedle_acquire::downloads::store::TaskDetails {
        release_mbid: Some(e.new.id.clone()),
        track_title: Some(TITLES[1].to_owned()),
        ..Default::default()
    };
    let plan: TaskPlan = serde_json::from_value(serde_json::json!({
        "release_mbid": e.new.id,
        "track_album": {
            "album_artist": "Portishead",
            "basis": "requested_release",
            "wanted": [{"disc": 2, "track": 1}],
        },
    }))
    .expect("plan");
    let recording = e.new.tracks[1].recording_id.clone();
    let id = task_id.to_owned();
    rig.acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_track_task(&task, &recording, 1.0)?;
            store.set_task_details(&id, &details, 1.0)?;
            store.set_task_plan(&id, &plan, 1.0)
        })
        .await
        .expect("task");
    let row = rig.task(task_id).await;
    let landed = Landed {
        mounts: vec![rig.downloads.clone().into()],
        files: vec![Reported::path(song)],
    };
    rig.acquire.landing.land(&row, None, landed, false).await;
    decisions(&rig.acquire, task_id)
}

fn refused_as(code: &str) -> Vec<(String, Option<String>)> {
    vec![("rejected".to_owned(), Some(code.to_owned()))]
}

// A song request takes the song from any edition of its album: a file
// tagged as another release of the album's group, with its own recording
// id, imports filed as the release the request resolved to, even where a
// person chose the album's edition. It never changes the album's match.
// An upgrade, a file without its recording id and another album's file
// are refused as another edition, and a hand retry of a song lifts the
// album's blocked sources of another edition.
#[tokio::test]
async fn a_song_comes_from_any_edition_of_its_album() {
    let lengths = fixture_lengths();
    let scenarios: Vec<Editions> = (10..=17).map(|s| editions(s, &lengths)).collect();
    let releases: Vec<Release> = scenarios
        .iter()
        .flat_map(|e| {
            [
                e.old.clone(),
                e.new.clone(),
                e.new2.clone(),
                e.other.clone(),
            ]
        })
        .collect();
    let rig = join_rig(releases).await;
    let ed = |s: u16| &scenarios[usize::from(s) - 10];
    let new2 = |e: &Editions| (e.new2.id.clone(), e.group.clone());
    let song = |e: &Editions| e.new.tracks[1].recording_id.clone();
    let user = "user";

    // No copy in the library: another edition's file is the song, tagged
    // and filed as NEW.
    let free = ed(10);
    let (release, group) = new2(free);
    assert_eq!(
        land_song(
            &rig,
            "t-free",
            free,
            (&release, &group.to_uppercase()),
            Some(&song(free)),
            user
        )
        .await,
        imported()
    );
    let placed: Vec<PathBuf> = files_under(&rig.music, "flac");
    assert_eq!(placed.len(), 1);
    let format = droppedneedle_library::tags::format_for_path(&placed[0]).expect("format");
    let (tag, _) =
        droppedneedle_library::tags::read::read_scan_metadata(track_file(&placed[0]), format)
            .expect("tags read");
    assert_eq!(
        tag.musicbrainz_release_id.as_deref(),
        Some(free.new.id.as_str())
    );

    // A person chose NEW for the album: the song still comes from NEW2,
    // and the album keeps the person's edition.
    let chosen = ed(11);
    rig.plant(&copy_rel(11, MYSTERONS), 0, &chosen.new);
    rig.scan().await;
    let album = rig.album_of(&rig.track_at(&copy_rel(11, MYSTERONS)));
    rig.set_edition(&album, &chosen.group, &chosen.new.id, "manual");
    let (release, group) = new2(chosen);
    assert_eq!(
        land_song(
            &rig,
            "t-chosen",
            chosen,
            (&release, &group),
            Some(&song(chosen)),
            user
        )
        .await,
        imported()
    );
    assert_eq!(
        rig.album_identity(&album),
        (
            Some(chosen.new.id.clone()),
            "manual".to_owned(),
            Some("u-ada".to_owned()),
            5,
            3
        )
    );

    // An unsure automatic match stays unsure: the song from another
    // edition joins its album and neither confirms nor moves it.
    let unsure = ed(15);
    let mysterons = copy_rel(4, MYSTERONS).replace("Dummy 4", "Dummy 15");
    rig.plant(&mysterons, 0, &unsure.new);
    rig.scan().await;
    let album = rig.album_of(&rig.track_at(&mysterons));
    rig.set_edition(&album, &unsure.group, &unsure.new.id, "automatic");
    rig.sql(&format!(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, updated_at) VALUES ('{album}', 'unconfirmed', 'EDITION_UNCERTAIN', \
         '{}', 5)",
        unsure.new.id
    ));
    let (release, group) = new2(unsure);
    assert_eq!(
        land_song(
            &rig,
            "t-unsure",
            unsure,
            (&release, &group),
            Some(&song(unsure)),
            user
        )
        .await,
        imported()
    );
    let joined = rig.row_at(&copy_rel(4, SOUR_TIMES).replace("Dummy 4", "Dummy 15"));
    assert_eq!(joined.1, album, "the song joins the unsure album");
    assert_eq!(
        rig.album_identity(&album),
        (
            Some(unsure.new.id.clone()),
            "automatic".to_owned(),
            Some("u-ada".to_owned()),
            5,
            3
        )
    );
    let flag: String = rig.scalar(&format!(
        "SELECT reason_code FROM library_album_match_state WHERE local_album_id = '{album}'"
    ));
    assert_eq!(flag, "EDITION_UNCERTAIN");

    // An upgrade replaces a library file, so it keeps to the edition.
    let upgrade = ed(12);
    let (release, group) = new2(upgrade);
    assert_eq!(
        land_song(
            &rig,
            "t-upgrade",
            upgrade,
            (&release, &group),
            Some(&song(upgrade)),
            "upgrade"
        )
        .await,
        refused_as("not_pinned_edition")
    );

    // A file without its own recording id proves no song.
    let bare = ed(13);
    let (release, group) = new2(bare);
    assert_eq!(
        land_song(&rig, "t-bare", bare, (&release, &group), None, user).await,
        refused_as("not_pinned_edition")
    );

    // A file tagged with another album's group is not this album's song.
    let foreign = ed(14);
    assert_eq!(
        land_song(
            &rig,
            "t-foreign",
            foreign,
            (&foreign.other.id, &foreign.other.release_group_id),
            Some(&song(foreign)),
            user
        )
        .await,
        refused_as("not_pinned_edition")
    );

    // A song held because its place was taken keeps the album's match
    // flag when the retry places it.
    let held = ed(16);
    let folder = copy_rel(4, "").replace("Dummy 4", "Dummy 16");
    rig.plant(&format!("{folder}{MYSTERONS}"), 0, &held.new);
    rig.scan().await;
    let album = rig.album_of(&rig.track_at(&format!("{folder}{MYSTERONS}")));
    rig.set_edition(&album, &held.group, &held.new.id, "automatic");
    rig.sql(&format!(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, updated_at) VALUES ('{album}', 'unconfirmed', 'EDITION_UNCERTAIN', \
         '{}', 5)",
        held.new.id
    ));
    let taken = rig.music.join(format!("{folder}{SOUR_TIMES}"));
    std::fs::write(&taken, b"someone else's file").expect("place taken");
    let (release, group) = new2(held);
    let decided = land_song(
        &rig,
        "t-held",
        held,
        (&release, &group),
        Some(&song(held)),
        user,
    )
    .await;
    assert_eq!(decided[0].0, "held", "{decided:?}");
    std::fs::remove_file(&taken).expect("place freed");
    rig.acquire.held.tend().await;
    let placed = rig.row_at(&format!("{folder}{SOUR_TIMES}"));
    assert_eq!(placed.1, album, "the retry places the song on the album");
    let flag: String = rig.scalar(&format!(
        "SELECT reason_code FROM library_album_match_state WHERE local_album_id = '{album}'"
    ));
    assert_eq!(flag, "EDITION_UNCERTAIN");

    // A song file whose recording the pinned edition lacks is refused as
    // another edition, never held as a mismatch.
    let stray = ed(17);
    let (release, group) = new2(stray);
    let elsewhere = mb(17, 3, 9);
    assert_eq!(
        land_song(
            &rig,
            "t-stray",
            stray,
            (&release, &group),
            Some(&elsewhere),
            user
        )
        .await,
        refused_as("not_pinned_edition")
    );

    // While the pinned edition does not load, nothing stands in for it.
    let unloaded = editions(18, &lengths);
    let (release, group) = new2(&unloaded);
    assert_eq!(
        land_song(
            &rig,
            "t-unloaded",
            &unloaded,
            (&release, &group),
            Some(&song(&unloaded)),
            user
        )
        .await,
        refused_as("not_pinned_edition")
    );

    // A hand retry of the song lifts its album's sources refused as
    // another edition or for a quality outside the range, and only those.
    rig.sql(&format!(
        "UPDATE download_tasks SET status = 'failed', completed_at = 1, updated_at = 1 \
         WHERE id = 't-foreign'; \
         INSERT INTO download_quarantine (source, identity, release_group_mbid, reason, \
         quarantined_at, reason_code) VALUES \
         ('soulseek', 'peer-a', '{upper}', 'verify_failed', 1, 'not_pinned_edition'), \
         ('soulseek', 'peer-b', '{group}', 'verify_failed', 1, 'wrong_track'), \
         ('soulseek', 'peer-c', '{other}', 'verify_failed', 1, 'not_pinned_edition'), \
         ('soulseek', 'peer-d', '{group}', 'verify_failed', 1, 'quality_rejected'), \
         ('soulseek', 'peer-e', '{other}', 'verify_failed', 1, 'quality_rejected');",
        group = foreign.group,
        upper = foreign.group.to_uppercase(),
        other = free.group,
    ));
    let failed = rig.task("t-foreign").await;
    rig.acquire
        .worker
        .retry_now(
            &failed,
            false,
            &droppedneedle_acquire::downloads::queue_rows::Viewer {
                user_id: failed.user_id.clone(),
                admin: false,
            },
        )
        .await
        .expect("a hand retry starts");
    let left: Vec<String> = rig.acquire.db.db().column(
        "SELECT identity FROM download_quarantine ORDER BY identity",
        [],
    );
    assert!(
        left.contains(&"peer-b".to_owned()) && left.contains(&"peer-c".to_owned()),
        "{left:?}"
    );
    assert!(!left.contains(&"peer-a".to_owned()), "{left:?}");
    assert!(
        !left.contains(&"peer-d".to_owned()) && left.contains(&"peer-e".to_owned()),
        "{left:?}"
    );
}

// "Get missing tracks" on a copy whose files carry another edition's
// release id: the fetched track joins that copy, beside its files, and is
// placed on the edition a person chose. An old row at its path keeps its
// id, plays and star when it is that copy's own; never otherwise. On an
// automatic edition the import's own seal places it without confirming the
// match. Each scenario is one copy, all in one library.
#[tokio::test]
async fn a_fetched_track_joins_the_copy_it_was_fetched_for() {
    let lengths = fixture_lengths();
    let scenarios: Vec<Editions> = (1..=9).map(|s| editions(s, &lengths)).collect();
    let releases: Vec<Release> = scenarios
        .iter()
        .flat_map(|e| {
            [
                e.old.clone(),
                e.new.clone(),
                e.new2.clone(),
                e.other.clone(),
            ]
        })
        .collect();
    let rig = join_rig(releases).await;
    let ed = |s: u16| &scenarios[usize::from(s) - 1];

    // Every copy holds "Mysterons"; copies 2 to 5 also had "Sour Times",
    // whose file is gone. Copy 6 is matched automatically. Copy 8 is merged
    // into copy 9 later.
    let copies = [1, 2, 3, 4, 5, 7, 8, 9];
    for s in copies.into_iter().chain([6]) {
        rig.plant(&copy_rel(s, MYSTERONS), 0, &ed(s).old);
    }
    for s in 2..=5 {
        rig.plant(&copy_rel(s, SOUR_TIMES), 1, &ed(s).old);
    }
    rig.scan().await;
    let x: Vec<Option<String>> = (1..=9)
        .map(|s| {
            (2..=5)
                .contains(&s)
                .then(|| rig.track_at(&copy_rel(s, SOUR_TIMES)))
        })
        .collect();
    for s in 2..=5 {
        std::fs::remove_file(rig.music.join(copy_rel(s, SOUR_TIMES))).expect("file gone");
    }
    rig.scan().await;
    let albums: Vec<String> = (1..=9)
        .map(|s| {
            if copies.contains(&s) || s == 6 {
                rig.album_of(&rig.track_at(&copy_rel(s, MYSTERONS)))
            } else {
                String::new()
            }
        })
        .collect();
    let album = |s: u16| albums[usize::from(s) - 1].as_str();
    let x_of = |s: u16| x[usize::from(s) - 1].clone().expect("an old row");
    for s in copies {
        rig.set_edition(album(s), &ed(s).group, &ed(s).new.id, "manual");
        rig.place(
            &rig.track_at(&copy_rel(s, MYSTERONS)),
            &ed(s).new,
            0,
            "manual",
        );
    }
    rig.set_edition(album(6), &ed(6).group, &ed(6).new.id, "automatic");
    for s in 2..=5 {
        rig.place(&x_of(s), &ed(s).new, 1, "manual");
        rig.listen(&x_of(s));
    }
    rig.sql(&format!(
        "UPDATE local_tracks SET availability = 'excluded', manual_excluded = 1 \
         WHERE id = '{}'",
        x_of(5)
    ));
    let before = rig.album_count();
    let rig = &rig;
    let ask = |s: u16, task: &'static str| {
        let e = ed(s);
        let copy = album(s);
        async move {
            rig.ask(
                task,
                &e.group,
                &e.new.title,
                "user",
                Some(&e.new.id),
                Some((copy, &e.new.id)),
                &[(2, 1)],
            )
            .await;
        }
    };

    // 1. No row for the track. The first attempt fails; its automatic
    // retry fetches for the same copy.
    ask(1, "t-join-1").await;
    rig.sql(
        "UPDATE download_tasks SET status = 'failed', completed_at = 1, updated_at = 1 \
         WHERE id = 't-join-1'",
    );
    let identity_before = rig.album_identity(album(1));
    let retrying = rig.worker(
        vec![rig.landed("t-join-1", &ed(1).new, 1, FIXTURES[1])],
        true,
    );
    retrying.run_once(1).await;
    retrying.run_once(2).await;
    retrying.wait_for_landings().await;
    let fetched = copy_rel(1, SOUR_TIMES);
    let (track, on, source, locked, availability) = rig.row_at(&fetched);
    assert_eq!(
        (on.as_str(), source.as_str(), locked, availability.as_str()),
        (album(1), "manual", 1, "indexed"),
        "the retry's file joins the copy, beside its files, locked"
    );
    assert_eq!(rig.album_count(), before, "no new album");
    assert_eq!(
        rig.identity(&track),
        Some(placed_on(&ed(1).new, 1)),
        "placed on the chosen edition's disc 2"
    );
    assert_eq!(
        rig.album_identity(album(1)),
        identity_before,
        "the copy's match is left as it was"
    );

    // 2. The copy's own old row at the path: the file takes its id, and
    // its play and star stay where they were.
    ask(2, "t-join-2").await;
    rig.land(vec![rig.landed("t-join-2", &ed(2).new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, locked, availability) = rig.row_at(&copy_rel(2, SOUR_TIMES));
    assert_eq!(
        (track.as_str(), on.as_str(), locked, availability.as_str()),
        (x_of(2).as_str(), album(2), 1, "indexed")
    );
    assert_eq!(rig.identity(&track), Some(placed_on(&ed(2).new, 1)));
    assert_eq!(rig.history(&x_of(2)), (x_of(2), album(2).to_owned(), true));

    // 3. The copy's edition changed to another edition of the album after
    // the ask: the file still joins it under the old row's id, unplaced.
    ask(3, "t-join-3").await;
    rig.set_edition(album(3), &ed(3).group, &ed(3).new2.id, "manual");
    let identity_before = rig.album_identity(album(3));
    rig.land(vec![rig.landed("t-join-3", &ed(3).new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, locked, availability) = rig.row_at(&copy_rel(3, SOUR_TIMES));
    assert_eq!(
        (track.as_str(), on.as_str(), locked, availability.as_str()),
        (x_of(3).as_str(), album(3), 1, "indexed")
    );
    assert_eq!(rig.identity(&track), None, "its old place is gone");
    assert_eq!(rig.history(&x_of(3)), (x_of(3), album(3).to_owned(), true));
    assert_eq!(rig.album_identity(album(3)), identity_before);

    // 3b. The copy now names another album: the file is filed by its
    // tags under a new id, and the old row keeps everything, off the path.
    ask(4, "t-join-4").await;
    rig.set_edition(album(4), &mb(4, 1, 1), &ed(4).other.id, "manual");
    let (missing_at, old_identity): (i64, Option<String>) = rig.acquire.db.db().row(
        "SELECT t.missing_at, i.release_track_mbid FROM local_tracks t \
         LEFT JOIN local_track_external_identities i ON i.local_track_id = t.id WHERE t.id = ?1",
        rusqlite::params![x_of(4)],
    );
    rig.land(vec![rig.landed("t-join-4", &ed(4).new, 1, FIXTURES[1])])
        .await;
    let (filed, filed_on, _, _, _) = rig.row_at(&copy_rel(4, SOUR_TIMES));
    assert_ne!(filed, x_of(4), "a new id");
    assert_ne!(filed_on, album(4), "filed by its tags");
    let kept: (String, String, i64, Option<String>, String) = rig.acquire.db.db().row(
        "SELECT t.local_album_id, t.availability, t.missing_at, i.release_track_mbid, \
         t.relative_path FROM local_tracks t LEFT JOIN local_track_external_identities i \
         ON i.local_track_id = t.id WHERE t.id = ?1",
        rusqlite::params![x_of(4)],
    );
    assert_eq!(
        (kept.0.as_str(), kept.1.as_str(), kept.2, kept.3),
        (album(4), "missing", missing_at, old_identity)
    );
    assert_ne!(kept.4, copy_rel(4, SOUR_TIMES), "off the path");
    assert_eq!(rig.history(&x_of(4)), (x_of(4), album(4).to_owned(), true));
    let on_copy: i64 = rig.scalar(&format!(
        "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = '{}'",
        album(4)
    ));
    assert_eq!(on_copy, 2, "nothing joins the copy");

    // An excluded row at the path is never brought back: the file joins
    // under a new id, placed, and the row keeps its id, off the path.
    ask(5, "t-join-5").await;
    rig.land(vec![rig.landed("t-join-5", &ed(5).new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, _, availability) = rig.row_at(&copy_rel(5, SOUR_TIMES));
    assert_ne!(track, x_of(5));
    assert_eq!((on.as_str(), availability.as_str()), (album(5), "indexed"));
    assert_eq!(rig.identity(&track), Some(placed_on(&ed(5).new, 1)));
    let excluded: (String, String) = rig.acquire.db.db().row(
        "SELECT availability, relative_path FROM local_tracks WHERE id = ?1",
        rusqlite::params![x_of(5)],
    );
    assert_eq!(excluded.0, "excluded");
    assert_ne!(excluded.1, copy_rel(5, SOUR_TIMES));

    // 6. An automatic edition: the file joins the copy and the import's
    // own seal places it on that edition, without confirming the match.
    let before_6 = rig.album_count();
    ask(6, "t-join-6").await;
    rig.land(vec![rig.landed("t-join-6", &ed(6).new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, locked, _) = rig.row_at(&copy_rel(6, SOUR_TIMES));
    assert_eq!((on.as_str(), locked), (album(6), 1), "6: joins the copy");
    assert_eq!(rig.album_count(), before_6, "6: no new album");
    let identity = rig.identity(&track).expect("6: sealed");
    assert_eq!(
        (identity.2.as_deref(), identity.5.as_str()),
        (
            Some(placed_on(&ed(6).new, 1).2.as_deref().unwrap_or_default()),
            "automatic"
        ),
        "6: placed on the automatic edition"
    );
    assert_eq!(
        rig.album_identity(album(6)).4,
        3,
        "6: the match is not resealed"
    );

    // A custom edition sealed after the ask: the file joins, unplaced.
    ask(7, "t-join-7").await;
    rig.sql(&format!(
        "INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
         release_group_mbid, album_title, album_artist_name, source_album_revision, \
         input_revision, content_hash, sealed_by_user_id, sealed_at) \
         VALUES ('custom-7', '{0}', 1, '{1}', 'T', 'A', 1, 'i', 'h', 'u-ada', 0); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
         activated_at) VALUES ('{0}', 'custom-7', 0);",
        album(7),
        ed(7).group
    ));
    rig.land(vec![rig.landed("t-join-7", &ed(7).new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, locked, _) = rig.row_at(&copy_rel(7, SOUR_TIMES));
    assert_eq!((on.as_str(), locked), (album(7), 1));
    assert_eq!(rig.identity(&track), None);

    // The copy merged into another after the ask: the file follows it and
    // is placed there when it names the same edition.
    ask(8, "t-join-8").await;
    rig.sql(&format!(
        "UPDATE local_tracks SET local_album_id = '{1}' WHERE local_album_id = '{0}'; \
         UPDATE local_albums SET retired_into_album_id = '{1}' WHERE id = '{0}'; \
         UPDATE local_album_external_identities SET release_group_mbid = '{2}', \
         release_mbid = '{3}' WHERE local_album_id = '{1}';",
        album(8),
        album(9),
        ed(8).group,
        ed(8).new.id
    ));
    rig.land(vec![rig.landed("t-join-8", &ed(8).new, 1, FIXTURES[1])])
        .await;
    // Its files now sit in two folders: the file goes where the template
    // puts it.
    let (track, on, _, _, _) = rig.row_at(&format!("Portishead/Dummy 8/{SOUR_TIMES}"));
    assert_eq!(on, album(9), "on the album its copy joined");
    assert_eq!(rig.identity(&track), Some(placed_on(&ed(8).new, 1)));

    // A later scan files nothing elsewhere.
    rig.scan().await;
    for (s, rel) in [(1, copy_rel(1, SOUR_TIMES)), (2, copy_rel(2, SOUR_TIMES))] {
        let (track, on, _, _, availability) = rig.row_at(&rel);
        assert_eq!((on.as_str(), availability.as_str()), (album(s), "indexed"));
        assert_eq!(rig.identity(&track), Some(placed_on(&ed(s).new, 1)));
    }
}

/// Import "Sour Times" of `release` straight into the library, with no
/// copy given: a file of `task_id`'s download laid out as on `release`.
fn import_alone(
    rig: &JoinRig,
    task_id: &str,
    release: &Release,
) -> droppedneedle_library::import::ImportedAlbum {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    let track = release
        .tracks
        .iter()
        .position(|track| track.title == TITLES[1])
        .expect("track on release");
    let path = rig.landed(task_id, release, 1, FIXTURES[1]);
    rig.library
        .imports
        .import_download_joined(
            &DownloadImport {
                task_id: task_id.to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release: release.clone(),
                files: vec![ImportSource {
                    path,
                    track,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
        .expect("imported")
}

// A track added to an edition the library holds joins that album and its
// folder however it came, when nothing tells which copy it is for: a song
// request here, with no copy planned. On a person's edition it is placed
// there by hand, on an accepted automatic one by the import's own seal,
// and the album's match is left as it was. A guess, another edition and a
// copy that holds the track already are never joined, and a person's copy
// comes before an older automatic one. A song from another edition into a
// folder that keeps its own tags joins too, placed on the album's edition
// with its tags as they came.
#[tokio::test]
async fn an_added_track_joins_the_copy_on_its_edition() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    let lengths = fixture_lengths();
    let scenarios: Vec<Editions> = (20..=25).map(|s| editions(s, &lengths)).collect();
    let releases: Vec<Release> = scenarios
        .iter()
        .flat_map(|e| [e.old.clone(), e.new.clone(), e.new2.clone()])
        .collect();
    let rig = join_rig(releases).await;
    let ed = |s: u16| &scenarios[usize::from(s) - 20];
    let song = |e: &Editions| e.new.tracks[1].recording_id.clone();
    // A copy of scenario `s` holding "Mysterons" in `folder`, on `release`
    // chosen by `source`, its file placed there the same way.
    let copy = |s: u16, folder: &str, release: &Release, source: &str| {
        let rel = format!("{folder}/{MYSTERONS}");
        rig.plant(&rel, 0, release);
        (rel, s, release.clone(), source.to_owned())
    };
    let settle = |(rel, s, release, source): &(String, u16, Release, String)| {
        let album = rig.album_of(&rig.track_at(rel));
        rig.set_edition(&album, &ed(*s).group, &release.id, source);
        rig.place(&rig.track_at(rel), release, 0, source);
        album
    };
    let new = |s: u16| ed(s).new.clone();
    let planted = [
        copy(20, "Copy 20", &new(20), "manual"),
        copy(21, "Copy 21", &new(21), "automatic"),
        copy(22, "Copy 22", &new(22), "automatic"),
        copy(23, "Copy 23", &ed(23).new2, "manual"),
        copy(24, "Copy 24", &new(24), "manual"),
        copy(24, "Copy 24 second", &new(24), "automatic"),
        copy(25, "Copy 25", &new(25), "manual"),
    ];
    rig.plant(&copy_rel(24, SOUR_TIMES), 1, &new(24));
    rig.scan().await;
    let albums: Vec<String> = planted.iter().map(settle).collect();
    rig.place(
        &rig.track_at(&copy_rel(24, SOUR_TIMES)),
        &new(24),
        1,
        "manual",
    );
    rig.sql(&format!(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, updated_at) VALUES ('{}', 'unconfirmed', 'EDITION_UNCERTAIN', '{}', 5)",
        albums[2],
        new(22).id
    ));
    let user = "user";

    // (a) A person's edition: the file joins the copy's folder, locked to
    // it, placed by hand; no second album on the edition.
    let before = rig.album_count();
    let identity = rig.album_identity(&albums[0]);
    let e = ed(20);
    assert_eq!(
        land_song(&rig, "t-a", e, (&e.new.id, &e.group), Some(&song(e)), user).await,
        imported()
    );
    let (track, on, source, locked, availability) = rig.row_at(&copy_rel(20, SOUR_TIMES));
    assert_eq!(
        (on.as_str(), source.as_str(), locked, availability.as_str()),
        (albums[0].as_str(), "manual", 1, "indexed"),
        "(a) joins the copy"
    );
    assert_eq!(rig.identity(&track), Some(placed_on(&e.new, 1)), "(a)");
    assert_eq!(rig.album_count(), before, "(a) no new album");
    assert_eq!(rig.album_identity(&albums[0]), identity, "(a) match kept");

    // (b) An accepted automatic edition: the import's seal places the file
    // and leaves the album row alone.
    let identity = rig.album_identity(&albums[1]);
    let e = ed(21);
    assert_eq!(
        land_song(&rig, "t-b", e, (&e.new.id, &e.group), Some(&song(e)), user).await,
        imported()
    );
    let (track, on, _, _, _) = rig.row_at(&copy_rel(21, SOUR_TIMES));
    assert_eq!(on, albums[1], "(b) joins the copy");
    let placed = rig.identity(&track).expect("(b) placed");
    assert_eq!(
        (placed.2, placed.5.as_str()),
        (placed_on(&e.new, 1).2, "automatic"),
        "(b)"
    );
    assert_eq!(rig.album_identity(&albums[1]), identity, "(b) match kept");
    assert_eq!(rig.album_count(), before, "(b) no new album");

    // (c) An unsure guess is not joined: the file is filed by the naming
    // script, an album of its own.
    let e = ed(22);
    assert_eq!(
        land_song(&rig, "t-c", e, (&e.new.id, &e.group), Some(&song(e)), user).await,
        imported()
    );
    let (_, on, _, _, _) = rig.row_at(&copy_rel(4, SOUR_TIMES).replace("Dummy 4", "Dummy 22"));
    assert_ne!(on, albums[2], "(c) a guess is not joined");
    assert_eq!(rig.album_count(), before + 1, "(c)");

    // (d) A copy on another edition only is not joined.
    let filed = import_alone(&rig, "t-d", &new(23));
    assert_ne!(
        filed.album_id, albums[3],
        "(d) another edition is not joined"
    );
    assert_eq!(rig.album_count(), before + 2, "(d)");

    // (e) The person's copy holds the track already: the file joins the
    // other copy on the edition instead.
    let filed = import_alone(&rig, "t-e", &new(24));
    assert_eq!(filed.album_id, albums[5], "(e) joins the copy without it");
    assert_eq!(
        rig.row_at(&format!("Copy 24 second/{SOUR_TIMES}")).1,
        albums[5],
        "(e) beside that copy's files"
    );

    // (f) A song from another edition into a folder that keeps its own
    // tags joins the album's copy, placed on its edition, its tags as they
    // came.
    let e = ed(25);
    rig.library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut library = stored.into_inner();
            for root in &mut library.library_roots {
                root.rules.push(LibraryPathRule {
                    id: "own-rule".to_owned(),
                    relative_path: "Copy 25".to_owned(),
                    policy: IdentificationPolicy::LocalMetadata,
                });
            }
            Ok(library)
        })
        .expect("path rule saved");
    rig.library.core.refresh_registry();
    let before = rig.album_count();
    assert_eq!(
        land_song(&rig, "t-f", e, (&e.new2.id, &e.group), Some(&song(e)), user).await,
        imported()
    );
    let (track, on, _, _, _) = rig.row_at(&copy_rel(25, SOUR_TIMES));
    assert_eq!(on, albums[6], "(f) joins the album's copy");
    assert_eq!(rig.identity(&track), Some(placed_on(&e.new, 1)), "(f)");
    assert_eq!(rig.album_count(), before, "(f) no one-song second copy");
    let placed = rig.music.join(copy_rel(25, SOUR_TIMES));
    let format = droppedneedle_library::tags::format_for_path(&placed).expect("format");
    let (tag, _) =
        droppedneedle_library::tags::read::read_scan_metadata(track_file(&placed), format)
            .expect("tags read");
    assert_eq!(
        tag.musicbrainz_release_id.as_deref(),
        Some(e.new2.id.as_str()),
        "(f) its own tags are kept"
    );
}

// An import's match and its automatic-management queueing are part of the
// catalog commit that adds its files, so a stop around that commit never
// leaves one without the other: stopped right after it, the file already
// holds its identity and the album is queued; stopped just before it, the
// commit recovery resumes seals and queues the same way.
#[tokio::test]
async fn an_import_stopped_around_its_commit_keeps_its_match() {
    use droppedneedle_library::publish::CrashPoint;
    for point in [
        CrashPoint::AfterCatalogCommit,
        CrashPoint::BeforeCatalogCommit,
    ] {
        let lengths = fixture_lengths();
        let e = editions(1, &lengths);
        let rig = join_rig(vec![e.old.clone(), e.new.clone()]).await;
        rig.plant(&copy_rel(1, MYSTERONS), 0, &e.old);
        rig.scan().await;
        let album = rig.album_of(&rig.track_at(&copy_rel(1, MYSTERONS)));
        rig.set_edition(&album, &e.group, &e.new.id, "automatic");
        rig.sql("DELETE FROM library_management_automatic_queue");
        rig.ask(
            "t-stop",
            &e.group,
            &e.new.title,
            "user",
            Some(&e.new.id),
            Some((&album, &e.new.id)),
            &[(2, 1)],
        )
        .await;
        let row = rig.task("t-stop").await;
        let landed = rig.landed("t-stop", &e.new, 1, FIXTURES[1]);
        rig.library.publishing.arm_publish_crash(Some(point));
        rig.acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    files: vec![Reported {
                        path: landed,
                        size: None,
                    }],
                    mounts: vec![rig.downloads.clone().into()],
                },
                false,
            )
            .await;
        rig.library.publishing.arm_publish_crash(None);
        if point == CrashPoint::BeforeCatalogCommit {
            rig.library
                .publishing
                .publish_tick()
                .expect("recovery runs");
        }

        let (track, on, _, _, availability) = rig.row_at(&copy_rel(1, SOUR_TIMES));
        assert_eq!(
            (on.as_str(), availability.as_str()),
            (album.as_str(), "indexed"),
            "{point:?}"
        );
        let identity = rig
            .identity(&track)
            .unwrap_or_else(|| panic!("sealed with the commit at {point:?}"));
        assert_eq!(
            (identity.2.as_deref(), identity.5.as_str()),
            (
                Some(placed_on(&e.new, 1).2.as_deref().unwrap_or_default()),
                "automatic"
            ),
            "{point:?}"
        );
        let queued: i64 = rig.scalar(&format!(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
                 WHERE local_album_id = '{album}'"
        ));
        assert_eq!(
            queued, 1,
            "queued for automatic management with the commit at {point:?}"
        );
        let imported: i64 = rig.scalar(&format!(
            "SELECT COUNT(*) FROM library_track_management_state \
                 WHERE local_track_id = '{track}' AND last_outcome = 'imported'"
        ));
        assert_eq!(
            imported, 1,
            "the commit records the landed file as imported at {point:?}"
        );
    }
}

// A fetched track joining a copy in a folder that keeps its own tags (a
// Local metadata path rule inside an automatically managed folder) lands
// as it was downloaded, byte for byte, and is still matched; the naming
// script alone would have put it outside that rule. A landing stopped just
// before its catalog commit recovers the same way, with the folder's
// policy on its row. The same download into an ordinary folder is tagged.
#[tokio::test]
async fn a_download_into_a_folder_that_keeps_its_own_tags_keeps_them() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    use droppedneedle_library::publish::CrashPoint;
    use sha2::{Digest as _, Sha256};
    let sha256 = |path: &Path| -> String {
        Sha256::digest(std::fs::read(path).expect("file reads"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    for (own, crash) in [
        (true, None),
        (true, Some(CrashPoint::BeforeCatalogCommit)),
        (false, None),
    ] {
        let case = format!("own tags {own}, stopped {crash:?}");
        let lengths = fixture_lengths();
        let e = editions(1, &lengths);
        let rig = join_rig(vec![e.old.clone(), e.new.clone()]).await;
        rig.plant(&copy_rel(1, MYSTERONS), 0, &e.old);
        rig.scan().await;
        let album = rig.album_of(&rig.track_at(&copy_rel(1, MYSTERONS)));
        rig.set_edition(&album, &e.group, &e.new.id, "manual");
        if own {
            rig.library
                .settings
                .store()
                .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
                    let mut library = stored.into_inner();
                    for root in &mut library.library_roots {
                        root.rules.push(LibraryPathRule {
                            id: "own-rule".to_owned(),
                            relative_path: "Copy 1".to_owned(),
                            policy: IdentificationPolicy::LocalMetadata,
                        });
                    }
                    Ok(library)
                })
                .expect("path rule saved");
            rig.library.core.refresh_registry();
        }
        rig.ask(
            "t-own",
            &e.group,
            &e.new.title,
            "user",
            Some(&e.new.id),
            Some((&album, &e.new.id)),
            &[(2, 1)],
        )
        .await;
        let row = rig.task("t-own").await;
        let landed = rig.landed("t-own", &e.new, 1, FIXTURES[1]);
        // An album tag the release's tags would change.
        let downloaded_album = e.new.title.to_lowercase();
        save_tags(
            &landed,
            &[TagEdit::new(
                TagField::Album,
                vec![downloaded_album.clone()],
            )],
        )
        .expect("download retagged");
        let downloaded = sha256(&landed);
        rig.library.publishing.arm_publish_crash(crash);
        rig.acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    files: vec![Reported {
                        path: landed,
                        size: None,
                    }],
                    mounts: vec![rig.downloads.clone().into()],
                },
                false,
            )
            .await;
        rig.library.publishing.arm_publish_crash(None);
        if crash.is_some() {
            rig.library
                .publishing
                .publish_tick()
                .expect("recovery runs");
        }

        let (track, on, _, _, availability) = rig.row_at(&copy_rel(1, SOUR_TIMES));
        assert_eq!(
            (on.as_str(), availability.as_str()),
            (album.as_str(), "indexed"),
            "{case}"
        );
        let identity = rig
            .identity(&track)
            .unwrap_or_else(|| panic!("matched: {case}"));
        assert_eq!(identity.2, placed_on(&e.new, 1).2, "{case}");
        let placed = rig.music.join(copy_rel(1, SOUR_TIMES));
        let format = droppedneedle_library::tags::format_for_path(&placed).expect("format");
        let (tag, _) =
            droppedneedle_library::tags::read::read_scan_metadata(track_file(&placed), format)
                .expect("tags read");
        let policy: String = rig.scalar(&format!(
            "SELECT applied_policy FROM local_tracks WHERE id = '{track}'"
        ));
        if own {
            assert_eq!(sha256(&placed), downloaded, "{case}");
            assert_eq!(tag.album, downloaded_album, "{case}");
            assert_eq!(policy, "local_metadata", "{case}");
        } else {
            assert_ne!(sha256(&placed), downloaded, "{case}");
            assert_eq!(tag.album, e.new.title, "{case}");
            assert_eq!(policy, "automatic", "{case}");
        }
    }
}

// A plain download skips a first library folder that keeps its own tags
// for the first one with automatic tags, and is tagged there. When every
// folder keeps its own tags, it lands in the first, as it came. Missing
// tracks of an album the first folder already holds stay with it.
#[tokio::test]
async fn a_plain_download_prefers_a_folder_with_automatic_tags() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, TypedLibrary,
    };
    use sha2::{Digest as _, Sha256};
    let sha256 = |path: &Path| -> String {
        Sha256::digest(std::fs::read(path).expect("file reads"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    for (second, owned) in [
        (EffectivePolicy::Automatic, false),
        (EffectivePolicy::LocalMetadata, false),
        (EffectivePolicy::Automatic, true),
    ] {
        let case = format!("second folder {second:?}, album already held {owned}");
        let lengths = fixture_lengths();
        let e = editions(1, &lengths);
        let rig = join_rig(vec![e.new2.clone()]).await;
        rig.library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
                let mut library = stored.into_inner();
                for root in &mut library.library_roots {
                    root.policy = IdentificationPolicy::LocalMetadata;
                }
                Ok(library)
            })
            .expect("first folder keeps its own tags");
        let second_dir = rig.music.with_file_name("second");
        std::fs::create_dir_all(&second_dir).expect("second root");
        rig.library
            .scans
            .add_root(
                Some("second".to_owned()),
                second_dir.to_string_lossy().into_owned(),
                second,
            )
            .expect("second root adds");
        if owned {
            rig.plant(&copy_rel(1, MYSTERONS), 0, &e.new2);
            rig.scan().await;
        }
        rig.ask(
            "t-plain",
            &e.group,
            &e.new2.title,
            "user",
            Some(&e.new2.id),
            None,
            &[],
        )
        .await;
        let wanted = if owned { 1..2 } else { 0..2 };
        let files: Vec<PathBuf> = wanted
            .map(|index| rig.landed("t-plain", &e.new2, index, FIXTURES[index]))
            .collect();
        let downloaded: Vec<String> = files.iter().map(|file| sha256(file)).collect();
        rig.land(files).await;

        let rows: Vec<(String, String, String)> = rig.acquire.db.db().rows(
            "SELECT root_id, relative_path, applied_policy FROM local_tracks \
             ORDER BY relative_path",
            [],
        );
        assert_eq!(rows.len(), 2, "{case}: {rows:?}");
        if owned {
            for (root, _, _) in &rows {
                assert_eq!(root, "music", "{case}: {rows:?}");
            }
            continue;
        }
        for (row, downloaded) in rows.iter().zip(&downloaded) {
            let (root, rel, policy) = row;
            if second == EffectivePolicy::Automatic {
                assert_eq!(
                    (root.as_str(), policy.as_str()),
                    ("second", "automatic"),
                    "{case}"
                );
                assert_ne!(&sha256(&second_dir.join(rel)), downloaded, "{case}");
            } else {
                assert_eq!(
                    (root.as_str(), policy.as_str()),
                    ("music", "local_metadata"),
                    "{case}"
                );
                assert_eq!(&sha256(&rig.music.join(rel)), downloaded, "{case}");
            }
        }
    }
}

// An upgrade lands in the album its old copy was on, on the edition a
// person chose, even when the copy's files carry another edition's tags;
// the old copy's play follows. With two copies of the album, "Get missing
// tracks" on one matches that copy's edition and leaves the other alone,
// even when the other holds the recording.
#[tokio::test]
async fn upgrades_and_second_copies_keep_to_their_album() {
    let lengths = fixture_lengths();
    let e = editions(1, &lengths);
    let two = editions(2, &lengths);
    // Copy B of album 2 is on Q, an edition of its own.
    let q = edition(2, 0, 5, &[&[0, 1]], &lengths);
    let rig = join_rig(vec![
        e.old.clone(),
        e.new.clone(),
        two.old.clone(),
        two.new.clone(),
        q.clone(),
    ])
    .await;

    // Upgrade: "Mysterons" is an mp3 on NEW's track 1, with a play.
    let mp3 = copy_rel(1, "0101 Mysterons.mp3");
    rig.plant_from(&mp3, "mp3_full_01.mp3", 0, &e.old);
    rig.plant(&copy_rel(1, SOUR_TIMES), 1, &e.old);
    // Copy B (older) of album 2, then copy A.
    rig.plant(&copy_rel(20, MYSTERONS), 0, &two.old);
    rig.plant(&copy_rel(20, SOUR_TIMES), 1, &two.old);
    rig.scan().await;
    rig.plant(&copy_rel(21, MYSTERONS), 0, &two.old);
    rig.scan().await;
    let old = rig.track_at(&mp3);
    let album = rig.album_of(&old);
    rig.set_edition(&album, &e.group, &e.new.id, "manual");
    rig.place(&old, &e.new, 0, "manual");
    rig.place(&rig.track_at(&copy_rel(1, SOUR_TIMES)), &e.new, 1, "manual");
    rig.listen(&old);
    let copy_b = rig.album_of(&rig.track_at(&copy_rel(20, MYSTERONS)));
    let copy_a = rig.album_of(&rig.track_at(&copy_rel(21, MYSTERONS)));
    assert_ne!(copy_a, copy_b, "two copies");
    rig.set_edition(&copy_b, &two.group, &q.id, "manual");
    rig.set_edition(&copy_a, &two.group, &two.new.id, "manual");
    rig.sql(&format!(
        "UPDATE local_albums SET created_at = 1 WHERE id = '{copy_b}'; \
         UPDATE local_albums SET created_at = 2 WHERE id = '{copy_a}';"
    ));
    let before = rig.album_count();

    rig.ask(
        "t-upgrade",
        &e.group,
        &e.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig.land(vec![rig.landed(
        "t-upgrade",
        &e.new,
        0,
        "flac_full_01.flac",
    )])
    .await;
    let (flac, on, _, locked, _) = rig.row_at(&copy_rel(1, MYSTERONS));
    assert_ne!(flac, old);
    assert_eq!((on.as_str(), locked), (album.as_str(), 1));
    assert_eq!(rig.album_count(), before);
    assert_eq!(rig.identity(&flac), Some(placed_on(&e.new, 0)));
    assert!(
        !rig.music.join(&mp3).exists(),
        "the mp3 is in the recycle bin"
    );
    assert_eq!(rig.history(&old).0, flac, "the play follows the new file");
    let alias: String = rig.scalar(&format!(
        "SELECT local_track_id FROM local_track_aliases WHERE alias = '{old}'"
    ));
    assert_eq!(alias, flac, "the mp3's id opens the flac");

    // Two copies: "Get missing tracks" on copy A.
    let b_before: Vec<(String, String)> = rig.acquire.db.db().rows(
        "SELECT id, relative_path FROM local_tracks WHERE local_album_id = ?1 ORDER BY id",
        rusqlite::params![&copy_b],
    );
    rig.ask(
        "t-copy-a",
        &two.group,
        &two.new.title,
        "user",
        Some(&two.new.id),
        Some((&copy_a, &two.new.id)),
        &[(2, 1)],
    )
    .await;
    rig.land(vec![rig.landed("t-copy-a", &two.new, 1, FIXTURES[1])])
        .await;
    let (track, on, _, _, _) = rig.row_at(&copy_rel(21, SOUR_TIMES));
    assert_eq!(on, copy_a);
    assert_eq!(rig.identity(&track), Some(placed_on(&two.new, 1)));
    let b_after: Vec<(String, String)> = rig.acquire.db.db().rows(
        "SELECT id, relative_path FROM local_tracks WHERE local_album_id = ?1 ORDER BY id",
        rusqlite::params![&copy_b],
    );
    assert_eq!(b_after, b_before, "copy B is untouched");
}

// An upgrade replaces what the library holds and adds nothing: the album's
// track the library lacks is left out of it, and the upgrade is done, not
// short of that track ("Get missing tracks" is its own download).
// Also checks: a mismatched unowned track is not held, a 1-track partial
// upgrade keeps an existing FormatNotListed hold, manual Match on a held
// upgrade entry still imports unowned files, and importing the last held
// file of a partial-album upgrade settles the task as Completed.
#[tokio::test]
async fn an_upgrade_adds_no_track_the_library_lacks() {
    let lengths = fixture_lengths();
    let e1 = editions(1, &lengths);
    let e2 = editions(2, &lengths);
    let e3 = editions(3, &lengths);
    let e4 = editions(4, &lengths);
    let e5 = editions(5, &lengths);
    let rig = join_rig(vec![
        e1.old.clone(),
        e1.new.clone(),
        e2.old.clone(),
        e2.new.clone(),
        e3.old.clone(),
        e3.new.clone(),
        e4.old.clone(),
        e4.new.clone(),
        e5.old.clone(),
        e5.new.clone(),
    ])
    .await;
    // Plant each album with only track 1 as an mp3 (lacking track 2).
    let setups = [(1u16, &e1), (2, &e2), (3, &e3), (4, &e4), (5, &e5)];
    let mp3s: Vec<String> = setups
        .iter()
        .map(|(n, e)| {
            let rel = copy_rel(*n, "0101 Mysterons.mp3");
            rig.plant_from(&rel, "mp3_full_01.mp3", 0, &e.old);
            rel
        })
        .collect();
    rig.scan().await;
    let mut olds = Vec::new();
    let mut albums = Vec::new();
    for ((_, e), mp3) in setups.iter().zip(&mp3s) {
        let old = rig.track_at(mp3);
        let album = rig.album_of(&old);
        rig.set_edition(&album, &e.group, &e.new.id, "manual");
        rig.place(&old, &e.new, 0, "manual");
        olds.push(old);
        albums.push(album);
    }

    // 1. Standard album upgrade: replaces owned track 1, leaves unowned track 2 out.
    rig.ask(
        "t-upgrade",
        &e1.group,
        &e1.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig.land(vec![
        rig.landed("t-upgrade", &e1.new, 0, "flac_full_01.flac"),
        rig.landed("t-upgrade", &e1.new, 1, FIXTURES[1]),
    ])
    .await;
    let (flac, on, _, _, _) = rig.row_at(&copy_rel(1, MYSTERONS));
    assert_ne!(flac, olds[0], "the flac replaced the mp3");
    assert_eq!(on, albums[0]);
    let on_album: Vec<(String, String)> = rig.acquire.db.db().rows(
        "SELECT relative_path, availability FROM local_tracks WHERE local_album_id = ?1 \
         AND availability = 'indexed' ORDER BY relative_path",
        rusqlite::params![&albums[0]],
    );
    assert_eq!(
        on_album,
        vec![(copy_rel(1, MYSTERONS), "indexed".to_owned())],
        "the track the library lacked is not added"
    );
    assert_eq!(rig.album_count(), 5);
    assert_eq!(rig.task("t-upgrade").await.status, TaskStatus::Completed);

    // 2. Mismatched unowned track (TagMismatch) is dropped as extra, not held.
    rig.ask(
        "t-tag-mismatch",
        &e2.group,
        &e2.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    let mismatch_track = rig.landed("t-tag-mismatch", &e2.new, 1, FIXTURES[1]);
    save_tags(
        &mismatch_track,
        &[TagEdit::new(
            TagField::Title,
            vec!["Totally Unrelated Song Title".to_owned()],
        )],
    )
    .expect("retag mismatch track");
    rig.land(vec![
        rig.landed("t-tag-mismatch", &e2.new, 0, "flac_full_01.flac"),
        mismatch_track,
    ])
    .await;
    let (flac2, _, _, _, _) = rig.row_at(&copy_rel(2, MYSTERONS));
    assert_ne!(
        flac2, olds[1],
        "owned track 1 upgraded despite unowned mismatch"
    );
    let held_mismatch: i64 = rig.scalar(
        "SELECT COUNT(*) FROM acquire_held_files WHERE source_task_id = 't-tag-mismatch' \
         AND state = 'held'",
    );
    assert_eq!(
        held_mismatch, 0,
        "mismatched unowned track must not be held during an album upgrade"
    );
    assert_eq!(
        rig.task("t-tag-mismatch").await.status,
        TaskStatus::Completed
    );

    // 3. Partial-album upgrade containing only the owned track keeps a FormatNotListed hold.
    let held_dir = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held dir");
    let fmt_file = held_dir.join("e3-format-hold.flac");
    std::fs::copy(fixture("flac_full_01.flac"), &fmt_file).expect("copy format hold file");
    let e3_group = e3.group.clone();
    let fmt_file_id: i64 = rig
        .acquire
        .db
        .write("test.seed_format_hold", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) \
                 VALUES ('u-ada', 'download', ?1, ?2, 'held', 1, 9999999999)",
                rusqlite::params![format!("album:{e3_group}"), e3_group],
            )?;
            let entry = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 reason, source, source_task_id, state, created_at) \
                 VALUES (?1, 'held', 'e3-format-hold.flac', 'e3-format-hold.flac', \
                 'format_not_listed', 'soulseek', 't-prior-fmt', 'held', 1)",
                rusqlite::params![entry],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .await
        .expect("seed format hold");
    rig.ask(
        "t-one-track",
        &e3.group,
        &e3.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig.land(vec![rig.landed(
        "t-one-track",
        &e3.new,
        0,
        "flac_full_01.flac",
    )])
    .await;
    let (flac3, _, _, _, _) = rig.row_at(&copy_rel(3, MYSTERONS));
    assert_ne!(flac3, olds[2], "single owned track upgraded");
    assert_eq!(rig.task("t-one-track").await.status, TaskStatus::Completed);
    let fmt_state: String = rig.acquire.db.db().one(
        "SELECT state FROM acquire_held_files WHERE id = ?1",
        rusqlite::params![fmt_file_id],
    );
    assert_eq!(
        fmt_state, "held",
        "1-track partial upgrade must not discard an existing FormatNotListed hold"
    );

    // 4. Manual Match (Gate::PersonChoseAlbum) on a held upgrade entry still imports unowned files.
    rig.ask(
        "t-held-match",
        &e4.group,
        &e4.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig.sql("UPDATE download_tasks SET status = 'failed' WHERE id = 't-held-match'");
    let match_src = rig.landed("t-held-match", &e4.new, 1, FIXTURES[1]);
    let match_held_name = "e4-held-match.flac";
    std::fs::copy(&match_src, held_dir.join(match_held_name)).expect("copy match held file");
    let e4_group = e4.group.clone();
    let (match_entry, match_file_id): (i64, i64) = rig
        .acquire
        .db
        .write("test.seed_held_match", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) \
                 VALUES ('u-ada', 'download', ?1, ?2, 'held', 1, 9999999999)",
                rusqlite::params![format!("album:{e4_group}"), e4_group],
            )?;
            let entry = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 reason, source, source_task_id, state, created_at) \
                 VALUES (?1, 'held', ?2, ?2, 'no_album_match', 'soulseek', 't-held-match', \
                 'held', 1)",
                rusqlite::params![entry, match_held_name],
            )?;
            Ok((entry, tx.last_insert_rowid()))
        })
        .await
        .expect("seed held match");
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let match_acted = rig
        .acquire
        .held
        .match_album(&viewer, match_entry, &e4.group, None, "u-ada")
        .await
        .expect("held match runs");
    assert_eq!(
        match_acted.imported, 1,
        "manual Match on a held upgrade must import matched unowned files"
    );
    let match_state: String = rig.acquire.db.db().one(
        "SELECT state FROM acquire_held_files WHERE id = ?1",
        rusqlite::params![match_file_id],
    );
    assert_eq!(match_state, "imported");

    // 5. settle_task completes a held partial-album upgrade once its held files are imported.
    rig.ask(
        "t-held-settle",
        &e5.group,
        &e5.new.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig.sql("UPDATE download_tasks SET status = 'failed' WHERE id = 't-held-settle'");
    let settle_src = rig.landed("t-held-settle", &e5.new, 0, "flac_full_01.flac");
    let settle_held_name = "e5-held-settle.flac";
    std::fs::copy(&settle_src, held_dir.join(settle_held_name)).expect("copy settle held file");
    let e5_group = e5.group.clone();
    let e5_release = e5.new.id.clone();
    let e5_track = e5.new.tracks[0].id.clone();
    let e5_recording = e5.new.tracks[0].recording_id.clone();
    let (settle_entry, settle_file_id): (i64, i64) = rig
        .acquire
        .db
        .write("test.seed_held_settle", move |tx| {
            tx.execute(
                "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                 release_group_mbid, state, created_at, expires_at) \
                 VALUES ('u-ada', 'download', ?1, ?2, 'held', 1, 9999999999)",
                rusqlite::params![format!("album:{e5_group}"), e5_group],
            )?;
            let entry = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 release_mbid, release_track_mbid, recording_mbid, track_number, disc_number, \
                 reason, source, source_task_id, state, created_at) \
                 VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, 'no_better_than_yours', \
                 'soulseek', 't-held-settle', 'held', 1)",
                rusqlite::params![entry, settle_held_name, e5_release, e5_track, e5_recording],
            )?;
            Ok((entry, tx.last_insert_rowid()))
        })
        .await
        .expect("seed held settle");
    let settle_acted = rig
        .acquire
        .held
        .import(&viewer, settle_entry, Some(vec![settle_file_id]), "u-ada")
        .await
        .expect("held import runs");
    assert_eq!(settle_acted.imported, 1);
    let (flac5, _, _, _, _) = rig.row_at(&copy_rel(5, MYSTERONS));
    assert_ne!(flac5, olds[4], "held upgrade track 1 replaced the mp3");
    assert_eq!(
        rig.task("t-held-settle").await.status,
        TaskStatus::Completed,
        "partial-album upgrade task settles to Completed once its held files are imported"
    );
}

// A joined import stopped before its catalog commit is finished by
// recovery exactly as it would have been: joined and placed. Until then
// the same download landing again is refused and leaves the record that
// recovery reads alone; the staging folder goes once the journal settles.
#[tokio::test]
async fn a_joined_import_recovers_joined() {
    let lengths = fixture_lengths();
    let e = editions(1, &lengths);
    let x_case = editions(2, &lengths);
    let rig = join_rig(vec![
        e.old.clone(),
        e.new.clone(),
        x_case.old.clone(),
        x_case.new.clone(),
    ])
    .await;
    rig.plant(&copy_rel(1, MYSTERONS), 0, &e.old);
    rig.plant(&copy_rel(2, MYSTERONS), 0, &x_case.old);
    rig.plant(&copy_rel(2, SOUR_TIMES), 1, &x_case.old);
    rig.scan().await;
    let x = rig.track_at(&copy_rel(2, SOUR_TIMES));
    std::fs::remove_file(rig.music.join(copy_rel(2, SOUR_TIMES))).expect("file gone");
    rig.scan().await;
    let album = rig.album_of(&rig.track_at(&copy_rel(1, MYSTERONS)));
    let album_x = rig.album_of(&rig.track_at(&copy_rel(2, MYSTERONS)));
    rig.set_edition(&album, &e.group, &e.new.id, "manual");
    rig.set_edition(&album_x, &x_case.group, &x_case.new.id, "manual");
    rig.sql(&format!(
        "UPDATE local_tracks SET availability = 'excluded', manual_excluded = 1 WHERE id = '{x}'"
    ));
    let staging = rig.music.join(".droppedneedle-management-import");

    for (task, s, eds, copy) in [
        ("t-crash", 1u16, &e, &album),
        ("t-crash-x", 2, &x_case, &album_x),
    ] {
        rig.ask(
            task,
            &eds.group,
            &eds.new.title,
            "user",
            Some(&eds.new.id),
            Some((copy, &eds.new.id)),
            &[(2, 1)],
        )
        .await;
        rig.library.publishing.arm_publish_crash(Some(
            droppedneedle_library::publish::CrashPoint::BeforeCatalogCommit,
        ));
        let landed = rig.landed(task, &eds.new, 1, FIXTURES[1]);
        let row = rig.task(task).await;
        let landing = |paths: Vec<PathBuf>| Landed {
            files: paths
                .into_iter()
                .map(|path| Reported { path, size: None })
                .collect(),
            mounts: vec![rig.downloads.clone().into()],
        };
        rig.acquire
            .landing
            .land(&row, None, landing(vec![landed.clone()]), false)
            .await;
        rig.library.publishing.arm_publish_crash(None);
        let folder = staging.join(task);
        let record = std::fs::read(folder.join("provenance.json")).expect("record kept");

        // The same download lands again before recovery.
        let again = rig.landed(task, &eds.new, 1, FIXTURES[1]);
        let report = rig
            .acquire
            .landing
            .land(&row, None, landing(vec![again]), false)
            .await;
        assert!(
            matches!(report.result, LandingResult::Rejected(_)),
            "{:?}",
            report.result
        );
        assert_eq!(
            std::fs::read(folder.join("provenance.json")).expect("record kept"),
            record,
            "the record recovery reads is unchanged"
        );

        rig.library
            .publishing
            .publish_tick()
            .expect("recovery runs");
        let (track, on, _, locked, availability) = rig.row_at(&copy_rel(s, SOUR_TIMES));
        assert_eq!(
            (on.as_str(), locked, availability.as_str()),
            (copy.as_str(), 1, "indexed")
        );
        assert_eq!(rig.identity(&track), Some(placed_on(&eds.new, 1)));
        if s == 2 {
            assert_ne!(track, x, "the excluded row is not brought back");
            let gone: String = rig.scalar(&format!(
                "SELECT relative_path FROM local_tracks WHERE id = '{x}'"
            ));
            assert_ne!(gone, copy_rel(2, SOUR_TIMES));
        }
    }
    crate::common::library::services(&rig.library)
        .run_recovery()
        .await;
    assert!(!staging.exists(), "staging removed once settled");
}

// The release track a file is fetched for is already held by another
// file of the copy: the new file joins the copy unplaced, and the holder
// keeps its place, whether the import goes straight through or stops
// before its catalog commit and recovery finishes it. Either way the album
// lands in the library of the person it was for (a held import of a
// download carries them).
#[tokio::test]
async fn a_held_release_track_is_not_given_away() {
    use droppedneedle_acquire::landing::ports::{
        ImportFile, ImportOrigin, ImportRequest, LandingLibrary,
    };
    use droppedneedle_library::publish::CrashPoint;
    for crash in [None, Some(CrashPoint::BeforeCatalogCommit)] {
        let lengths = fixture_lengths();
        let e = editions(1, &lengths);
        let rig = join_rig(vec![e.old.clone(), e.new.clone()]).await;
        rig.plant(&copy_rel(1, MYSTERONS), 0, &e.old);
        rig.plant(&copy_rel(1, "bonus.flac"), 1, &e.old);
        rig.scan().await;
        let holder = rig.track_at(&copy_rel(1, "bonus.flac"));
        let album = rig.album_of(&holder);
        rig.set_edition(&album, &e.group, &e.new.id, "manual");
        rig.place(&holder, &e.new, 1, "manual");
        let port = LibraryLanding::new(
            &rig.library,
            every_priority(Arc::new(Releases(vec![e.new.clone()]))),
        );
        let file = rig.landed("t-held", &e.new, 1, FIXTURES[1]);
        rig.library.publishing.arm_publish_crash(crash);
        let imported = port
            .import(ImportRequest {
                task_id: "t-held".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                read_beneath: None,
                release: e.new.clone(),
                join: Some(droppedneedle_library::import::ImportJoin {
                    album_id: album.clone(),
                    release_mbid: e.new.id.clone(),
                    replaced: Vec::new(),
                }),
                files: vec![ImportFile {
                    path: file,
                    track: 1,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: Some("u-ada".to_owned()),
                holders: vec![droppedneedle_library::holdings::Holder {
                    user_id: "u-ada".to_owned(),
                    approval: false,
                    asked_at: 1,
                    wants: droppedneedle_library::holdings::Wants::Album,
                    pressed_at: None,
                }],
                sidecars: Vec::new(),
                require_tag_write: false,
            })
            .await;
        if crash.is_some() {
            assert!(imported.is_err(), "stopped before its commit");
            rig.library.publishing.arm_publish_crash(None);
            rig.library
                .publishing
                .publish_tick()
                .expect("recovery runs");
        } else {
            imported.expect("import publishes");
        }
        let (track, on, _, locked, _) = rig.row_at(&copy_rel(1, SOUR_TIMES));
        assert_eq!((on.as_str(), locked), (album.as_str(), 1), "{crash:?}");
        assert_eq!(rig.identity(&track), None, "{crash:?}");
        assert_eq!(
            rig.identity(&holder),
            Some(placed_on(&e.new, 1)),
            "{crash:?}"
        );
        let holders: String = rig.scalar(&format!(
            "SELECT group_concat(user_id || ' ' || state) FROM library_user_albums \
             WHERE local_album_id = '{album}'"
        ));
        assert_eq!(holders, "u-ada added", "{crash:?}");
    }
}

/// One copy of scenario `s` on OLD's files whose edition a person set to
/// NEW, with a rig of its own. The copy's track `1 - index` is placed on
/// NEW; its track `index` sits at `o_name`, on no track of NEW: another
/// version of NEW's track, row O, with u-ada's play, star and playlist
/// entry and a title override. With `other_recording`, NEW's track is
/// another recording than O's.
struct VersionCase {
    rig: JoinRig,
    e: Editions,
    index: usize,
    album: String,
    old: String,
    o_name: String,
}

impl VersionCase {
    async fn new(s: u16, index: usize, other_recording: bool, o_name: &str) -> Self {
        let mut e = editions(s, &fixture_lengths());
        if other_recording {
            for track in e.new.tracks.iter_mut().filter(|t| t.title == TITLES[index]) {
                track.recording_id = mb(s, 3, 7);
            }
        }
        let rig = join_rig(vec![e.old.clone(), e.new.clone(), e.new2.clone()]).await;
        let kept = 1 - index;
        let kept_rel = copy_rel(s, [MYSTERONS, SOUR_TIMES][kept]);
        rig.plant(&kept_rel, kept, &e.old);
        rig.plant(&copy_rel(s, o_name), index, &e.old);
        rig.scan().await;
        let old = rig.track_at(&copy_rel(s, o_name));
        let album = rig.album_of(&old);
        rig.set_edition(&album, &e.group, &e.new.id, "manual");
        rig.place(&rig.track_at(&kept_rel), &e.new, kept, "manual");
        rig.listen(&old);
        rig.sql(&format!(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at) \
             VALUES ('list', 'L', 0, 0); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
             album_name, source_type, created_at, library_file_id) \
             VALUES ('entry', 'list', 0, 'T', 'A', 'B', 'local', 0, '{old}'); \
             INSERT INTO library_management_overrides (id, subject_kind, local_track_id, \
             field_name, value_json, mode, subject_revision, created_at, updated_at) \
             VALUES ('title', 'track', '{old}', 'title', '\"Radio Edit\"', 'replace', 1, 0, 0);"
        ));
        Self {
            rig,
            e,
            index,
            album,
            old,
            o_name: o_name.to_owned(),
        }
    }

    /// "Get missing tracks" for NEW's track, replacing O.
    async fn ask(&self, task_id: &str) {
        let track = self
            .e
            .new
            .tracks
            .iter()
            .find(|track| track.title == TITLES[self.index])
            .expect("track on NEW");
        self.rig
            .ask_replacing(
                task_id,
                &self.e.group,
                &self.e.new.title,
                "user",
                Some(&self.e.new.id),
                Some((&self.album, &self.e.new.id)),
                &[(track.disc, track.position)],
                &[(&track.id, &self.old)],
            )
            .await;
    }

    /// The download of NEW's "Sour Times".
    fn sour(&self, task_id: &str) -> PathBuf {
        self.rig.landed(task_id, &self.e.new, 1, FIXTURES[1])
    }

    /// Land `file` for the task through the landing alone.
    async fn land_directly(&self, task_id: &str, file: PathBuf) -> LandingReport {
        let row = self.rig.task(task_id).await;
        self.rig
            .acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    files: vec![Reported::path(file)],
                    mounts: vec![self.rig.downloads.clone().into()],
                },
                false,
            )
            .await
    }
}

impl JoinRig {
    fn availability(&self, track: &str) -> String {
        self.scalar(&format!(
            "SELECT availability FROM local_tracks WHERE id = '{track}'"
        ))
    }

    /// Where O's play, star, playlist entry and title override are:
    /// (play's track, starred track, entry's track, override's track).
    fn version_history(&self, old: &str) -> (String, String, String, String) {
        self.acquire.db.db().row(
            "SELECT (SELECT local_track_id FROM library_play_history WHERE id = 'play-' || ?1), \
             (SELECT item_id FROM catalog_user_favorites WHERE item_kind = 'track' \
               AND user_id = 'u-ada'), \
             (SELECT library_file_id FROM catalog_playlist_tracks WHERE id = 'entry'), \
             (SELECT local_track_id FROM library_management_overrides WHERE id = 'title')",
            rusqlite::params![old],
        )
    }

    /// The track O's id opens, when it is an alias.
    fn alias_of(&self, old: &str) -> Option<String> {
        self.acquire.db.db().maybe(
            "SELECT local_track_id FROM local_track_aliases WHERE alias = ?1",
            rusqlite::params![old],
        )
    }

    /// Whether O's field overrides follow its alias (1) or stay (0).
    fn overrides_follow(&self, old: &str) -> i64 {
        self.scalar(&format!(
            "SELECT moves_overrides FROM local_track_aliases WHERE alias = '{old}'"
        ))
    }

    fn held_reasons(&self, task_id: &str) -> Vec<String> {
        self.acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = ?1",
            rusqlite::params![task_id],
        )
    }

    /// Whether a file named `name` sits in the root's recycle bin.
    fn in_recycle_bin(&self, name: &str) -> bool {
        fn find(dir: &Path, name: &str) -> bool {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| {
                    let path = entry.path();
                    if path.is_dir() {
                        find(&path, name)
                    } else {
                        path.file_name().is_some_and(|file| file == name)
                    }
                })
        }
        find(&self.music.join(".recycle"), name)
    }
}

// A move that fails after the file landed keeps the pair: the alias stays,
// and the next drain moves what people made, the old row's overrides
// staying on it.
#[tokio::test]
async fn a_failed_continuation_keeps_its_pair_for_the_drain() {
    let v = VersionCase::new(16, 1, true, "02 Sour Times.flac").await;
    let rig = &v.rig;
    rig.sql(
        "CREATE TRIGGER no_move BEFORE UPDATE OF local_track_id ON library_play_history \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    );
    v.ask("t-version").await;
    rig.land(vec![v.sour("t-version")]).await;
    let (new, ..) = rig.row_at(&copy_rel(16, SOUR_TIMES));
    assert_eq!(rig.alias_of(&v.old), Some(new.clone()));
    assert_eq!(rig.overrides_follow(&v.old), 0);
    assert_eq!(
        rig.version_history(&v.old),
        (v.old.clone(), v.old.clone(), v.old.clone(), v.old.clone()),
        "the failed move left everything on O"
    );
    rig.sql("DROP TRIGGER no_move");
    let store = rig.library.identify_store.clone();
    tokio::task::spawn_blocking(move || store.sweep_artist_links())
        .await
        .expect("sweep ran")
        .expect("sweep");
    assert_eq!(
        rig.version_history(&v.old),
        (new.clone(), new.clone(), new.clone(), v.old.clone()),
        "the drain moved the history; the override stays on O"
    );
}

// A copy that leaves its folder while its landing is being written: the
// commit refuses, the files are put back, and the landing is planned again.
// The file never lands in the folder the copy left.
#[tokio::test]
async fn a_copy_gone_at_commit_is_planned_again() {
    let e = editions(30, &fixture_lengths());
    let rig = join_rig(vec![e.old.clone(), e.new.clone()]).await;
    rig.plant(&copy_rel(30, MYSTERONS), 0, &e.old);
    rig.scan().await;
    let track = rig.track_at(&copy_rel(30, MYSTERONS));
    let album = rig.album_of(&track);
    rig.set_edition(&album, &e.group, &e.new.id, "manual");
    rig.place(&track, &e.new, 0, "manual");
    rig.ask(
        "t-gone",
        &e.group,
        &e.new.title,
        "user",
        Some(&e.new.id),
        Some((&album, &e.new.id)),
        &[(2, 1)],
    )
    .await;
    rig.sql(&format!(
        "CREATE TRIGGER copy_gone AFTER INSERT ON library_publish_journal BEGIN \
         UPDATE local_tracks SET availability = 'missing', missing_at = 1 \
         WHERE local_album_id = '{album}'; END"
    ));
    rig.land(vec![rig.landed("t-gone", &e.new, 1, FIXTURES[1])])
        .await;
    assert!(
        !rig.music.join(copy_rel(30, SOUR_TIMES)).exists(),
        "nothing in the folder the copy left"
    );
    assert_eq!(
        files_under(&rig.music, "flac").len(),
        2,
        "the second plan filed the file by its tags"
    );
}

// A track that joins the copy on its own release, with no copy named by
// the request, while that copy's edition changes as the file is written:
// the commit refuses, the files are put back, and the landing is planned
// again. The file never joins the copy on an edition it was not matched to.
#[tokio::test]
async fn a_copy_that_changes_edition_at_commit_is_planned_again() {
    let e = editions(31, &fixture_lengths());
    let rig = join_rig(vec![e.old.clone(), e.new.clone(), e.new2.clone()]).await;
    rig.plant(&copy_rel(31, MYSTERONS), 0, &e.new);
    rig.scan().await;
    let track = rig.track_at(&copy_rel(31, MYSTERONS));
    let album = rig.album_of(&track);
    rig.set_edition(&album, &e.group, &e.new.id, "manual");
    rig.place(&track, &e.new, 0, "manual");
    rig.sql(&format!(
        "CREATE TRIGGER edition_moved AFTER INSERT ON library_publish_journal BEGIN \
         UPDATE local_album_external_identities SET release_mbid = '{}' \
         WHERE local_album_id = '{album}'; END",
        e.new2.id
    ));
    let song = e.new.tracks[1].recording_id.clone();
    assert_eq!(
        land_song(
            &rig,
            "t-moved",
            &e,
            (&e.new.id, &e.group),
            Some(&song),
            "user"
        )
        .await,
        imported()
    );
    assert!(
        !rig.music.join(copy_rel(31, SOUR_TIMES)).exists(),
        "nothing joins the copy on its new edition"
    );
    let (_, on, _, _, _) = rig.row_at(&copy_rel(4, SOUR_TIMES).replace("Dummy 4", "Dummy 31"));
    assert_ne!(on, album, "the second plan filed the file by its tags");
}

// "Replace tracks you have in another version": the edition's version of
// a track lands in the copy, on its edition track; the person's version
// goes to the recycle bin and its play, star and playlist entry follow the
// new file, while its field overrides stay on it. Rows: another recording
// than NEW's, the same recording (never kept as owned), and O at the
// edition's own path (the new file takes an id of its own, O's id opens it).
#[tokio::test]
async fn a_version_is_replaced_and_its_history_follows() {
    for (s, other_recording, o_name) in [
        (11u16, true, "02 Sour Times.flac"),
        (12, false, "02 Sour Times.flac"),
        (14, true, SOUR_TIMES),
    ] {
        let v = VersionCase::new(s, 1, other_recording, o_name).await;
        let rig = &v.rig;
        let before = rig.album_count();
        v.ask("t-version").await;
        rig.land(vec![v.sour("t-version")]).await;
        let (new, on, _, locked, availability) = rig.row_at(&copy_rel(s, SOUR_TIMES));
        assert_eq!(
            (on.as_str(), locked, availability.as_str()),
            (v.album.as_str(), 1, "indexed"),
            "{s}: the edition's version is in the copy"
        );
        assert_ne!(new, v.old, "{s}");
        assert_eq!(rig.identity(&new), Some(placed_on(&v.e.new, 1)), "{s}");
        if o_name != SOUR_TIMES {
            assert!(
                !rig.music.join(copy_rel(s, &v.o_name)).exists(),
                "{s}: O's file left its path"
            );
        }
        assert!(rig.in_recycle_bin(&v.o_name), "{s}: O's file is recycled");
        assert_eq!(rig.availability(&v.old), "missing", "{s}");
        assert_eq!(
            rig.version_history(&v.old),
            (new.clone(), new.clone(), new.clone(), v.old.clone()),
            "{s}: the history moves, the override stays on O"
        );
        assert_eq!(rig.alias_of(&v.old), Some(new.clone()), "{s}");
        assert_eq!(rig.overrides_follow(&v.old), 0, "{s}");
        assert!(rig.held_reasons("t-version").is_empty(), "{s}");
        assert_eq!(rig.album_count(), before, "{s}: no album rows change");
        let file = rig.music.join(copy_rel(s, SOUR_TIMES));
        let format = droppedneedle_library::tags::format_for_path(&file).expect("format");
        let (tag, _) =
            droppedneedle_library::tags::read::read_scan_metadata(track_file(&file), format)
                .expect("tags");
        assert_eq!(
            tag.title, "Sour Times",
            "{s}: not retagged with O's override"
        );
    }
}

// The edition's version came in worse than the person's: it is held, O is
// left exactly as it was, and the landing settles on our side, so no other
// source is asked and this one is not blamed. The second row first runs a
// better version's swap that stopped before O could leave, unwound by
// recovery: O is still in place and is the version that stays.
#[tokio::test]
async fn a_worse_version_is_held_and_yours_stays() {
    for (s, stopped_swap) in [(13u16, false), (19, true)] {
        let v = VersionCase::new(s, 0, false, "01 Mysterons.flac").await;
        let rig = &v.rig;
        let o_path = rig.music.join(copy_rel(s, &v.o_name));
        let o_bytes = std::fs::read(&o_path).expect("O's file");
        v.ask("t-version").await;
        if stopped_swap {
            rig.library.publishing.arm_publish_crash(Some(
                droppedneedle_library::publish::CrashPoint::AfterFirstFileStaged,
            ));
            let better = rig.landed("t-version", &v.e.new, 0, FIXTURES[0]);
            v.land_directly("t-version", better).await;
            rig.library.publishing.arm_publish_crash(None);
            rig.library
                .publishing
                .publish_tick()
                .expect("recovery runs");
            assert_eq!(
                std::fs::read(&o_path).expect("O's file"),
                o_bytes,
                "{s}: the stopped swap left O"
            );
            assert!(
                !rig.in_recycle_bin(&v.o_name),
                "{s}: nothing went to the bin"
            );
            assert_eq!(rig.availability(&v.old), "indexed", "{s}");
        }

        let landed = rig.landed("t-version", &v.e.new, 0, "mp3_full_01.mp3");
        let report = v.land_directly("t-version", landed).await;
        assert!(
            matches!(&report.result, LandingResult::Held { code, .. } if *code == Reason::VersionLowerQuality),
            "{s}: {:?}",
            report.result
        );
        assert!(report.local_only, "{s}: the source is not blamed");
        assert_eq!(std::fs::read(&o_path).expect("O's file"), o_bytes, "{s}");
        let (track, _, _, _, availability) = rig.row_at(&copy_rel(s, &v.o_name));
        assert_eq!(
            (track.as_str(), availability.as_str()),
            (v.old.as_str(), "indexed"),
            "{s}"
        );
        assert_eq!(rig.availability(&v.old), "indexed", "{s}");
        assert_eq!(rig.alias_of(&v.old), None, "{s}");
    }
}

// A version swap stopped part way and recovered as boot does: the new
// file is placed, the history is on it and O's file is in the recycle
// bin. The new file goes to a path of its own, stopped before the catalog
// commit, or to O's own path, stopped before O was set aside, so recovery
// sets O aside before it places the new file.
#[tokio::test]
async fn a_version_replacement_recovers_after_a_crash() {
    use droppedneedle_library::publish::CrashPoint;
    for (s, o_name, point) in [
        (15u16, "02 Sour Times.flac", CrashPoint::BeforeCatalogCommit),
        (18, SOUR_TIMES, CrashPoint::AfterStage),
    ] {
        let v = VersionCase::new(s, 1, true, o_name).await;
        let rig = &v.rig;
        v.ask("t-version").await;
        rig.library.publishing.arm_publish_crash(Some(point));
        v.land_directly("t-version", v.sour("t-version")).await;
        rig.library.publishing.arm_publish_crash(None);
        rig.library
            .publishing
            .publish_tick()
            .expect("recovery runs");
        let (new, on, _, _, availability) = rig.row_at(&copy_rel(s, SOUR_TIMES));
        assert_eq!(
            (on.as_str(), availability.as_str()),
            (v.album.as_str(), "indexed"),
            "{s}"
        );
        assert_ne!(new, v.old, "{s}");
        assert_eq!(rig.identity(&new), Some(placed_on(&v.e.new, 1)), "{s}");
        assert_eq!(
            rig.version_history(&v.old),
            (new.clone(), new.clone(), new.clone(), v.old.clone()),
            "{s}"
        );
        assert_eq!(rig.alias_of(&v.old), Some(new), "{s}");
        assert!(rig.in_recycle_bin(o_name), "{s}: O's file is recycled");
        assert_eq!(rig.availability(&v.old), "missing", "{s}");
    }
}

// A restart while the download runs: recovery reads the task's rows only,
// resumes polling the attempt it journaled, and the landing still joins
// the copy and replaces O from the plan on the row.
#[tokio::test]
async fn a_restart_mid_download_lands_from_the_task_row() {
    let v = VersionCase::new(20, 1, true, "02 Sour Times.flac").await;
    let rig = &v.rig;
    v.ask("t-version").await;
    let sour = v.sour("t-version");
    let handle = serde_json::to_string(&SourceHandle {
        filenames: vec![sour.to_string_lossy().into_owned()],
        job_name: "fixed-t-version-0".to_owned(),
        ..SourceHandle::new(SourceTag::Plugin("fixed".to_owned()))
    })
    .expect("handle");
    rig.acquire
        .journal
        .run("test.enqueued", move |store| {
            store.insert_attempt(
                "t-version-a0",
                "t-version",
                "plugin:fixed",
                0,
                "fixed-t-version-0",
                &handle,
                AttemptState::InUse,
                1.0,
            )?;
            store.transition_task("t-version", TaskStatus::Downloading, 1.0, None)
        })
        .await
        .expect("attempt journaled");

    let report = run_startup_recovery(&rig.acquire.journal)
        .await
        .expect("recovery runs");
    assert_eq!((report.resumed, report.restarted), (1, 0), "{report:?}");
    rig.land(vec![sour]).await;

    let (new, on, _, _, availability) = rig.row_at(&copy_rel(20, SOUR_TIMES));
    assert_eq!(
        (on.as_str(), availability.as_str()),
        (v.album.as_str(), "indexed"),
        "the download joined the copy"
    );
    assert_ne!(new, v.old);
    assert!(rig.in_recycle_bin(&v.o_name), "O's file is replaced");
    assert_eq!(rig.alias_of(&v.old), Some(new));
}

// The edition's version was asked for and the first source lacks it: it
// is still missing, so the next source is asked for it, even though the
// library holds the same recording in the person's version.
#[tokio::test]
async fn a_missing_version_is_asked_of_the_next_source() {
    let v = VersionCase::new(21, 1, false, "02 Sour Times.flac").await;
    let rig = &v.rig;
    v.ask("t-version").await;
    let mysterons = rig.landed("t-version", &v.e.new, 0, FIXTURES[0]);
    let report = v.land_directly("t-version", mysterons).await;
    assert_eq!(
        (report.result.clone(), report.local_only),
        (LandingResult::Imported { complete: false }, false),
        "{report:?}"
    );
    let sour =
        v.e.new
            .tracks
            .iter()
            .find(|track| track.title == TITLES[1])
            .expect("track on NEW");
    let missing: String = rig.scalar(
        "SELECT missing_positions FROM download_import_decisions \
             WHERE task_id = 't-version'",
    );
    assert_eq!(
        missing,
        format!("[[{},{}]]", sour.disc.max(1), sour.position)
    );
}

// Two tracks asked for, each brought by a different source: the second
// landing finds the first's track in the library, so the download is
// complete and the second source, which delivered, is not failed over.
#[tokio::test]
async fn asked_tracks_brought_by_two_sources_complete_the_download() {
    let e = editions(22, &fixture_lengths());
    let rig = join_rig(vec![e.new2.clone()]).await;
    let task_id = "t-two-sources";
    rig.ask(
        task_id,
        &e.group,
        &e.new2.title,
        "user",
        Some(&e.new2.id),
        None,
        &[],
    )
    .await;
    let plan: TaskPlan = serde_json::from_value(serde_json::json!({
        "release_mbid": e.new2.id,
        "album_wanted": [{"disc": 1, "track": 1}, {"disc": 1, "track": 2}],
    }))
    .expect("plan");
    rig.acquire
        .journal
        .run("test.plan", move |store| {
            store.set_task_plan(task_id, &plan, 1.0)
        })
        .await
        .expect("plan set");
    for (index, complete) in [(0, false), (1, true)] {
        let row = rig.task(task_id).await;
        let file = rig.landed(task_id, &e.new2, index, FIXTURES[index]);
        let landed = Landed {
            files: vec![Reported::path(file)],
            mounts: vec![rig.downloads.clone().into()],
        };
        let report = rig.acquire.landing.land(&row, None, landed, false).await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete },
            "{report:?}"
        );
    }
}

// An edition with a DVD-Video disc: its video tracks are never downloaded,
// so a landing that brings every audio track completes the album instead
// of leaving it short of the video tracks.
#[tokio::test]
async fn a_video_disc_never_makes_an_album_partial() {
    let mut e = editions(90, &fixture_lengths());
    e.new2.media.push(ReleaseMedium {
        position: 2,
        format: Some("DVD-Video".to_owned()),
        title: None,
        track_count: 1,
    });
    e.new2.tracks.push(ReleaseTrack {
        id: mb(90, 4, 3 * 16 + 9),
        recording_id: mb(90, 3, 9),
        title: "Glory Box (video)".to_owned(),
        disc: 2,
        position: 1,
        absolute_position: 3,
        length_ms: Some(240_000),
        ..ReleaseTrack::default()
    });
    let rig = join_rig(vec![e.new2.clone()]).await;
    let task_id = "t-video-disc";
    rig.ask(
        task_id,
        &e.group,
        &e.new2.title,
        "user",
        Some(&e.new2.id),
        None,
        &[],
    )
    .await;
    // Step 1: land 1 of 2 audio tracks and confirm failover asks only for the
    // remaining audio track, never the video disc track.
    let row = rig.task(task_id).await;
    let first = rig.landed(task_id, &e.new2, 0, FIXTURES[0]);
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                files: vec![Reported::path(first)],
                mounts: vec![rig.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report.result,
        LandingResult::Imported { complete: false },
        "{report:?}"
    );
    let missing: String = rig.scalar(
        "SELECT missing_positions FROM download_import_decisions \
             WHERE task_id = 't-video-disc'",
    );
    assert_eq!(missing, "[[1,2]]");

    // Step 2: land the 2nd audio track and confirm the task completes with
    // both audio tracks imported.
    let second = rig.landed(task_id, &e.new2, 1, FIXTURES[1]);
    rig.land(vec![second]).await;

    let task = rig.task(task_id).await;
    assert_eq!(
        task.status,
        TaskStatus::Completed,
        "{:?}",
        task.error_message
    );
    let imported: i64 = rig.scalar("SELECT COUNT(*) FROM local_tracks");
    assert_eq!(imported, 2);
}

// After the ask the copy moved to another edition, or the app stepped
// back from it: nothing is recycled and O keeps its file and history.
#[tokio::test]
async fn a_stale_version_plan_replaces_nothing() {
    for (s, takeover) in [(16u16, false), (17, true)] {
        let v = VersionCase::new(s, 1, true, "02 Sour Times.flac").await;
        let rig = &v.rig;
        v.ask("t-version").await;
        if takeover {
            rig.sql(&format!(
                "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
                 VALUES ('{}', 'files_changed', 1);",
                v.album
            ));
        } else {
            rig.set_edition(&v.album, &v.e.group, &v.e.new2.id, "manual");
        }
        rig.land(vec![v.sour("t-version")]).await;
        assert!(rig.music.join(copy_rel(s, &v.o_name)).exists(), "{s}");
        let (track, _, _, _, availability) = rig.row_at(&copy_rel(s, &v.o_name));
        assert_eq!(
            (track.as_str(), availability.as_str()),
            (v.old.as_str(), "indexed")
        );
        let o = v.old.clone();
        assert_eq!(
            rig.version_history(&v.old),
            (o.clone(), o.clone(), o.clone(), o),
            "{s}"
        );
        assert_eq!(rig.alias_of(&v.old), None);
    }
}

// The album target rewrite, which fills in an edition's tracklist before
// the search, keeps the copy a download was fetched for while the
// plan's release is the one being searched, and drops it otherwise.
#[tokio::test]
async fn the_album_target_keeps_the_planned_copy_only_for_its_release() {
    let lengths = fixture_lengths();
    let e = editions(1, &lengths);
    let rig = join_rig(vec![e.new.clone(), e.new2.clone()]).await;
    let sour = &e.new.tracks[1].id;
    rig.ask_replacing(
        "t-same",
        &e.group,
        &e.new.title,
        "user",
        Some(&e.new.id),
        Some(("al-1", &e.new.id)),
        &[(2, 1)],
        &[(sour, "tr-1")],
    )
    .await;
    let plan = rig.plan("t-same").await;
    assert_eq!(plan.expected_tracks.len(), 2, "the rewrite ran");
    assert_eq!(
        plan.planned_album,
        Some(PlannedAlbum {
            album_id: "al-1".to_owned(),
            release_mbid: e.new.id.clone(),
            replace: vec![ReplaceVersion {
                release_track_mbid: sour.clone(),
                local_track_id: "tr-1".to_owned(),
            }],
        })
    );

    // The task now searches another edition than the plan names.
    rig.ask_replacing(
        "t-other",
        &e.group,
        &e.new.title,
        "user",
        Some(&e.new.id),
        Some(("al-1", &e.new.id)),
        &[(2, 1)],
        &[(sour, "tr-1")],
    )
    .await;
    let details = droppedneedle_acquire::downloads::store::TaskDetails {
        release_mbid: Some(e.new2.id.clone()),
        ..Default::default()
    };
    let mut stale = rig.plan("t-other").await;
    stale.expected_tracks.clear();
    rig.acquire
        .journal
        .run("test.details", move |store| {
            store.set_task_details("t-other", &details, 2.0)?;
            store.set_task_plan("t-other", &stale, 2.0)
        })
        .await
        .expect("details");
    let row = rig.task("t-other").await;
    rig.targets.target(&row).await.expect("album target");
    let plan = rig.plan("t-other").await;
    assert_eq!(plan.release_mbid.as_deref(), Some(e.new2.id.as_str()));
    assert!(plan.planned_album.is_none(), "{plan:?}");
}

// A request that failed follows its automatic retry: the successor's
// landing imports the album, the request reads imported and linked to the
// successor, and it is announced once, however often it settles again.
#[tokio::test]
async fn a_failed_request_follows_its_retry_to_imported() {
    let LandingRig {
        db: _db,
        platform,
        library,
        downloads,
        ..
    } = LandingRig::new().await;
    let good = vec![
        land_file(
            &downloads.join("good"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        ),
        land_file(
            &downloads.join("good"),
            "02 - Sour Times.flac",
            "flac_full_02.flac",
            "Sour Times",
            2,
        ),
    ];
    let lengths: Vec<Option<u64>> = good.iter().map(|path| length_ms(path)).collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &lengths,
    )]));
    let (acquire, fixed) = acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );
    // The first attempt failed and its request says so.
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-first", GOOD_GROUP), 1.0)?;
            store.transition_task(
                "t-first",
                TaskStatus::Failed,
                1.0,
                Some(TaskOutcome::new(Reason::NoSource, "no peers")),
            )
        })
        .await
        .expect("task");
    acquire
        .db
        .write("test.request", |tx| {
            tx.execute(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, completed_at, status, user_id, download_task_id, \
                 request_kind) VALUES (?1, ?1, 'Portishead', 'Dummy', 1700000000000, \
                 1700000000000, 'failed', 'u-ada', 't-first', 'album')",
                [GOOD_GROUP],
            )?;
            Ok(())
        })
        .await
        .expect("request");
    let recorded = Arc::new(crate::common::bundles::FulfilledTicks::default());
    let journal = Arc::new(Journal::new(acquire.db.clone(), recorded.clone()));
    fixed.serve(&downloads, &good);
    let worker = worker_with(
        &platform,
        fixed.host.clone(),
        journal.clone(),
        &platform.settings,
        downloads.join("slskd"),
        Arc::new(droppedneedle_acquire::target::Targets::new(
            journal.clone(),
            Arc::new(FixedAlbums::default()),
            crate::common::bundles::closed_catalog(journal.db().db()).await,
        )),
        acquire.landing.clone(),
        Default::default(),
        droppedneedle_kernel::events::EventHub::new(),
    );
    worker.run_once(1).await;
    worker.run_once(2).await;
    worker.wait_for_landings().await;
    worker.run_once(3).await;
    worker.wait_for_landings().await;

    let rows: Vec<(String, String)> = acquire.db.db().rows(
        "SELECT id, status FROM download_tasks ORDER BY retry_count",
        [],
    );
    let (status, linked): (String, Option<String>) = acquire.db.db().row(
        "SELECT status, download_task_id FROM request_history WHERE musicbrainz_id_lower = ?1",
        rusqlite::params![GOOD_GROUP],
    );
    assert_eq!(rows.len(), 2, "one retry successor");
    assert_eq!(rows[1].1, "completed", "the successor imported");
    assert_eq!(
        linked.as_deref(),
        Some(rows[1].0.as_str()),
        "the request follows the retry"
    );
    assert_eq!(status, "imported", "the request reads imported");
    assert_eq!(recorded.keys(), [GOOD_GROUP], "announced once");

    // The status sweep finds nothing left to settle.
    let summary = droppedneedle_acquire::flows::loops::sync_tick(
        0,
        &droppedneedle_acquire::flows::loops::SyncDeps {
            ledger: acquire.flows.ledger.clone(),
            journal,
            library: acquire.flows.library.clone(),
            ticks: recorded.clone(),
        },
    )
    .await;
    assert_eq!((summary.settled, summary.imported), (0, 0));
    assert_eq!(recorded.keys().len(), 1, "nothing is announced twice");
}

const SINGLE_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000031";
const SINGLE_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000032";
/// The single's one track, as `release` numbers it.
const SINGLE_RECORDING: &str = "6d0b7a1e-0000-4000-8000-000000000038";
const DUMMY_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000041";
const DUMMY_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000051";
/// "Love Me" on the album, the fourth track as `release` numbers it.
const DUMMY_LOVE_ME: &str = "6d0b7a1e-0000-4000-8000-00000000004b";
const DUMMY_LOVE_ME_TRACK: &str = "6d0b7a1e-0000-4000-8000-00000000005b";
/// The album's first track, as `release` numbers it.
const DUMMY_MYSTERONS: &str = "6d0b7a1e-0000-4000-8000-000000000048";
const DUMMY_TITLES: [&str; 12] = [
    "Mysterons",
    "Sour Times",
    "Strangers",
    "Love Me",
    "Wandering Star",
    "It's a Fire",
    "Numb",
    "Roads",
    "Pedestal",
    "Biscuit",
    "Glory Box",
    "Hidden",
];

/// The single "Love Me" asked for as one track, with MusicBrainz knowing
/// the single and the album "Dummy" that also holds the song.
struct SingleRig {
    acquire: droppedneedle_acquire::AcquireSetup,
    music: PathBuf,
    downloads: PathBuf,
    _grounds: Grounds,
}

/// One landing for the single.
#[derive(Clone, Copy)]
struct SingleCase {
    /// The landed song's title tag.
    title: &'static str,
    /// Its album tag.
    album: &'static str,
    /// The person chose "Get it from the album".
    from_album: bool,
    /// The whole album landed, the song among its twelve files.
    whole_album: bool,
    /// The song carries the album's own MusicBrainz ids, as Picard tags it.
    album_ids: bool,
    /// With `album_ids`, its recording tag, when not "Love Me"'s.
    recording_tag: Option<&'static str>,
    /// With `album_ids`, its release track tag.
    release_track_tag: Option<&'static str>,
    /// A release group tag alone.
    group_tag: Option<&'static str>,
}

impl SingleCase {
    fn titled(title: &'static str, album: &'static str) -> Self {
        Self {
            title,
            album,
            from_album: false,
            whole_album: false,
            album_ids: false,
            recording_tag: None,
            release_track_tag: None,
            group_tag: None,
        }
    }
}

impl SingleRig {
    /// `single_off_ms` is how far the single's length is off the file's;
    /// AcoustID hears `heard` in every file when given.
    async fn new(single_off_ms: u64, heard: Option<&'static str>) -> Self {
        let mut builder = LandingRig::builder();
        if let Some(heard) = heard {
            builder = builder.fingerprints(Arc::new(HearsEverywhere(heard)));
        }
        let rig = builder.build().await;
        let length = length_ms(&fixture("flac_full_01.flac")).map(|ms| ms + single_off_ms);
        let mut single = release(SINGLE_RELEASE, SINGLE_GROUP, &["Love Me"], &[length]);
        single.title = "Love Me".to_owned();
        assert_eq!(single.tracks[0].recording_id, SINGLE_RECORDING);
        let album = release(DUMMY_RELEASE, DUMMY_GROUP, &DUMMY_TITLES, &[None; 12]);
        assert_eq!(album.tracks[3].recording_id, DUMMY_LOVE_ME);
        let acquire = rig.acquire_over(Arc::new(Releases(vec![single, album])));
        Self {
            acquire,
            music: rig.music,
            downloads: rig.downloads,
            _grounds: (rig.platform, rig.db),
        }
    }

    /// Land `case` for a new track task `task_id`; answers its decisions.
    async fn land(&self, task_id: &str, case: SingleCase) -> Vec<(String, Option<String>)> {
        let folder = self.downloads.join(task_id);
        let song = land_file(
            &folder,
            &format!("04 - {}.flac", case.title),
            "flac_full_01.flac",
            case.title,
            4,
        );
        let mut files = vec![song.clone()];
        if case.whole_album {
            for (index, title) in DUMMY_TITLES.iter().enumerate().filter(|(i, _)| *i != 3) {
                let name = format!("{:02} - {title}.flac", index + 1);
                files.push(land_file(
                    &folder,
                    &name,
                    "flac_full_01.flac",
                    title,
                    index as u32 + 1,
                ));
            }
        }
        let mut edits = vec![TagEdit::new(TagField::Album, vec![case.album.to_owned()])];
        if case.album_ids {
            for (field, id) in [
                (
                    TagField::MusicBrainzRecordingId,
                    case.recording_tag.unwrap_or(DUMMY_LOVE_ME),
                ),
                (TagField::MusicBrainzReleaseId, DUMMY_RELEASE),
                (TagField::MusicBrainzReleaseGroupId, DUMMY_GROUP),
            ] {
                edits.push(TagEdit::new(field, vec![id.to_owned()]));
            }
            if let Some(id) = case.release_track_tag {
                edits.push(TagEdit::new(
                    TagField::MusicBrainzReleaseTrackId,
                    vec![id.to_owned()],
                ));
            }
        }
        if let Some(id) = case.group_tag {
            edits.push(TagEdit::new(
                TagField::MusicBrainzReleaseGroupId,
                vec![id.to_owned()],
            ));
        }
        save_tags(&song, &edits).expect("tags save");
        let task = NewTask {
            album_title: "Love Me".to_owned(),
            ..new_task(task_id, SINGLE_GROUP)
        };
        let id = task_id.to_owned();
        self.acquire
            .journal
            .run("test.seed", move |store| {
                store.insert_track_task(&task, SINGLE_RECORDING, 1.0)?;
                store.set_task_plan(
                    &id,
                    &TaskPlan {
                        album_version: case.from_album,
                        ..TaskPlan::default()
                    },
                    1.0,
                )
            })
            .await
            .expect("task");
        let row = self
            .acquire
            .journal
            .read_task(task_id)
            .await
            .unwrap()
            .unwrap();
        let landed = Landed {
            mounts: vec![self.downloads.clone().into()],
            files: files.into_iter().map(Reported::path).collect(),
        };
        self.acquire.landing.land(&row, None, landed, false).await;
        decisions(&self.acquire, task_id)
    }

    fn held(&self, task_id: &str) -> Vec<(String, String)> {
        self.acquire.db.db().rows(
            "SELECT state, path FROM acquire_held_files WHERE source_task_id = ?1",
            rusqlite::params![task_id],
        )
    }
}

fn held_as(code: &str) -> Vec<(String, Option<String>)> {
    vec![("held".to_owned(), Some(code.to_owned()))]
}

fn imported() -> Vec<(String, Option<String>)> {
    vec![("imported".to_owned(), None)]
}

/// A single stops as "only the album version" only on proof that the file
/// is the album's copy (its album tag alone is not; a placeholder album tag
/// is none, an unknown album or another song is a weak match). "Get it from
/// the album" takes only the song, and an album copy carrying the album's
/// recording id imports as the single when AcoustID agrees.
#[tokio::test]
async fn a_single_lands_as_the_song_only_on_proof() {
    let picard = SingleCase {
        album_ids: true,
        ..SingleCase::titled("Love Me", "Dummy")
    };
    // Each rig: how far the single's length is off the file's (5 s means
    // its length cannot vouch for the file against what AcoustID heard),
    // what AcoustID hears, then its landings in order with their decisions.
    #[allow(clippy::type_complexity)]
    let rigs: Vec<(u64, Option<&'static str>, Vec<(&str, SingleCase, _)>)> = vec![
        (
            0,
            None,
            vec![
                (
                    "t-unknown",
                    SingleCase::titled("Love Me", "Unknown Album"),
                    imported(),
                ),
                (
                    "t-singles",
                    SingleCase::titled("Love Me", "Singles 2020"),
                    held_as("weak_match"),
                ),
                // A malformed group tag proves nothing.
                (
                    "t-malformed",
                    SingleCase {
                        group_tag: Some("not-a-release-group"),
                        ..SingleCase::titled("Love Me", "Singles 2020")
                    },
                    held_as("weak_match"),
                ),
                (
                    "t-love-me-do",
                    SingleCase::titled("Love Me Do", "Dummy"),
                    held_as("weak_match"),
                ),
                (
                    "t-dummy",
                    SingleCase::titled("Love Me", "Dummy"),
                    held_as("album_version_only"),
                ),
            ],
        ),
        // "Get it from the album" on a whole-album landing: only the song
        // imports, and the other eleven are neither imported nor held.
        (
            0,
            None,
            vec![(
                "t-whole",
                SingleCase {
                    from_album: true,
                    whole_album: true,
                    ..SingleCase::titled("Love Me", "Dummy")
                },
                imported(),
            )],
        ),
        // A Picard-tagged album copy is held, unless the person chose the
        // album: then it imports as the single.
        (
            5_000,
            Some(DUMMY_LOVE_ME),
            vec![
                ("t-picard", picard, held_as("tag_mismatch")),
                (
                    "t-chosen",
                    SingleCase {
                        from_album: true,
                        ..picard
                    },
                    imported(),
                ),
            ],
        ),
        // A recording of the album that is another song, under this song's
        // title tag, is not the album's copy of it, even when heard.
        (
            5_000,
            Some(DUMMY_MYSTERONS),
            vec![(
                "t-false-title",
                SingleCase {
                    from_album: true,
                    album_ids: true,
                    recording_tag: Some(DUMMY_MYSTERONS),
                    ..SingleCase::titled("Love Me", "Dummy")
                },
                held_as("tag_mismatch"),
            )],
        ),
        // A retired recording id is not on the album; the file's release
        // track still places it there.
        (
            5_000,
            Some(DUMMY_LOVE_ME),
            vec![(
                "t-retired",
                SingleCase {
                    from_album: true,
                    album_ids: true,
                    recording_tag: Some("6d0b7a1e-0000-4000-8000-0000000000ff"),
                    release_track_tag: Some(DUMMY_LOVE_ME_TRACK),
                    ..SingleCase::titled("Love Me", "Dummy")
                },
                imported(),
            )],
        ),
    ];
    for (off, heard, cases) in rigs {
        let rig = SingleRig::new(off, heard).await;
        for (task, case, expected) in cases {
            assert_eq!(rig.land(task, case).await, expected, "{task}");
            match task {
                "t-unknown" => {
                    assert_eq!(files_under(&rig.music, "flac").len(), 1, "{task}");
                }
                "t-whole" => {
                    assert_eq!(files_under(&rig.music, "flac").len(), 1, "{task}");
                    assert!(rig.held(task).is_empty(), "{task}");
                }
                "t-chosen" => {
                    let recording: String = rig.acquire.db.db().one(
                        "SELECT i.recording_mbid FROM local_track_external_identities i \
                         JOIN local_tracks t ON t.id = i.local_track_id \
                         WHERE t.availability = 'indexed'",
                        [],
                    );
                    assert_eq!(
                        recording, SINGLE_RECORDING,
                        "{task}: imported as the single"
                    );
                }
                _ => {}
            }
        }
    }

    // The request's button reads the held file even when the landing's
    // decision was never recorded.
    let rig = SingleRig::new(0, None).await;
    rig.land("t-dummy", SingleCase::titled("Love Me", "Dummy"))
        .await;
    rig.acquire
        .db
        .db()
        .run_sql("DELETE FROM download_import_decisions WHERE task_id = 't-dummy'")
        .expect("decision removed");
    assert!(
        rig.acquire
            .journal
            .read_album_version_only("t-dummy")
            .await
            .expect("read"),
        "the held file answers without its decision"
    );
}

/// Once the song came in from its album, the copies held as "only the
/// album version" are discarded, but never one in an entry a person is
/// acting on.
#[tokio::test]
async fn a_claimed_album_version_hold_is_left_alone() {
    let rig = SingleRig::new(0, None).await;
    assert_eq!(
        rig.land("t-first", SingleCase::titled("Love Me", "Dummy"))
            .await,
        held_as("album_version_only")
    );
    rig.acquire
        .db
        .db()
        .run_sql(
            "UPDATE acquire_held_entries SET state = 'placing' WHERE id IN \
             (SELECT entry_id FROM acquire_held_files WHERE source_task_id = 't-first')",
        )
        .expect("claimed");
    let chosen = SingleCase {
        from_album: true,
        ..SingleCase::titled("Love Me", "Dummy")
    };
    assert_eq!(rig.land("t-second", chosen).await, imported());
    let held = rig.held("t-first");
    let held_dir = &rig.acquire.held.folders().held;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].0, "held");
    assert!(held_dir.join(&held[0].1).is_file(), "the copy stays");
}

/// A single requested by a person, which Soulseek offers only inside its
/// album's folder: the first landing holds it as "only the album version"
/// and the task stops there, with no other source tried. "Get it from the
/// album" then fetches the same track, and it imports as the requested
/// song. Runs the request service, the slskd source against the loopback
/// mock, the worker and the landing.
#[tokio::test]
async fn a_single_found_only_on_its_album_is_held_then_taken_from_the_album() {
    use droppedneedle_acquire::requests::models::{HistoryQuery, TrackAsk, TrackIntake};
    use droppedneedle_acquire::requests::service::RequestsService;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack, ReleaseCandidate};
    use droppedneedle_testkit::slskd::MockSlskd;

    const SINGLE_GROUP: &str = "6d0b7a1e-0000-4000-8000-000000000021";
    const SINGLE_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000022";
    // The single's one track, as `release` numbers it.
    const RECORDING: &str = "6d0b7a1e-0000-4000-8000-000000000028";
    const REMOTE: &str = "@@music\\Portishead\\Dummy\\04 - Glory Box.flac";

    let LandingRig {
        db: _db,
        dir,
        platform,
        library,
        music,
        ..
    } = LandingRig::builder().user_role("trusted").build().await;

    // The album's track, as the peer's folder holds it.
    let downloads = dir.join("slskd");
    let place = || {
        land_file(
            &downloads.join("Dummy"),
            "04 - Glory Box.flac",
            "flac_full_01.flac",
            "Glory Box",
            4,
        )
    };
    let landed = place();
    let size = std::fs::metadata(&landed).expect("file").len();
    let length = length_ms(&landed);
    let seconds = length.map(|ms| ms as f64 / 1000.0);

    let mut single = release(SINGLE_RELEASE, SINGLE_GROUP, &["Glory Box"], &[length]);
    single.title = "Glory Box".to_owned();
    assert_eq!(single.tracks[0].recording_id, RECORDING);
    // MusicBrainz lists the song on the album too, which shows the peers'
    // file is the album's copy.
    let album = release(DUMMY_RELEASE, DUMMY_GROUP, &DUMMY_TITLES, &[None; 12]);
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![single, album]));
    let acquire = acquire_over(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
    );

    let mut albums = FixedAlbums::default();
    albums.recordings.insert(
        RECORDING.to_owned(),
        vec![ReleaseCandidate {
            id: SINGLE_RELEASE.to_owned(),
            status: Some("Official".to_owned()),
            date: Some("1995-02-27".to_owned()),
            release_group_mbid: SINGLE_GROUP.to_owned(),
            primary_type: Some("Single".to_owned()),
            secondary_types: Vec::new(),
        }],
    );
    albums.releases.insert(
        SINGLE_RELEASE.to_owned(),
        AlbumRelease {
            id: SINGLE_RELEASE.to_owned(),
            title: "Glory Box".to_owned(),
            release_group_mbid: SINGLE_GROUP.to_owned(),
            artist: "Portishead".to_owned(),
            various_artists: false,
            year: Some(1995),
            barcode: None,
            tracks: vec![AlbumTrack {
                disc: 1,
                position: 1,
                title: "Glory Box".to_owned(),
                duration_seconds: seconds,
                recording_mbid: RECORDING.to_owned(),
                release_track_mbid: RECORDING.to_owned(),
                isrcs: Vec::new(),
            }],
        },
    );

    let mock = MockSlskd::start().await.expect("mock starts");
    // Three peers, each with the album's folder.
    let peer = |username: &str| {
        serde_json::json!({
            "username": username, "hasFreeUploadSlot": true, "uploadSpeed": 1_000_000,
            "queueLength": 0, "fileCount": 1, "lockedFileCount": 0, "lockedFiles": [],
            "token": 1,
            "files": [{"filename": REMOTE, "size": size, "extension": "flac",
                       "bitDepth": 16, "sampleRate": 44100, "length": seconds}],
        })
    };
    mock.script_responses(vec![peer("collector"), peer("second"), peer("third")]);
    save_slskd(&platform.settings, &mock.base_url());
    let targets = Arc::new(Targets::new(
        acquire.journal.clone(),
        Arc::new(albums),
        crate::common::bundles::closed_catalog(acquire.journal.db().db()).await,
    ));
    let worker = worker_with(
        &platform,
        crate::common::bundles::idle_host(&platform, library.core.clone()),
        acquire.journal.clone(),
        &platform.settings,
        downloads.clone(),
        targets,
        acquire.landing.clone(),
        Default::default(),
        droppedneedle_kernel::events::EventHub::new(),
    );
    let settle = |task_id: String| {
        let worker = worker.clone();
        let journal = acquire.journal.clone();
        async move {
            for pass in 1..12 {
                worker.run_once(pass).await;
                worker.wait_for_landings().await;
                let task = journal.read_task(&task_id).await.unwrap().unwrap();
                if task.status.is_terminal() {
                    return task;
                }
            }
            panic!("task {task_id} never settled");
        }
    };

    let ada = test_principal("u-ada", Role::Trusted, "s-ada", SessionKind::Standard);
    let requests = RequestsService::new(&acquire.requests);
    let intake: TrackIntake = serde_json::from_value(serde_json::json!({
        "recording_mbid": RECORDING,
        "artist_name": "Portishead",
        "track_title": "Glory Box",
        "release_group_mbid": SINGLE_GROUP,
    }))
    .expect("intake");
    let asked = requests
        .request_track(&ada, &intake, TrackAsk::Listener)
        .await
        .expect("asked");
    let first = asked.task_id.expect("dispatched");

    // Held after one landing, with the reason, and no other source tried.
    let task = settle(first.clone()).await;
    let attempts: i64 = acquire.db.db().one(
        "SELECT COUNT(*) FROM download_attempts WHERE task_id = ?1",
        rusqlite::params![&first],
    );
    assert_eq!(attempts, 1, "no other source was tried");
    assert_eq!(task.status, TaskStatus::Failed);
    assert_eq!(
        task.error_message.as_deref(),
        Some("Held for review: Only the album version was found.")
    );
    assert_eq!(
        decisions(&acquire, &first),
        vec![("held".to_owned(), Some("album_version_only".to_owned()))]
    );
    assert!(files_under(&music, "flac").is_empty(), "nothing imported");
    let history = requests
        .history(
            &ada,
            &serde_json::from_value::<HistoryQuery>(serde_json::json!({"kind": "track"}))
                .expect("query"),
        )
        .await
        .expect("history");
    assert_eq!(history.items.len(), 1);
    assert_eq!(
        history.items[0].status,
        droppedneedle_acquire::requests::ledger::RequestStatus::Failed
    );
    assert_eq!(history.items[0].album_version_only, Some(true));

    // Let the held task's pending slskd file cleanup settle before placing the
    // file for the follow-up download so cleanup cannot race with its landing.
    worker.run_once(1).await;

    // "Get it from the album": the same track, now imported as the song.
    if !downloads.join("Dummy/04 - Glory Box.flac").is_file() {
        place();
    }
    let taken = requests
        .take_album_version(&ada, RECORDING)
        .await
        .expect("taken");
    assert!(taken.applied(), "{taken:?}");
    let request_key = format!("track:{RECORDING}");
    let second: String = acquire.db.db().one(
        "SELECT download_task_id FROM request_history WHERE musicbrainz_id_lower = ?1",
        rusqlite::params![&request_key],
    );
    assert_ne!(second, first);
    let task = settle(second).await;
    assert_eq!(
        task.status,
        TaskStatus::Completed,
        "{:?}",
        task.error_message
    );
    assert_eq!(files_under(&music, "flac").len(), 1);
    let recording: String = acquire.db.db().one(
        "SELECT i.recording_mbid FROM local_track_external_identities i \
         JOIN local_tracks t ON t.id = i.local_track_id WHERE t.availability = 'indexed'",
        [],
    );
    assert_eq!(recording, RECORDING, "imported as the requested song");
    let held: Vec<(String, String)> = acquire.db.db().rows(
        "SELECT state, path FROM acquire_held_files WHERE source_task_id = ?1",
        rusqlite::params![&first],
    );
    assert!(!held.is_empty(), "the first download held its file");
    let held_dir = &acquire.held.folders().held;
    assert!(
        held.iter()
            .all(|(state, path)| state == "discarded" && !held_dir.join(path).exists()),
        "the album version hold is resolved: {held:?}"
    );
    let status: String = acquire.db.db().one(
        "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
        rusqlite::params![&request_key],
    );
    assert_eq!(status, "imported");
}

/// Swaps a download's job folder for a link to a folder outside the
/// downloads folder holding a file of the same name, once, as a machine
/// that can write the client's folder could after the landing's check.
#[derive(Clone)]
struct Swap {
    job: PathBuf,
    stash: PathBuf,
    outside: PathBuf,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Swap {
    fn run(&self) {
        if self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        std::fs::rename(&self.job, &self.stash).expect("job folder moved away");
        std::os::unix::fs::symlink(&self.outside, &self.job).expect("link swapped in");
    }
}

/// MusicBrainz that swaps the folder at its first question, which the
/// landing asks after its check and before it copies anything.
struct SwapOnMatch {
    inner: Releases,
    swap: Swap,
}

impl ReleaseSource for SwapOnMatch {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.swap.run();
        self.inner.search(title, artist)
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.swap.run();
        self.inner.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.inner.canonical_recording(mbid)
    }
}

/// When the job folder is swapped for a link.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SwapAt {
    /// After the check, before the copy into staging or the held folder.
    Match,
    /// After the import, before its sources are removed.
    Import,
}

/// Land one file from `downloads/job` for a fresh task, with the job
/// folder swapped at `at`. With `other_artist` the file is held.
/// Answers the bundle, the music folder, the file outside the downloads
/// folder and what it runs on.
async fn land_swapped(
    at: SwapAt,
    other_artist: bool,
) -> (
    droppedneedle_acquire::AcquireSetup,
    PathBuf,
    PathBuf,
    Grounds,
) {
    let LandingRig {
        db,
        dir,
        platform,
        library,
        music,
        downloads,
        ..
    } = LandingRig::new().await;
    let job = downloads.join("job");
    let name = "01 - Mysterons.flac";
    let file = land_file(&job, name, "flac_full_01.flac", "Mysterons", 1);
    let outside = dir.join("outside");
    let secret = land_file(&outside, name, "flac_full_01.flac", "Mysterons", 1);
    let mut length = length_ms(&file);
    if other_artist {
        let other = TagEdit::new(TagField::Artist, vec!["Dan Romer".to_owned()]);
        save_tags(&file, &[other]).expect("artist saves");
        length = length.map(|ms| ms + 25_000);
    }
    let swap = Swap {
        job,
        stash: dir.join("stash"),
        outside,
        done: Default::default(),
    };
    let releases = Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length],
    )]);
    let source: Arc<dyn ReleaseSource> = match at {
        SwapAt::Match => Arc::new(SwapOnMatch {
            inner: releases,
            swap: swap.clone(),
        }),
        SwapAt::Import => Arc::new(releases),
    };
    let port: Arc<dyn LandingLibrary> = Arc::new(Shaky {
        inner: Arc::new(LibraryLanding::new(&library, every_priority(source))),
        changes: 0.into(),
        occupied: 0.into(),
        after_import: (at == SwapAt::Import).then_some(swap),
        edition_busy: false,
        busy_once: Default::default(),
    });
    let (acquire, fixed) = acquire_serving(&platform, &library, port);
    acquire
        .journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-swap", GOOD_GROUP), 1.0)
        })
        .await
        .expect("task");
    fixed.serve(&downloads, &[file]);
    let worker = acquire.worker.clone();
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    (acquire, music, secret, (platform, db))
}

// A machine that runs the download client can swap a folder in the
// downloads folder for a link after the landing checked it. The copy into
// the library, the held copy and the removal of imported sources never
// follow it to a file outside.
#[tokio::test]
async fn a_link_swapped_in_after_the_check_is_never_followed() {
    let (_acquire, music, secret, _platform) = land_swapped(SwapAt::Match, false).await;
    assert!(
        files_under(&music, "flac").is_empty(),
        "nothing outside the downloads folder is imported"
    );
    assert!(secret.is_file());

    let (acquire, _music, secret, _platform) = land_swapped(SwapAt::Match, true).await;
    assert!(
        files_under(&acquire.held.folders().held, "flac").is_empty(),
        "nothing outside the downloads folder is held"
    );
    assert!(secret.is_file());

    let (_acquire, music, secret, _platform) = land_swapped(SwapAt::Import, false).await;
    assert_eq!(
        files_under(&music, "flac").len(),
        1,
        "imported before the swap"
    );
    assert!(
        secret.is_file(),
        "removing the imported source leaves the file outside alone"
    );
}

/// MusicBrainz for the intake table: every search returns every release,
/// and a release group lists its releases.
struct GroupListing(Vec<Release>);

impl ReleaseSource for GroupListing {
    fn search<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        let hits = self
            .0
            .iter()
            .map(|release| ReleaseHit {
                id: release.id.clone(),
                release_group_id: release.release_group_id.clone(),
                score: 100,
                track_count: Some(release.tracks.len() as u32),
                title: release.title.clone(),
            })
            .collect();
        Box::pin(async move { Ok(hits) })
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        let found = self
            .0
            .iter()
            .find(|release| release.answers_to(mbid))
            .cloned();
        Box::pin(async move { Ok(found) })
    }

    fn canonical_recording<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async { Ok(None) })
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a EditionQuery,
    ) -> BoxFuture<'a, Result<EditionPage, SourceError>> {
        let items: Vec<Edition> = self
            .0
            .iter()
            .filter(|release| {
                query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| group.eq_ignore_ascii_case(&release.release_group_id))
            })
            .map(|release| Edition {
                release_mbid: release.id.clone(),
                release_group_mbid: release.release_group_id.clone(),
                title: release.title.clone(),
                disc_count: release.media.len() as u32,
                track_count: release.tracks.len() as u32,
                score: 100,
                ..Edition::default()
            })
            .collect();
        let total = items.len() as u64;
        Box::pin(async move {
            Ok(EditionPage {
                items,
                total,
                offset: 0,
            })
        })
    }
}

/// AcoustID hearing one recording in every file, or nothing at all.
struct Hears(Option<String>);

impl FingerprintSource for Hears {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            Ok(match &self.0 {
                Some(recording) => files
                    .iter()
                    .map(|(id, _)| (id.clone(), vec![recording.clone()]))
                    .collect(),
                None => HashMap::new(),
            })
        })
    }

    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async move {
            Ok(match &self.0 {
                Some(recording) => {
                    let evidence = AcoustIdEvidence {
                        recording_id: recording.clone(),
                        title: Some("Heard Song".to_owned()),
                        artist: Some("Heard Artist".to_owned()),
                        score: 0.91,
                    };
                    files
                        .iter()
                        .map(|(id, _)| {
                            (
                                id.clone(),
                                HeardAudio {
                                    recording_ids: vec![recording.clone()],
                                    top_evidence: Some(evidence.clone()),
                                },
                            )
                        })
                        .collect()
                }
                None => HashMap::new(),
            })
        })
    }
}

/// The real library port, whose first `changes` imports find the library
/// changed under them (a destination taken between the plan and the
/// publish), and which runs `after_import` once an import is done. With
/// `edition_busy`, the album's chosen edition does not read. With
/// `busy_once`, the first import runs while that database's only reader
/// is held, so its reads answer busy.
struct Shaky {
    inner: Arc<dyn LandingLibrary>,
    changes: std::sync::atomic::AtomicUsize,
    occupied: std::sync::atomic::AtomicUsize,
    after_import: Option<Swap>,
    edition_busy: bool,
    busy_once: std::sync::Mutex<Option<droppedneedle_kernel::db::Db>>,
}

impl LandingLibrary for Shaky {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.inner.search(title, artist, priority)
    }

    fn release<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.inner.release(mbid, priority)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.inner.canonical_recording(mbid, priority)
    }

    fn chosen_edition<'a>(
        &'a self,
        group: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
        if self.edition_busy {
            return Box::pin(async {
                Err(DbError::Busy {
                    operation: "acquire.edition.chosen".to_owned(),
                })
            });
        }
        self.inner.chosen_edition(group)
    }

    fn owned<'a>(&'a self, group: &'a str, album: Option<&'a str>) -> BoxFuture<'a, OwnedTracks> {
        self.inner.owned(group, album)
    }

    fn held_tier<'a>(
        &'a self,
        group: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, Option<String>> {
        self.inner.held_tier(group, album)
    }

    fn owned_copies<'a>(
        &'a self,
        group: &'a str,
        album: Option<&'a str>,
        release: &'a str,
        release_track: &'a str,
        recording: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
        self.inner
            .owned_copies(group, album, release, release_track, recording)
    }

    fn version_row<'a>(
        &'a self,
        track_id: &'a str,
        planned: &'a PlannedAlbum,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>> {
        self.inner.version_row(track_id, planned, release)
    }

    fn fingerprints(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles> {
        self.inner.fingerprints(files, priority)
    }

    fn fingerprints_detailed(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFilesDetailed> {
        self.inner.fingerprints_detailed(files, priority)
    }

    fn acoustid_configured(&self) -> bool {
        self.inner.acoustid_configured()
    }

    fn group_releases<'a>(
        &'a self,
        group: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.inner.group_releases(group, priority)
    }

    fn fingerprint_releases(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles> {
        self.inner.fingerprint_releases(files, priority)
    }

    fn library_dirs(&self) -> Vec<PathBuf> {
        self.inner.library_dirs()
    }

    fn placed_sources<'a>(
        &'a self,
        staging: &'a str,
    ) -> BoxFuture<
        'a,
        Result<
            Option<std::collections::HashSet<String>>,
            droppedneedle_acquire::landing::ports::JournalReadError,
        >,
    > {
        self.inner.placed_sources(staging)
    }

    fn import(
        &self,
        request: ImportRequest,
    ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
        use std::sync::atomic::Ordering;
        let changed = self
            .changes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if changed {
            return Box::pin(async {
                Err(ImportFailure::LibraryChanged(
                    "the library changed while this file went in".to_owned(),
                ))
            });
        }
        let occupied = self
            .occupied
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if occupied {
            return Box::pin(async {
                Err(ImportFailure::Occupied(
                    "a file appeared where this one goes".to_owned(),
                ))
            });
        }
        let busy = self.busy_once.lock().expect("busy flag").take();
        if let Some(db) = busy {
            return Box::pin(async move {
                let (entered, inside) = std::sync::mpsc::channel();
                let (let_go, release) = std::sync::mpsc::channel::<()>();
                let held = std::thread::spawn(move || {
                    db.read_blocking("test.held", |_| {
                        entered.send(()).expect("test waits");
                        release.recv().expect("test lets go");
                        Ok::<_, DbError>(())
                    })
                });
                inside.recv().expect("reader held");
                let answer = self.inner.import(request).await;
                let_go.send(()).expect("reader waits");
                held.join().expect("reader joins").expect("held read");
                answer
            });
        }
        let Some(swap) = self.after_import.clone() else {
            return self.inner.import(request);
        };
        Box::pin(async move {
            let receipt = self.inner.import(request).await;
            swap.run();
            receipt
        })
    }

    fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        self.inner.publish_settled(task_id)
    }
}

/// What the library holds of the album before a row's file comes in.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Have {
    Nothing,
    /// A copy on NEW holding "Mysterons" from this fixture, and "Sour
    /// Times".
    Copy(&'static str),
    /// A copy on NEW holding only "Sour Times"; the download was fetched
    /// for it ("Get missing tracks" for "Mysterons").
    Planned,
    /// A copy holding "Mysterons" in another version, on no track of NEW;
    /// the download replaces it.
    Version,
    /// An album with no match whose "Mysterons" from this fixture names
    /// the group and whose "Sour Times" names another: it owns nothing.
    Mixed(&'static str),
}

/// One row: the plan (what the library has, the file, its origin, what
/// AcoustID hears, the destination, the library changing) and the gate.
#[derive(Debug, Clone, Copy)]
struct Row {
    have: Have,
    /// The fixture the incoming "Mysterons" is made from.
    file: &'static str,
    upgrade: bool,
    /// `Some(true)`: AcoustID hears the track's recording; `Some(false)`:
    /// another one; `None`: no answer.
    heard: Option<bool>,
    /// AcoustID cannot be reached.
    down: bool,
    /// The release's track lengths agree with the file's, so a length
    /// vouches for it whatever AcoustID hears.
    length_agrees: bool,
    /// A file the catalog does not know already sits where it goes.
    taken: bool,
    /// Imports that find the library changed under them.
    changes: usize,
    /// Imports that fail with a persistent destination collision.
    occupied: usize,
    gate: Gate,
    /// The hold a person imports it from, under `PersonChoseFile`.
    held_for: Reason,
    /// The copy's match is a best guess, which tagging would not touch.
    flagged: bool,
    expect: Seen,
}

/// What became of the incoming file, as every door shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    /// In the library; `joined` when it went into the existing copy.
    Imported {
        joined: bool,
    },
    AlreadyOwned,
    Held(Reason),
    Deferred(Reason),
}

/// The ways a batch reaches `place`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Door {
    Place,
    Landing,
    DropMatch,
    HeldImport,
    /// Re-check on a file held because AcoustID heard another recording.
    HeldRecheck,
}

/// The scenario every row runs in.
const INTAKE: u16 = 40;

/// One row's world: the rig, the scenario's editions, the copy's album and
/// the track a download may replace.
struct IntakeCase {
    rig: JoinRig,
    e: Editions,
    copy: Option<String>,
    old: Option<String>,
}

impl IntakeCase {
    async fn new(row: &Row) -> Self {
        let s = INTAKE;
        let mut lengths = fixture_lengths();
        if row.heard == Some(false) && !row.length_agrees {
            // A length that does not vouch for the track either.
            lengths = lengths.iter().map(|ms| ms.map(|ms| ms + 5_000)).collect();
        }
        let e = editions(s, &lengths);
        let recording = e.new.tracks[0].recording_id.clone();
        let fingerprints: Arc<dyn FingerprintSource> = if row.down {
            Outage::new(AcoustIdUnavailable::Unreachable)
        } else {
            Arc::new(Hears(
                row.heard
                    .map(|right| if right { recording } else { mb(s, 3, 9) }),
            ))
        };
        let rig = LandingRig::builder()
            .fingerprints(fingerprints)
            .build()
            .await;
        let releases = if row.have == Have::Version {
            vec![e.old.clone(), e.new.clone()]
        } else {
            vec![e.new.clone()]
        };
        let port: Arc<dyn LandingLibrary> = Arc::new(Shaky {
            inner: Arc::new(LibraryLanding::new(
                &rig.library,
                every_priority(Arc::new(GroupListing(releases.clone()))),
            )),
            changes: row.changes.into(),
            occupied: row.occupied.into(),
            after_import: None,
            edition_busy: false,
            busy_once: Default::default(),
        });
        let (acquire, fixed) = acquire_serving(&rig.platform, &rig.library, port);
        let targets = Arc::new(droppedneedle_acquire::target::Targets::new(
            acquire.journal.clone(),
            Arc::new(Lookup(releases)),
            crate::common::bundles::closed_catalog(acquire.journal.db().db()).await,
        ));
        let rig = JoinRig {
            acquire,
            fixed,
            library: rig.library,
            targets,
            music: rig.music,
            downloads: rig.downloads,
            listed: Arc::default(),
            _grounds: (rig.platform, rig.db),
        };
        let sour = copy_rel(s, SOUR_TIMES);
        let source = if row.flagged { "automatic" } else { "manual" };
        let (copy, old) = match row.have {
            Have::Nothing => (None, None),
            Have::Copy(fixture) => {
                let mysterons = copy_rel(s, &format!("0101 Mysterons.{}", ext(fixture)));
                rig.plant_from(&mysterons, fixture, 0, &e.new);
                rig.plant(&sour, 1, &e.new);
                rig.scan().await;
                let old = rig.track_at(&mysterons);
                let album = rig.album_of(&old);
                rig.set_edition(&album, &e.group, &e.new.id, source);
                rig.place(&old, &e.new, 0, source);
                rig.place(&rig.track_at(&sour), &e.new, 1, source);
                (Some(album), Some(old))
            }
            Have::Mixed(fixture) => {
                let mysterons = copy_rel(s, &format!("0101 Mysterons.{}", ext(fixture)));
                rig.plant_from(&mysterons, fixture, 0, &e.new);
                rig.plant(&sour, 1, &e.new);
                rig.scan().await;
                let old = rig.track_at(&mysterons);
                let album = rig.album_of(&old);
                rig.sql(&format!(
                    "DELETE FROM local_album_external_identities WHERE local_album_id = '{album}'; \
                     DELETE FROM library_album_match_state WHERE local_album_id = '{album}'; \
                     UPDATE local_tracks SET embedded_release_group_mbid = '{}' \
                     WHERE id = '{}';",
                    e.other.release_group_id,
                    rig.track_at(&sour)
                ));
                (Some(album), Some(old))
            }
            Have::Planned => {
                rig.plant(&sour, 1, &e.new);
                rig.scan().await;
                let kept = rig.track_at(&sour);
                let album = rig.album_of(&kept);
                rig.set_edition(&album, &e.group, &e.new.id, "manual");
                rig.place(&kept, &e.new, 1, "manual");
                (Some(album), None)
            }
            Have::Version => {
                let o = copy_rel(s, "01 Mysterons.flac");
                rig.plant(&sour, 1, &e.old);
                rig.plant(&o, 0, &e.old);
                rig.scan().await;
                let old = rig.track_at(&o);
                let album = rig.album_of(&old);
                rig.set_edition(&album, &e.group, &e.new.id, source);
                rig.place(&rig.track_at(&sour), &e.new, 1, source);
                rig.listen(&old);
                (Some(album), Some(old))
            }
        };
        if row.flagged
            && let Some(album) = &copy
        {
            rig.sql(&format!(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES ('{album}', 'unconfirmed', 'WEAK_MATCH', \
                 '[]', 1);"
            ));
        }
        if row.taken {
            let taken = rig
                .music
                .join(format!("Portishead/Dummy {s}/0101 Mysterons.flac"));
            std::fs::create_dir_all(taken.parent().expect("folder")).expect("folder");
            std::fs::copy(fixture("flac_full_02.flac"), &taken).expect("stray file");
        }
        Self { rig, e, copy, old }
    }

    /// The copy the download was fetched for, with the version it
    /// replaces.
    fn join(&self, row: &Row) -> Option<PlannedAlbum> {
        let copy = self.copy.clone()?;
        if !matches!(row.have, Have::Planned | Have::Version) {
            return None;
        }
        Some(PlannedAlbum {
            album_id: copy,
            release_mbid: self.e.new.id.clone(),
            replace: self
                .old
                .iter()
                .filter(|_| row.have == Have::Version)
                .map(|old| ReplaceVersion {
                    release_track_mbid: self.e.new.tracks[0].id.clone(),
                    local_track_id: old.clone(),
                })
                .collect(),
        })
    }

    /// The task the file was downloaded for, with its plan.
    async fn ask(&self, row: &Row) {
        let origin = if row.upgrade { "upgrade" } else { "user" };
        let e = &self.e;
        match self.join(row) {
            Some(join) => {
                let replace: Vec<(&str, &str)> = join
                    .replace
                    .iter()
                    .map(|version| {
                        (
                            version.release_track_mbid.as_str(),
                            version.local_track_id.as_str(),
                        )
                    })
                    .collect();
                self.rig
                    .ask_replacing(
                        "t-intake",
                        &e.group,
                        &e.new.title,
                        origin,
                        Some(&e.new.id),
                        Some((&join.album_id, &e.new.id)),
                        &[(1, 1)],
                        &replace,
                    )
                    .await;
            }
            None => {
                self.rig
                    .ask("t-intake", &e.group, &e.new.title, origin, None, None, &[])
                    .await;
            }
        }
    }

    /// Indexed "Mysterons" tracks: id and album.
    fn mysterons(&self) -> Vec<(String, String)> {
        self.rig.acquire.db.db().rows(
            "SELECT id, local_album_id FROM local_tracks WHERE availability = 'indexed' \
             AND title = 'Mysterons'",
            [],
        )
    }

    /// Whether an old "Mysterons" went to the recycle bin.
    fn old_recycled(&self) -> bool {
        let bin = self.rig.music.join(".recycle");
        files_under(&bin, "flac")
            .into_iter()
            .chain(files_under(&bin, "mp3"))
            .any(|path| path.to_string_lossy().contains("Mysterons"))
    }

    fn held_evidence(&self) -> (Option<String>, Option<String>, Option<f64>) {
        self.rig.acquire.db.db().row(
            "SELECT evidence_title, evidence_artist, evidence_score \
             FROM acquire_held_files WHERE state = 'held' ORDER BY id DESC LIMIT 1",
            [],
        )
    }

    /// Run `row` through `door` and say what became of the file.
    async fn run(&self, row: &Row, door: Door) -> Seen {
        let before = self.mysterons();
        let file = self.rig.landed("t-intake", &self.e.new, 0, row.file);
        let said = match door {
            Door::Place => self.through_place(row, file).await,
            Door::Landing => self.through_landing(row, file).await,
            Door::DropMatch => self.through_drop(file).await,
            Door::HeldImport | Door::HeldRecheck => self.through_held(row, file, door).await,
        };
        if let Some(seen) = said {
            return seen;
        }
        let after = self.mysterons();
        match after.iter().find(|track| !before.contains(track)) {
            Some((_, album)) => Seen::Imported {
                joined: self.copy.as_deref() == Some(album.as_str()),
            },
            // A file that replaced one at its own path keeps that row; the
            // copy it replaced is in the recycle bin.
            None if files_under(&self.rig.music.join(".recycle"), "flac")
                .into_iter()
                .chain(files_under(&self.rig.music.join(".recycle"), "mp3"))
                .any(|path| path.to_string_lossy().contains("Mysterons")) =>
            {
                Seen::Imported {
                    joined: self.copy.is_some(),
                }
            }
            None => Seen::AlreadyOwned,
        }
    }

    async fn through_place(&self, row: &Row, file: PathBuf) -> Option<Seen> {
        let mut probed = droppedneedle_acquire::landing::probe::probe(&[file], &[]);
        let file = probed.audio.remove(0);
        let mut pairing = intake::Pairing::default();
        if matches!(row.have, Have::Copy(_)) {
            pairing.owned.push((0, 0));
        } else {
            pairing.import.push((0, 0));
        }
        let join = self.join(row);
        let batch = intake::IntakeBatch {
            files: vec![intake::IntakeFile {
                file,
                held_for: (row.gate == Gate::PersonChoseFile).then_some(row.held_for),
                set_aside: false,
            }],
            target: intake::Target {
                release: self.e.new.clone(),
                asked: if join.is_some() {
                    vec![(1, 1)]
                } else {
                    Vec::new()
                },
                join,
                require_tag_write: false,
                read_only_tag_reason: None,
                health_replace_ids: std::collections::HashSet::new(),
            },
            origin: if row.gate == Gate::PersonChoseAlbum {
                intake::Origin::Upload { drop_item_id: 1 }
            } else {
                intake::Origin::Download {
                    task_id: "t-intake".to_owned(),
                    upgrade: row.upgrade,
                    picked_by_person: false,
                    strict_forensics: false,
                    staging: None,
                    downloads_folders: None,
                    held_dir: None,
                }
            },
            gate: row.gate,
            owner: Some("u-ada".to_owned()),
            holders: Vec::new(),
            sidecars: Vec::new(),
            forensics: intake::ForensicsPolicy::default(),
        };
        let library = self.rig.acquire.landing.library().clone();
        match intake::place(library.as_ref(), &batch, pairing, None).await {
            Ok(placement) => match &placement.outcomes[0] {
                intake::Outcome::Held { reason, .. } => Some(Seen::Held(*reason)),
                intake::Outcome::AlreadyOwned { .. } => Some(Seen::AlreadyOwned),
                _ => None,
            },
            Err(deferred) => Some(Seen::Deferred(deferred.reason)),
        }
    }

    async fn through_landing(&self, row: &Row, file: PathBuf) -> Option<Seen> {
        self.ask(row).await;
        self.rig.land(vec![file]).await;
        let last = decisions(&self.rig.acquire, "t-intake").pop();
        if let Some((outcome, Some(code))) = &last
            && outcome == "deferred"
        {
            return Some(Seen::Deferred(Reason::from_stored(code)));
        }
        let held: Vec<String> = self.rig.acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-intake' \
             AND state = 'held'",
            [],
        );
        held.first()
            .map(|code| Seen::Held(Reason::from_stored(code)))
    }

    async fn through_drop(&self, file: PathBuf) -> Option<Seen> {
        let staging = self
            .rig
            .acquire
            .drops
            .incoming_dir()
            .parent()
            .expect("drop root")
            .join("job-intake");
        std::fs::create_dir_all(&staging).expect("staging");
        let name = file
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let staged = staging.join(&name);
        std::fs::copy(&file, &staged).expect("staged upload");
        let dir = staging.to_string_lossy().into_owned();
        let entry: i64 = self
            .rig
            .acquire
            .db
            .write("test.drop", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, user_name, status, created_at, \
                     upload_name, staging_dir) VALUES ('job-intake', 'u-ada', 'Ada', \
                     'completed', 1.0, 'up', ?1)",
                    [&dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     updated_at, reason_code) VALUES ('job-intake', 'Odds', 'needs_review', 1, \
                     1.0, 'no_album_match')",
                    [],
                )?;
                let item = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, drop_item_id, \
                     state, created_at, expires_at) VALUES ('u-ada', 'upload', ?1, ?2, 'held', \
                     1, 2)",
                    rusqlite::params![format!("upload:{item}"), item],
                )?;
                let entry = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, reason, state, created_at) VALUES (?1, 'drop', ?2, ?3, 'upload', \
                     'no_album_match', 'held', 1)",
                    rusqlite::params![entry, format!("job-intake/{name}"), name],
                )?;
                Ok(entry)
            })
            .await
            .expect("drop item");
        let viewer = HeldViewer {
            user_id: "u-ada".to_owned(),
            admin: false,
        };
        let matched = self
            .rig
            .acquire
            .held
            .match_album(&viewer, entry, &self.e.group, None, "u-ada")
            .await;
        let (state, reason): (String, String) = self.rig.acquire.db.db().row(
            "SELECT state, reason FROM acquire_held_files WHERE entry_id = ?1",
            rusqlite::params![entry],
        );
        // A Match the library put off says why and leaves the file as it
        // was, so no later retry places it on the album it was paired to.
        if let Err(error) = matched {
            let message = error.to_string();
            let why = Reason::ALL
                .iter()
                .copied()
                .find(|reason| message.starts_with(reason.message()))
                .unwrap_or_else(|| panic!("matched by hand: {message}"));
            assert_eq!(
                (state.as_str(), reason.as_str()),
                ("held", "no_album_match"),
                "a deferred Match leaves the file as it was"
            );
            assert!(staged.is_file(), "a waiting upload is kept");
            return Some(Seen::Deferred(why));
        }
        match state.as_str() {
            "held" => {
                assert!(staged.is_file(), "a waiting upload is kept");
                let reason = Reason::from_stored(&reason);
                Some(if reason == Reason::LibraryChanged {
                    Seen::Deferred(reason)
                } else {
                    Seen::Held(reason)
                })
            }
            "already_owned" => Some(Seen::AlreadyOwned),
            _ => None,
        }
    }

    async fn through_held(&self, row: &Row, file: PathBuf, door: Door) -> Option<Seen> {
        self.ask(row).await;
        let held_dir = self.rig.acquire.held.folders().held.clone();
        std::fs::create_dir_all(&held_dir).expect("held dir");
        let name = file
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let copy = held_dir.join(&name);
        std::fs::copy(&file, &copy).expect("held copy");
        let track = &self.e.new.tracks[0];
        let (group, release, release_track, recording) = (
            self.e.group.clone(),
            self.e.new.id.clone(),
            track.id.clone(),
            track.recording_id.clone(),
        );
        let reason = row.held_for.code();
        let path = name.clone();
        // The file's length as its header gives it, and the track's, as a
        // hold records them.
        let lengths = (
            length_ms(&copy).map(|ms| ms as f64 / 1000.0),
            track.length_ms.map(|ms| ms as f64 / 1000.0),
        );
        let (entry, file_id): (i64, i64) = self
            .rig
            .acquire
            .db
            .write("test.held", move |tx| {
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) VALUES ('u-ada', \
                     'download', ?1, ?2, 'held', 1, 2)",
                    rusqlite::params![format!("album:{group}"), group],
                )?;
                let entry = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, track_number, \
                     disc_number, reason, source, source_task_id, state, created_at, \
                     duration_seconds, expected_duration_seconds) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, ?6, 'soulseek', 't-intake', \
                     'held', 1, ?7, ?8)",
                    rusqlite::params![
                        entry,
                        path,
                        release,
                        release_track,
                        recording,
                        reason,
                        lengths.0,
                        lengths.1
                    ],
                )?;
                Ok((entry, tx.last_insert_rowid()))
            })
            .await
            .expect("held row");
        let viewer = HeldViewer {
            user_id: "u-ada".to_owned(),
            admin: false,
        };
        let held = &self.rig.acquire.held;
        let acted = if door == Door::HeldRecheck {
            held.recheck(&viewer, entry, Some(vec![file_id]), "u-ada")
                .await
        } else {
            held.import(&viewer, entry, Some(vec![file_id]), "u-ada")
                .await
        };
        if acted.is_ok_and(|acted| acted.held.is_empty()) {
            assert!(!copy.exists(), "an imported held copy is removed");
            return None;
        }
        assert!(copy.is_file(), "a file that stays held is kept");
        let still: Vec<String> = self.rig.acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE path = ?1 AND state = 'held'",
            rusqlite::params![&name],
        );
        let reason = Reason::from_stored(still.first().expect("still held"));
        Some(if reason == Reason::LibraryChanged {
            Seen::Deferred(reason)
        } else {
            Seen::Held(reason)
        })
    }
}

fn ext(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// One intake: the same plan and gate give the same outcome whichever door
// built the batch. Each row runs through `place` itself and through every
// door that produces its gate: a landing for the app's own choice, Match
// on an upload for a person's album, Import on a held file for a person's
// file. A file a person imported is never dropped: one no better than
// theirs, or that AcoustID does not confirm, stays held and is kept, and
// importing it again replaces theirs.
#[tokio::test]
async fn one_plan_and_gate_give_one_outcome_through_every_door() {
    use Gate::{Automatic as Auto, PersonChoseAlbum as Album, PersonChoseFile as File};
    const FLAC: &str = "flac_full_01.flac";
    const MP3: &str = "mp3_full_01.mp3";
    let base = Row {
        have: Have::Nothing,
        file: FLAC,
        upgrade: false,
        heard: None,
        down: false,
        length_agrees: false,
        taken: false,
        changes: 0,
        occupied: 0,
        gate: Auto,
        held_for: Reason::TagMismatch,
        flagged: false,
        expect: Seen::Imported { joined: false },
    };
    let owned = |fixture, heard| Row {
        have: Have::Copy(fixture),
        upgrade: true,
        heard,
        ..base
    };
    let joined = Seen::Imported { joined: true };
    let mut rows: Vec<(&str, Row)> = Vec::new();
    for gate in [Auto, Album, File] {
        rows.push(("plain import", Row { gate, ..base }));
        rows.push((
            "destination taken",
            Row {
                gate,
                taken: true,
                expect: Seen::Held(Reason::TargetOccupied),
                ..base
            },
        ));
        rows.push((
            "library changed once",
            Row {
                gate,
                changes: 1,
                ..base
            },
        ));
        rows.push((
            "library changed twice",
            Row {
                gate,
                changes: 2,
                expect: Seen::Deferred(Reason::LibraryChanged),
                ..base
            },
        ));
        rows.push((
            "occupied once",
            Row {
                gate,
                occupied: 1,
                ..base
            },
        ));
        rows.push((
            "destination occupied after retry",
            Row {
                gate,
                occupied: 2,
                expect: Seen::Held(Reason::TargetOccupied),
                ..base
            },
        ));
        rows.push((
            "owned better, AcoustID confirms",
            Row {
                gate,
                expect: joined,
                ..owned(MP3, Some(true))
            },
        ));
    }
    let by_gate = |name, row: Row, expect: [Seen; 3]| {
        [Auto, Album, File]
            .into_iter()
            .zip(expect)
            .map(move |(gate, expect)| {
                (
                    name,
                    Row {
                        gate,
                        expect,
                        ..row
                    },
                )
            })
    };
    rows.extend(by_gate(
        "owned equal",
        owned(FLAC, Some(true)),
        [
            Seen::AlreadyOwned,
            Seen::AlreadyOwned,
            Seen::Held(Reason::NoBetterThanYours),
        ],
    ));
    rows.extend(by_gate(
        "AcoustID gives no answer",
        Row {
            held_for: Reason::FingerprintMismatch,
            ..owned(MP3, None)
        },
        [
            joined,
            Seen::Held(Reason::FingerprintUnconfirmed),
            Seen::Held(Reason::FingerprintUnconfirmed),
        ],
    ));
    // A person's Match keeps your copy and holds the file saying why.
    rows.extend(by_gate(
        "AcoustID cannot be reached",
        Row {
            held_for: Reason::FingerprintMismatch,
            down: true,
            ..owned(MP3, None)
        },
        [
            Seen::Deferred(Reason::AcoustidUnavailable),
            Seen::Held(Reason::AcoustidUnavailable),
            Seen::Held(Reason::FingerprintUnconfirmed),
        ],
    ));
    rows.extend(by_gate(
        "AcoustID hears another recording",
        Row {
            held_for: Reason::FingerprintMismatch,
            ..owned(MP3, Some(false))
        },
        [
            Seen::Held(Reason::FingerprintMismatch),
            Seen::Held(Reason::FingerprintMismatch),
            Seen::Held(Reason::FingerprintUnconfirmed),
        ],
    ));
    rows.extend(by_gate(
        "AcoustID hears another recording, the length vouches",
        Row {
            held_for: Reason::FingerprintMismatch,
            length_agrees: true,
            ..owned(MP3, Some(false))
        },
        [
            joined,
            Seen::AlreadyOwned,
            Seen::Held(Reason::FingerprintUnconfirmed),
        ],
    ));
    for (name, reason) in [
        (
            "fingerprint unconfirmed, use this file",
            Reason::FingerprintUnconfirmed,
        ),
        (
            "library unavailable, retry replaces",
            Reason::LibraryUnavailable,
        ),
        ("target occupied, retry replaces", Reason::TargetOccupied),
    ] {
        rows.push((
            name,
            Row {
                gate: File,
                held_for: reason,
                expect: joined,
                ..owned(MP3, None)
            },
        ));
    }
    rows.push((
        "fingerprint unconfirmed, use this file, version",
        Row {
            gate: File,
            held_for: Reason::FingerprintUnconfirmed,
            have: Have::Version,
            heard: Some(false),
            expect: joined,
            ..base
        },
    ));
    // A person importing a file held for anything but AcoustID's answer has
    // not chosen it over their copy: without AcoustID naming the recording
    // the copy stays, and the file waits for "Use this file".
    for (name, row) in [
        ("weak match, no answer", owned(MP3, None)),
        (
            "weak match, AcoustID cannot be reached",
            Row {
                down: true,
                ..owned(MP3, None)
            },
        ),
        (
            "weak match, AcoustID hears another recording",
            owned(MP3, Some(false)),
        ),
        (
            "weak match, another recording of the same length",
            Row {
                length_agrees: true,
                ..owned(MP3, Some(false))
            },
        ),
        (
            "weak match, would replace a version",
            Row {
                have: Have::Version,
                heard: Some(false),
                ..base
            },
        ),
    ] {
        rows.push((
            name,
            Row {
                gate: File,
                held_for: Reason::WeakMatch,
                expect: Seen::Held(Reason::FingerprintUnconfirmed),
                ..row
            },
        ));
    }
    rows.push((
        "use this file",
        Row {
            gate: File,
            held_for: Reason::NoBetterThanYours,
            expect: joined,
            ..owned(FLAC, Some(true))
        },
    ));
    for gate in [Auto, File] {
        rows.push((
            "planned copy joins",
            Row {
                gate,
                have: Have::Planned,
                expect: joined,
                ..base
            },
        ));
        rows.push((
            "version replaced",
            Row {
                gate,
                have: Have::Version,
                heard: (gate == File).then_some(true),
                expect: joined,
                ..base
            },
        ));
    }
    rows.push((
        "version worse",
        Row {
            have: Have::Version,
            file: MP3,
            expect: Seen::Held(Reason::VersionLowerQuality),
            ..base
        },
    ));
    rows.push((
        "version worse, used anyway",
        Row {
            have: Have::Version,
            file: MP3,
            gate: File,
            held_for: Reason::VersionLowerQuality,
            expect: joined,
            ..base
        },
    ));

    for (name, row) in rows {
        let doors: &[Door] = match row.gate {
            Auto => &[Door::Place, Door::Landing],
            Album => &[Door::Place, Door::DropMatch],
            File => &[Door::Place, Door::HeldImport],
            // The held list's own retry, tested with its loop.
            Gate::HeldRetry => &[],
        };
        for door in doors {
            let case = IntakeCase::new(&row).await;
            let seen = case.run(&row, *door).await;
            assert_eq!(seen, row.expect, "{name}, {:?}, through {door:?}", row.gate);
            if row.have == Have::Version
                && matches!(row.expect, Seen::Imported { .. })
                && let Some(old) = &case.old
            {
                assert!(
                    case.rig.in_recycle_bin("01 Mysterons.flac"),
                    "{name}, through {door:?}: your version is in the recycle bin"
                );
                let (played, _, starred) = case.rig.history(old);
                assert_ne!(&played, old, "{name}, through {door:?}: the play moved");
                assert!(!starred, "{name}, through {door:?}: the star moved");
            }
            if *door == Door::HeldImport
                && row.gate == Gate::PersonChoseFile
                && row.held_for == Reason::FingerprintMismatch
                && row.heard == Some(false)
                && matches!(row.expect, Seen::Held(Reason::FingerprintUnconfirmed))
            {
                let (title, artist, score) = case.held_evidence();
                assert_eq!(title.as_deref(), Some("Heard Song"), "{name}: {door:?}");
                assert_eq!(artist.as_deref(), Some("Heard Artist"), "{name}: {door:?}");
                assert!(
                    (score.unwrap_or(0.0) - 0.91).abs() < 1e-6,
                    "{name}: {door:?}: {score:?}"
                );
            }
        }
    }
}

/// A row's doors for its gate.
fn doors_of(gate: Gate) -> &'static [Door] {
    match gate {
        Gate::Automatic => &[Door::Place, Door::Landing],
        Gate::PersonChoseAlbum => &[Door::Place, Door::DropMatch],
        Gate::PersonChoseFile => &[Door::Place, Door::HeldImport],
        Gate::HeldRetry => &[],
    }
}

/// A better "Mysterons" for an album tagging would not touch: the copy's
/// match is a best guess (its file replaced in place, or "Replace tracks
/// you have in another version"), or it has no match and its files' tags
/// disagree. Downloaded or uploaded, the new file is held and the old one
/// stays; a person importing that held file passes the check, so a better
/// file replaces the old copy and one no better stays held.
#[tokio::test]
async fn a_flagged_album_takes_an_upgrade_only_from_a_person() {
    use Gate::{Automatic as Auto, PersonChoseAlbum as Album};
    let base = Row {
        have: Have::Copy("mp3_full_01.mp3"),
        file: "flac_full_01.flac",
        upgrade: true,
        heard: Some(true),
        down: false,
        length_agrees: false,
        taken: false,
        changes: 0,
        occupied: 0,
        gate: Auto,
        held_for: Reason::TagMismatch,
        flagged: true,
        expect: Seen::Held(Reason::AlbumNeedsCheck),
    };
    let held_rows = [
        ("flagged copy, downloaded", base),
        (
            "flagged copy, uploaded",
            Row {
                gate: Album,
                ..base
            },
        ),
        (
            "flagged version",
            Row {
                have: Have::Version,
                upgrade: false,
                ..base
            },
        ),
        (
            "tags disagree, downloaded",
            Row {
                have: Have::Mixed("mp3_full_01.mp3"),
                flagged: false,
                ..base
            },
        ),
        (
            "tags disagree, uploaded",
            Row {
                have: Have::Mixed("mp3_full_01.mp3"),
                flagged: false,
                gate: Album,
                ..base
            },
        ),
    ];
    for (name, row) in held_rows {
        for door in doors_of(row.gate) {
            let case = IntakeCase::new(&row).await;
            let seen = case.run(&row, *door).await;
            assert_eq!(seen, row.expect, "{name}, through {door:?}");
            let old = case.old.as_deref().expect("an old copy");
            let kept = case.mysterons();
            assert!(
                kept.iter().any(|(track, _)| track == old),
                "{name}, through {door:?}: the old copy stays indexed"
            );
            assert!(
                !case.old_recycled(),
                "{name}, through {door:?}: nothing went to the recycle bin"
            );
        }
    }

    let person = Row {
        gate: Gate::PersonChoseFile,
        held_for: Reason::AlbumNeedsCheck,
        expect: Seen::Imported { joined: true },
        ..base
    };
    let person_rows = [
        ("person imports: flagged copy", person),
        (
            "person imports: flagged version",
            Row {
                have: Have::Version,
                upgrade: false,
                ..person
            },
        ),
        (
            "person imports: flagged copy, no better",
            Row {
                have: Have::Copy("flac_full_01.flac"),
                expect: Seen::Held(Reason::NoBetterThanYours),
                ..person
            },
        ),
        (
            "person imports: tags disagree",
            Row {
                have: Have::Mixed("mp3_full_01.mp3"),
                flagged: false,
                ..person
            },
        ),
    ];
    for (name, row) in person_rows {
        for door in doors_of(row.gate) {
            let case = IntakeCase::new(&row).await;
            let seen = case.run(&row, *door).await;
            let replaced = matches!(row.expect, Seen::Imported { .. });
            if matches!(row.have, Have::Mixed(_)) {
                assert!(
                    matches!(seen, Seen::Imported { .. }),
                    "{name}, through {door:?}: {seen:?}"
                );
            } else {
                assert_eq!(seen, row.expect, "{name}, through {door:?}");
            }
            assert_eq!(
                case.old_recycled(),
                replaced,
                "{name}, through {door:?}: the old copy is in the recycle bin"
            );
        }
    }
}

// Only a measured length outranks a fingerprint. An MP3 with no frame
// count has only an estimated length: inside 3 s of the track's, it still
// does not vouch for a file AcoustID hears as another recording, so the
// app's own choice holds the file and a re-check keeps it held.
#[tokio::test]
async fn an_estimated_length_never_outranks_a_fingerprint() {
    let row = Row {
        have: Have::Nothing,
        file: "mp3_vbr_no_xing.mp3",
        upgrade: false,
        heard: Some(false),
        down: false,
        length_agrees: true,
        taken: false,
        changes: 0,
        occupied: 0,
        gate: Gate::Automatic,
        held_for: Reason::FingerprintMismatch,
        flagged: false,
        expect: Seen::Held(Reason::FingerprintMismatch),
    };
    for door in [Door::Place, Door::HeldRecheck] {
        let case = IntakeCase::new(&row).await;
        let seen = case.run(&row, door).await;
        assert_eq!(seen, row.expect, "through {door:?}");
    }
}

// Held files from two downloads imported in one go are placed one batch
// per download, each with its own plan: the file fetched for a copy joins
// it, and the other download's file goes into its own album.
#[tokio::test]
async fn held_files_of_two_downloads_keep_their_own_plans() {
    let lengths = fixture_lengths();
    let (e, f) = (editions(41, &lengths), editions(42, &lengths));
    let rig = join_rig(vec![e.new.clone(), f.new.clone()]).await;
    let sour = copy_rel(41, SOUR_TIMES);
    rig.plant(&sour, 1, &e.new);
    rig.scan().await;
    let kept = rig.track_at(&sour);
    let copy = rig.album_of(&kept);
    rig.set_edition(&copy, &e.group, &e.new.id, "manual");
    rig.place(&kept, &e.new, 1, "manual");
    rig.ask(
        "t-copy",
        &e.group,
        &e.new.title,
        "user",
        Some(&e.new.id),
        Some((&copy, &e.new.id)),
        &[(1, 1)],
    )
    .await;
    rig.ask("t-other", &f.group, &f.new.title, "user", None, None, &[])
        .await;
    let held_dir = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held dir");
    let mut entries = Vec::new();
    for (task, editions) in [("t-copy", &e), ("t-other", &f)] {
        let file = rig.landed(task, &editions.new, 0, FIXTURES[0]);
        let name = format!("{task}.flac");
        std::fs::copy(&file, held_dir.join(&name)).expect("held copy");
        let track = &editions.new.tracks[0];
        let values = (
            editions.group.clone(),
            editions.new.id.clone(),
            track.id.clone(),
            track.recording_id.clone(),
            name,
            task.to_owned(),
        );
        let entry: i64 = rig
            .acquire
            .db
            .write("test.held", move |tx| {
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) VALUES ('u-ada', \
                     'download', ?1, ?2, 'held', 1, 2)",
                    rusqlite::params![format!("album:{}", values.0), values.0],
                )?;
                let entry = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, track_number, \
                     disc_number, reason, source, source_task_id, state, created_at) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, 'tag_mismatch', 'soulseek', \
                     ?6, 'held', 1)",
                    rusqlite::params![entry, values.4, values.1, values.2, values.3, values.5],
                )?;
                Ok(entry)
            })
            .await
            .expect("held row");
        entries.push(entry);
    }
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: false,
    };
    for entry in entries {
        let acted = rig
            .acquire
            .held
            .import(&viewer, entry, None, "u-ada")
            .await
            .expect("imports");
        assert_eq!(acted.imported, 1);
    }
    let albums: Vec<(String, String)> = rig.acquire.db.db().rows(
        "SELECT i.release_group_mbid, t.local_album_id FROM local_tracks t \
         JOIN local_track_external_identities x ON x.local_track_id = t.id \
         JOIN local_album_external_identities i ON i.local_album_id = t.local_album_id \
         WHERE t.availability = 'indexed' AND t.title = 'Mysterons' ORDER BY i.release_group_mbid",
        [],
    );
    assert_eq!(albums.len(), 2, "{albums:?}");
    assert_eq!(
        albums[0],
        (e.group.clone(), copy.clone()),
        "joined the copy"
    );
    assert_eq!(albums[1].0, f.group, "filed with its own album");
    assert_ne!(albums[1].1, copy);
}

/// One task as its owner's list shows it.
async fn task_now(
    queue: &droppedneedle_acquire::downloads::queue::DownloadQueue,
    viewer: &HeldViewer,
    id: &str,
) -> droppedneedle_acquire::downloads::queue::TaskView {
    let filter = droppedneedle_acquire::downloads::queue_rows::ListFilter {
        status: None,
        release_group_mbid: None,
        page: 1,
        page_size: 50,
    };
    queue
        .list(viewer, &filter)
        .await
        .expect("tasks read")
        .0
        .into_iter()
        .find(|task| task.row.task.id == id)
        .expect("task")
}

/// An album download of scenario `e`'s group asking for `release`, as a
/// pin in its details or, when `preferred`, as a preference in its plan
/// only. Its files are both tracks laid out on `on` and carry `on`'s
/// MusicBrainz ids. Landed directly; answers the landing's decisions.
async fn land_album(
    rig: &JoinRig,
    task_id: &str,
    e: &Editions,
    release: &str,
    preferred: bool,
    on: &Release,
) -> Vec<(String, Option<String>)> {
    land_album_as(rig, task_id, e, &e.group, release, preferred, on, true).await
}

/// [`land_album`] for a task of `group`, its files carrying `on`'s
/// MusicBrainz ids only when `tagged`.
#[allow(clippy::too_many_arguments)]
async fn land_album_as(
    rig: &JoinRig,
    task_id: &str,
    e: &Editions,
    group: &str,
    release: &str,
    preferred: bool,
    on: &Release,
    tagged: bool,
) -> Vec<(String, Option<String>)> {
    let files: Vec<PathBuf> = (0..TITLES.len())
        .map(|index| {
            let path = rig.landed(task_id, on, index, FIXTURES[index]);
            if !tagged {
                return path;
            }
            let track = on
                .tracks
                .iter()
                .find(|track| track.title == TITLES[index])
                .expect("track on release");
            let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
            save_tags(
                &path,
                &[
                    tag(TagField::MusicBrainzReleaseId, &on.id),
                    tag(TagField::MusicBrainzReleaseGroupId, &on.release_group_id),
                    tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                    tag(TagField::MusicBrainzReleaseTrackId, &track.id),
                ],
            )
            .expect("tags save");
            path
        })
        .collect();
    let task = NewTask {
        album_title: e.new.title.clone(),
        origin: "user".to_owned(),
        ..new_task(task_id, group)
    };
    let details = droppedneedle_acquire::downloads::store::TaskDetails {
        release_mbid: (!preferred).then(|| release.to_owned()),
        ..Default::default()
    };
    let plan = TaskPlan {
        release_mbid: preferred.then(|| release.to_owned()),
        release_preferred: preferred,
        ..TaskPlan::default()
    };
    let id = task_id.to_owned();
    rig.acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&task, 1.0)?;
            store.set_task_details(&id, &details, 1.0)?;
            store.set_task_plan(&id, &plan, 1.0)
        })
        .await
        .expect("task");
    let row = rig.task(task_id).await;
    let landed = Landed {
        mounts: vec![rig.downloads.clone().into()],
        files: files.into_iter().map(Reported::path).collect(),
    };
    rig.acquire.landing.land(&row, None, landed, false).await;
    decisions(&rig.acquire, task_id)
}

// An edition no person chose is only a preference: files of another
// edition of the album import on their own edition as an automatic
// match, and files of the preferred one on it. A pin accepts and retags
// a content-equivalent sibling pressing to the pinned edition while
// refusing an edition whose recordings differ, files tagged as another
// album's release are refused, and a manual library edition pins again.
#[tokio::test]
async fn a_shown_edition_is_only_a_preference() {
    let lengths = fixture_lengths();
    let scenarios: Vec<Editions> = (50..=54).map(|s| editions(s, &lengths)).collect();
    // Non-equivalent sibling pressings (different recording IDs) for pin refusal checks.
    let mut diff_pin = scenarios[1].new2.clone();
    diff_pin.id = mb(51, 2, 4);
    diff_pin.tracks[0].recording_id = mb(51, 3, 99);
    let mut diff_held = scenarios[3].new2.clone();
    diff_held.id = mb(53, 2, 4);
    diff_held.tracks[0].recording_id = mb(53, 3, 99);
    let mut releases: Vec<Release> = scenarios
        .iter()
        .flat_map(|e| {
            [
                e.old.clone(),
                e.new.clone(),
                e.new2.clone(),
                e.other.clone(),
            ]
        })
        .collect();
    releases.push(diff_pin.clone());
    releases.push(diff_held.clone());
    let rig = join_rig(releases).await;
    let identity = |group: &str| -> (Option<String>, String) {
        rig.acquire.db.db().row(
            "SELECT release_mbid, decision_source FROM local_album_external_identities \
             WHERE release_group_mbid = ?1",
            rusqlite::params![group],
        )
    };

    let e = &scenarios[0];
    assert_eq!(
        land_album(&rig, "t-another", e, &e.new.id, true, &e.new2).await,
        imported()
    );
    assert_eq!(
        identity(&e.group),
        (Some(e.new2.id.clone()), "automatic".to_owned())
    );

    // Pinned edition: non-equivalent sibling (differing recordings) is refused,
    // while content-equivalent sibling is accepted and retagged to the pinned edition.
    let e = &scenarios[1];
    assert_eq!(
        land_album(&rig, "t-pin-diff", e, &e.new.id, false, &diff_pin).await,
        refused_as("not_pinned_edition")
    );
    assert_eq!(
        land_album(&rig, "t-pin", e, &e.new.id, false, &e.new2).await,
        imported()
    );
    assert_eq!(
        identity(&e.group),
        (Some(e.new.id.clone()), "automatic".to_owned())
    );

    let e = &scenarios[2];
    assert_eq!(
        land_album(&rig, "t-other", e, &e.new.id, true, &e.other).await,
        refused_as("wrong_album")
    );

    // Manual library edition pins again: non-equivalent sibling is refused.
    let e = &scenarios[3];
    rig.plant(&copy_rel(53, MYSTERONS), 0, &e.old);
    rig.scan().await;
    let album = rig.album_of(&rig.track_at(&copy_rel(53, MYSTERONS)));
    rig.set_edition(&album, &e.group, &e.old.id, "manual");
    assert_eq!(
        land_album(&rig, "t-held", e, &e.new.id, true, &diff_held).await,
        refused_as("not_pinned_edition")
    );

    let e = &scenarios[4];
    assert_eq!(
        land_album(&rig, "t-same", e, &e.new.id, true, &e.new).await,
        imported()
    );
    assert_eq!(
        identity(&e.group),
        (Some(e.new.id.clone()), "automatic".to_owned())
    );
}

// A preferred edition gives way to an edition untagged files make up
// whole, and wins when the files fit both the same.
#[test]
fn a_preference_gives_way_to_the_edition_the_files_complete() {
    use droppedneedle_acquire::landing::matching::choose;
    use droppedneedle_acquire::landing::specs::Target;
    use droppedneedle_library::matching::{LocalAlbum, LocalTrack};
    let titles = ["Alpha", "Bravo", "Charlie"];
    let release = |number: u16, count: usize| Release {
        id: mb(60, 2, number),
        release_group_id: mb(60, 1, 0),
        title: "Dummy".to_owned(),
        artists: vec![CreditedArtist {
            id: "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11".to_owned(),
            name: "Portishead".to_owned(),
            sort_name: Some("Portishead".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: count as u32,
        }],
        tracks: (0..count)
            .map(|index| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: mb(60, 4, number * 16 + index as u16),
                recording_id: mb(60, 3, index as u16),
                title: titles[index].to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: Some(200_000 + 20_000 * index as u64),
            })
            .collect(),
        ..Release::default()
    };
    let files = |count: usize| LocalAlbum {
        title: "Dummy".to_owned(),
        artist: "Portishead".to_owned(),
        tracks: (0..count)
            .map(|index| LocalTrack {
                id: index.to_string(),
                title: titles[index].to_owned(),
                artist: "Portishead".to_owned(),
                track_number: index as u32 + 1,
                disc_number: 1,
                duration_secs: Some(200.0 + 20.0 * index as f64),
                duration_measured: true,
                ..LocalTrack::default()
            })
            .collect(),
        ..LocalAlbum::default()
    };
    let (long, short, twin) = (release(1, 3), release(2, 2), release(3, 2));
    let chosen = |local: LocalAlbum, releases: Vec<Release>, preferred: &Release| {
        let target = Target {
            artist_name: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            release_group_mbid: mb(60, 1, 0),
            release_mbid: Some(preferred.id.clone()),
            edition_mode: droppedneedle_acquire::edition::EditionMode::AnyOfGroup,
            ..Target::default()
        };
        choose(&local, releases, &HashMap::new(), &target)
            .found
            .map(|found| found.release.id)
    };
    let both = vec![long.clone(), short.clone()];
    assert_eq!(
        chosen(files(2), both.clone(), &long),
        Some(short.id.clone())
    );
    assert_eq!(chosen(files(3), both, &long), Some(long.id.clone()));
    let twins = vec![short.clone(), twin.clone()];
    assert_eq!(
        chosen(files(2), twins.clone(), &twin),
        Some(twin.id.clone())
    );
    assert_eq!(chosen(files(2), twins, &short), Some(short.id.clone()));
}

// A preferred edition MusicBrainz now keeps under another release group
// than the one the download asked for (the group was merged): files
// tagged as another edition of that group are the album.
#[tokio::test]
async fn a_preference_follows_its_edition_into_a_merged_group() {
    let lengths = fixture_lengths();
    let e = editions(56, &lengths);
    let rig = join_rig(vec![
        e.old.clone(),
        e.new.clone(),
        e.new2.clone(),
        e.other.clone(),
    ])
    .await;
    let merged_away = mb(56, 1, 7);
    assert_eq!(
        land_album_as(
            &rig,
            "t-merged",
            &e,
            &merged_away,
            &e.new.id,
            true,
            &e.new2,
            true
        )
        .await,
        imported()
    );
}

// Untagged files that make up the preferred edition whole go in on it,
// and the album's other editions are not listed.
#[tokio::test]
async fn untagged_files_that_make_up_the_preferred_edition_read_no_listing() {
    let lengths = fixture_lengths();
    let e = editions(57, &lengths);
    let rig = join_rig(vec![
        e.old.clone(),
        e.new.clone(),
        e.new2.clone(),
        e.other.clone(),
    ])
    .await;
    assert_eq!(
        land_album_as(
            &rig, "t-whole", &e, &e.group, &e.new2.id, true, &e.new2, false
        )
        .await,
        imported()
    );
    let identity: (Option<String>, String) = rig.acquire.db.db().row(
        "SELECT release_mbid, decision_source FROM local_album_external_identities \
         WHERE release_group_mbid = ?1",
        rusqlite::params![e.group],
    );
    assert_eq!(identity, (Some(e.new2.id.clone()), "automatic".to_owned()));
    assert_eq!(
        rig.listed.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no listing or search is read"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn usenet_cleanup_orphan_pass_sweeps_category_subfolders_safely() {
    use std::time::{Duration, SystemTime};

    const TASK1: &str = "11111111111111111111111111111111";
    const TASK2: &str = "22222222222222222222222222222222";
    const TASK3: &str = "33333333333333333333333333333333";
    const TASK4: &str = "44444444444444444444444444444444";

    let rig = LandingRig::without_root().await;
    let acquire = rig.acquire_over(Arc::new(Releases(Vec::new())));
    let LandingRig {
        db: _db,
        dir,
        platform,
        ..
    } = rig;

    let complete = dir.join("complete");
    let outside = dir.join("outside");
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let age = |path: &Path| {
        std::fs::File::open(path)
            .and_then(|file| file.set_modified(old))
            .expect("aged");
    };

    // 1. Aged DN job folder inside a category subfolder (`music`).
    let music_cat = complete.join("music");
    let job1 = music_cat.join(format!("droppedneedle-{TASK1}-0"));
    std::fs::create_dir_all(job1.join("disc1")).expect("job1");
    std::fs::write(job1.join("cover.jpg"), b"jpg").expect("cover");
    std::fs::write(job1.join("disc1/01.flac"), b"flac").expect("track");
    age(&job1);

    // 2. Aged DN job folder inside a nested category subfolder (`audio/lossless`).
    let nested_cat = complete.join("audio/lossless");
    let job2 = nested_cat.join(format!("droppedneedle-{TASK2}-0"));
    std::fs::create_dir_all(&job2).expect("job2");
    std::fs::write(job2.join("album.nfo"), b"nfo").expect("nfo");
    age(&job2);

    // 3. Aged non-DN folder inside `music` must stay untouched.
    let foreign = music_cat.join("someone-elses-album");
    std::fs::create_dir_all(&foreign).expect("foreign");
    std::fs::write(foreign.join("keep.flac"), b"keep").expect("foreign file");
    age(&foreign);

    // 4. Symlink named like a DN job inside `music` must never be followed or removed.
    let outside_target = outside.join("target");
    std::fs::create_dir_all(&outside_target).expect("outside target");
    std::fs::write(outside_target.join("secret.flac"), b"secret").expect("secret");
    let sym_job = music_cat.join(format!("droppedneedle-{TASK3}-0"));
    std::os::unix::fs::symlink(&outside_target, &sym_job).expect("job symlink");

    // 5. Symlinked category subfolder pointing outside must never be descended into.
    let outside_cat = outside.join("linked_cat");
    let outside_job = outside_cat.join(format!("droppedneedle-{TASK4}-0"));
    std::fs::create_dir_all(&outside_job).expect("outside job");
    std::fs::write(outside_job.join("keep.flac"), b"keep").expect("outside job file");
    age(&outside_job);
    std::os::unix::fs::symlink(&outside_cat, complete.join("linked-cat")).expect("cat symlink");

    let (worker, _server) = sab_sweeper(&platform, &acquire, &complete).await;
    worker.run_once(0).await;

    assert!(!job1.exists(), "category-subfolder DN job folder swept");
    assert!(
        !job2.exists(),
        "nested category-subfolder DN job folder swept"
    );
    assert!(music_cat.is_dir(), "category folder stays");
    assert!(nested_cat.is_dir(), "nested category folder stays");
    assert!(foreign.join("keep.flac").is_file(), "non-DN folder stays");
    assert!(
        sym_job.symlink_metadata().is_ok(),
        "symlink named like DN job untouched"
    );
    assert!(
        outside_target.join("secret.flac").is_file(),
        "symlink target untouched"
    );
    assert!(
        outside_job.join("keep.flac").is_file(),
        "symlinked category never descended into"
    );
}

#[tokio::test]
async fn usenet_cleanup_defers_while_publish_bundle_is_unsettled() {
    use droppedneedle_acquire::landing::ports::{ImportFile, ImportOrigin};
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, SabnzbdConnection,
    };
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    const TASK: &str = "55555555555555555555555555555555";

    let LandingRig {
        db,
        dir,
        platform,
        library,
        ..
    } = LandingRig::new().await;

    let complete = dir.join("complete");
    let job_name = format!("droppedneedle-{TASK}-0");
    let folder = complete.join("music").join(&job_name);
    let file = land_file(&folder, "01.flac", "flac_full_01.flac", "Mysterons", 1);
    std::fs::write(folder.join("cover.jpg"), b"jpg").expect("cover");
    let rel = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length_ms(&file)],
    );

    let port: Arc<dyn LandingLibrary> = Arc::new(LibraryLanding::new(
        &library,
        every_priority(Arc::new(Releases(vec![rel.clone()]))),
    ));
    let acquire = acquire_over(&platform, &library, port.clone());
    let receipt = port
        .import(ImportRequest {
            task_id: TASK.to_owned(),
            origin: ImportOrigin::Download,
            staging: None,
            read_beneath: None,
            release: rel,
            join: None,
            files: vec![ImportFile {
                path: file,
                track: 0,
                replaces: Vec::new(),
                set_aside: false,
            }],
            extras: Vec::new(),
            actor: Some("u-ada".to_owned()),
            holders: Vec::new(),
            sidecars: Vec::new(),
            require_tag_write: false,
        })
        .await
        .expect("import publishes");

    let mock = SabnzbdMock::new();
    mock.history_job(
        "SABnzbd_nzo_bundle",
        &job_name,
        "Completed",
        &format!("/data/Downloads/complete/music/{job_name}"),
        1024,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    platform
        .settings
        .save_secret(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: base,
                api_key: "SABKEY".into(),
                downloads_mount: complete.to_string_lossy().into_owned(),
                ..SabnzbdConnection::default()
            },
            ..DownloadClients::default()
        })
        .await
        .expect("sabnzbd saves");

    let handle = serde_json::to_string(&SourceHandle {
        job_name: job_name.clone(),
        nzo_id: "SABnzbd_nzo_bundle".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    })
    .expect("handle json");
    let now = db.now_unix_f64();
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task(TASK, GOOD_GROUP), now)?;
            store.insert_attempt(
                "bundle-a0",
                TASK,
                "usenet",
                0,
                &job_name,
                &handle,
                AttemptState::CleanupPending,
                now,
            )?;
            store.transition_task(TASK, TaskStatus::Completed, now, None)
        })
        .await
        .expect("seed");

    // Mark the publish bundle unsettled (`committed` rather than `cleaned`).
    let bundle = receipt.bundle_id.clone();
    acquire
        .db
        .write("test.bundle_unsettled", move |tx| {
            Ok(tx.execute(
                "UPDATE library_publish_journal SET state = 'committed' WHERE bundle_id = ?1",
                [bundle.as_str()],
            )?)
        })
        .await
        .expect("bundle unsettled");

    // Pass 1 runs cleanup_pass (not orphan_pass).
    acquire.worker.run_once(1).await;
    assert!(
        folder.is_dir(),
        "job folder stays while bundle is unsettled"
    );
    assert_eq!(
        mock.state().history_slots.len(),
        1,
        "SABnzbd history stays while bundle is unsettled"
    );
    let state: String = acquire.db.db().one(
        "SELECT state FROM download_attempts WHERE id = 'bundle-a0'",
        [],
    );
    assert_eq!(state, "cleanup_pending");

    // Once the bundle is cleaned and retry is due, cleanup removes the folder and clears history.
    let bundle = receipt.bundle_id.clone();
    acquire
        .db
        .write("test.bundle_cleaned", move |tx| {
            tx.execute(
                "UPDATE library_publish_journal SET state = 'cleaned' WHERE bundle_id = ?1",
                [bundle.as_str()],
            )?;
            tx.execute(
                "UPDATE download_attempts SET next_retry_at = 0 WHERE id = 'bundle-a0'",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("bundle cleaned");

    acquire.worker.run_once(1).await;
    assert!(!folder.exists(), "job folder removed once bundle settled");
    assert!(complete.join("music").is_dir(), "category folder stays");
    assert!(
        mock.state().history_slots.is_empty(),
        "SABnzbd history cleared once cleaned"
    );
    let state: String = acquire.db.db().one(
        "SELECT state FROM download_attempts WHERE id = 'bundle-a0'",
        [],
    );
    assert_eq!(state, "complete");
}

#[tokio::test]
async fn usenet_cleanup_unheld_copy_failure_preserves_attempt() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, SabnzbdConnection,
    };
    use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, recipe_for_range};
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};

    const TASK: &str = "66666666666666666666666666666666";

    let LandingRig {
        db,
        dir,
        platform,
        library,
        ..
    } = LandingRig::new().await;

    // Lossy-only policy so the FLAC file triggers `Reason::FormatNotListed`.
    platform
        .settings
        .save_blocking(DownloadPolicy {
            quality_min: "low".to_owned(),
            quality_max: "mp3_320".to_owned(),
            quality_recipe: recipe_for_range("low", "mp3_320", &[]),
            ..DownloadPolicy::default()
        })
        .expect("policy saves");

    let complete = dir.join("complete");
    let job_name = format!("droppedneedle-{TASK}-0");
    let folder = complete.join("music").join(&job_name);
    let file = land_file(&folder, "01.flac", "flac_full_01.flac", "Mysterons", 1);
    let rel = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &[length_ms(&file)],
    );

    let acquire = acquire_over(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(Releases(vec![rel]))),
        )),
    );

    // Block holding by placing a regular file where `held_dir` would be created.
    let held_dir = acquire.held.folders().held.clone();
    if held_dir.is_dir() {
        std::fs::remove_dir_all(&held_dir).expect("remove held_dir");
    }
    if let Some(parent) = held_dir.parent() {
        std::fs::create_dir_all(parent).expect("held parent");
    }
    std::fs::write(&held_dir, b"not a directory").expect("poison held_dir");

    let mock = SabnzbdMock::new();
    mock.history_job(
        "SABnzbd_nzo_unheld",
        &job_name,
        "Completed",
        &format!("/data/Downloads/complete/music/{job_name}"),
        1024,
        "",
    );
    let (base, _server) = serve_loopback(mock.router()).await.expect("mock serves");
    platform
        .settings
        .save_secret(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: base,
                api_key: "SABKEY".into(),
                downloads_mount: complete.to_string_lossy().into_owned(),
                ..SabnzbdConnection::default()
            },
            ..DownloadClients::default()
        })
        .await
        .expect("sabnzbd saves");

    let handle = serde_json::to_string(&SourceHandle {
        job_name: job_name.clone(),
        nzo_id: "SABnzbd_nzo_unheld".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    })
    .expect("handle json");
    let now = db.now_unix_f64();
    acquire
        .journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task(TASK, GOOD_GROUP), now)?;
            store.transition_task(TASK, TaskStatus::Downloading, now, None)?;
            store.insert_attempt(
                "unheld-a0",
                TASK,
                "usenet",
                0,
                &job_name,
                &handle,
                AttemptState::InUse,
                now,
            )
        })
        .await
        .expect("seed");

    // Poll sees completion -> spawns landing -> hold copy fails -> attempt must be preserved.
    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;

    let state: String = acquire.db.db().one(
        "SELECT state FROM download_attempts WHERE id = 'unheld-a0'",
        [],
    );
    assert_eq!(
        state, "preserved",
        "attempt must be preserved when copying into held_dir fails"
    );

    // Subsequent cleanup pass must not delete the preserved folder.
    acquire.worker.run_once(2).await;
    assert!(
        folder.join("01.flac").is_file(),
        "downloaded files stay on disk when held copy fails"
    );
    assert_eq!(
        mock.state().history_slots.len(),
        1,
        "SABnzbd history stays while attempt is preserved"
    );
}

/// Fingerprinting spy that records calls and file keys, answering from a
/// per-file map (or an empty map when unconfigured).
struct CountingFingerprints {
    answers: HashMap<String, Vec<String>>,
    calls: std::sync::atomic::AtomicUsize,
    seen: std::sync::Mutex<Vec<Vec<String>>>,
}

impl CountingFingerprints {
    fn new(answers: HashMap<String, Vec<String>>) -> Arc<Self> {
        Arc::new(Self {
            answers,
            calls: std::sync::atomic::AtomicUsize::new(0),
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn seen_files(&self) -> Vec<Vec<String>> {
        self.seen.lock().expect("seen").clone()
    }
}

impl FingerprintSource for CountingFingerprints {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.seen
            .lock()
            .expect("seen")
            .push(files.iter().map(|(id, _)| id.clone()).collect());
        Box::pin(async move {
            Ok(files
                .iter()
                .filter_map(|(id, _)| {
                    self.answers
                        .get(id)
                        .map(|recordings| (id.clone(), recordings.clone()))
                })
                .collect())
        })
    }
}

/// MusicBrainz mock that resolves a map of retired recording MBIDs and records
/// every `canonical_recording` call in order.
struct CountingMerged {
    releases: Releases,
    merges: HashMap<String, String>,
    lookups: std::sync::Mutex<Vec<String>>,
}

impl CountingMerged {
    fn new(releases: Vec<Release>, merges: HashMap<String, String>) -> Arc<Self> {
        Arc::new(Self {
            releases: Releases(releases),
            merges,
            lookups: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn lookups(&self) -> Vec<String> {
        self.lookups.lock().expect("lookups").clone()
    }
}

impl ReleaseSource for CountingMerged {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.releases.search(title, artist)
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.releases.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.lookups.lock().expect("lookups").push(mbid.to_owned());
        let answer = if !is_valid_mbid(mbid) {
            Err(SourceError("not a MusicBrainz id".to_owned()))
        } else if let Some(kept) = self.merges.get(mbid) {
            Ok(Some(kept.clone()))
        } else {
            Ok(Some(mbid.to_owned()))
        };
        Box::pin(async move { answer })
    }
}

#[allow(clippy::too_many_arguments)]
fn tag_file(
    dir: &Path,
    name: &str,
    fixture_name: &str,
    artist: &str,
    album: &str,
    title: &str,
    track: u32,
    year: Option<&str>,
    isrcs: &[&str],
) -> PathBuf {
    std::fs::create_dir_all(dir).expect("download dir");
    let path = dir.join(name);
    std::fs::copy(fixture(fixture_name), &path).expect("copy fixture");
    let mut edits = vec![
        TagEdit::new(TagField::Title, vec![title.to_owned()]),
        TagEdit::new(TagField::Artist, vec![artist.to_owned()]),
        TagEdit::new(TagField::AlbumArtist, vec![artist.to_owned()]),
        TagEdit::new(TagField::Album, vec![album.to_owned()]),
        TagEdit::new(TagField::TrackNumber, vec![track.to_string()]),
        TagEdit::new(TagField::DiscNumber, vec!["1".to_owned()]),
        TagEdit::new(
            TagField::Isrc,
            isrcs.iter().map(|value| (*value).to_owned()).collect(),
        ),
    ];
    if let Some(year) = year {
        edits.push(TagEdit::new(TagField::Date, vec![year.to_owned()]));
    }
    for field in [
        TagField::MusicBrainzRecordingId,
        TagField::MusicBrainzReleaseTrackId,
        TagField::MusicBrainzReleaseId,
        TagField::MusicBrainzReleaseGroupId,
    ] {
        edits.push(TagEdit::new(field, Vec::new()));
    }
    save_tags(&path, &edits).expect("tags save");
    path
}

async fn land_credit_case(
    task_id: &str,
    artist_name: &str,
    album_title: &str,
    track_recording: Option<(&str, &str)>,
    files_fn: impl FnOnce(&Path) -> Vec<PathBuf>,
    source_fn: impl FnOnce(&[Option<u64>]) -> Arc<dyn ReleaseSource>,
    fingerprints: Option<Arc<dyn FingerprintSource>>,
) -> (droppedneedle_acquire::AcquireSetup, PathBuf, Grounds) {
    let mut builder = LandingRig::builder();
    if let Some(fingerprints) = fingerprints {
        builder = builder.fingerprints(fingerprints);
    }
    let rig = builder.build().await;
    save_policy(&rig.platform.settings, |policy| {
        policy.quality_min = "low".to_owned();
        policy.quality_max = "lossless".to_owned();
        policy.quality_recipe = droppedneedle_kernel::runtime_config::sections::recipe_for_range(
            "low",
            "lossless",
            &[],
        );
    });
    let files = files_fn(&rig.downloads);
    let lengths: Vec<Option<u64>> = files.iter().map(|path| length_ms(path)).collect();
    let releases = source_fn(&lengths);
    let (acquire, _fixed) = rig.serving(releases);
    let LandingRig {
        db,
        platform,
        music,
        downloads: downloads_dir,
        ..
    } = rig;
    let task = NewTask {
        artist_name: artist_name.to_owned(),
        album_title: album_title.to_owned(),
        ..new_task(task_id, GOOD_GROUP)
    };
    let id = task_id.to_owned();
    let track_info = track_recording.map(|(rec, title)| (rec.to_owned(), title.to_owned()));
    acquire
        .journal
        .run("test.seed", move |store| match track_info {
            Some((rec, title)) => {
                store.insert_track_task(&task, &rec, 1.0)?;
                let details = droppedneedle_acquire::downloads::store::TaskDetails {
                    track_title: Some(title),
                    ..Default::default()
                };
                store.set_task_details(&id, &details, 1.0)
            }
            None => store.insert_task(&task, 1.0),
        })
        .await
        .expect("task");
    let row = acquire.journal.read_task(task_id).await.unwrap().unwrap();
    let landed = Landed {
        mounts: vec![downloads_dir.into()],
        files: files.into_iter().map(Reported::path).collect(),
    };
    acquire.landing.land(&row, None, landed, false).await;
    (acquire, music, (platform, db))
}

fn check_note(
    acquire: &droppedneedle_acquire::AcquireSetup,
    task_id: &str,
    spec: &str,
) -> Option<String> {
    let raw: String = acquire.db.db().one(
        "SELECT checks_json FROM download_import_decisions WHERE task_id = ?1 \
         ORDER BY decided_at DESC LIMIT 1",
        rusqlite::params![task_id],
    );
    let checks: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("checks json");
    checks
        .into_iter()
        .find(|entry| entry["spec"].as_str() == Some(spec))
        .and_then(|entry| entry["note"].as_str().map(str::to_owned))
}

#[tokio::test]
async fn artist_credit_mismatch_confirms_by_isrc_or_acoustid() {
    let rec_watchtower = "6d0b7a1e-0000-4000-8000-000000000009";
    let rec_intro = "6d0b7a1e-0000-4000-8000-000000000008";
    let hendrix_release = |lengths: &[Option<u64>], watchtower_isrcs: &[&str], gap_ms: u64| {
        let mut rel = release(
            GOOD_RELEASE,
            GOOD_GROUP,
            &["And the Gods Made Love", "All Along the Watchtower"],
            &[lengths[0], lengths[0].map(|ms| ms + gap_ms)],
        );
        rel.title = "Electric Ladyland".to_owned();
        rel.date = Some("1968-10-16".to_owned());
        rel.artists[0].name = "The Jimi Hendrix Experience".to_owned();
        rel.tracks[0].recording_id = rec_intro.to_owned();
        rel.tracks[0].position = 1;
        rel.tracks[0].absolute_position = 1;
        rel.tracks[0].isrcs = vec!["USQX90900099".to_owned()];
        rel.tracks[1].recording_id = rec_watchtower.to_owned();
        rel.tracks[1].position = 6;
        rel.tracks[1].absolute_position = 6;
        rel.tracks[1].isrcs = watchtower_isrcs.iter().map(|s| (*s).to_owned()).collect();
        rel
    };

    // 1. Single-track download tagged "Jimi Hendrix" / "Electric Ladyland (Remastered)"
    // with reissue year 2010, 1s length gap, and matching ISRC imports cleanly with
    // a close_album_match note and 0 AcoustID calls (no AcoustID key needed).
    let case = "isrc proof with reissue year and remaster suffix";
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-isrc",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("hendrix"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "Jimi Hendrix",
                "Electric Ladyland (50th Anniversary Deluxe Edition)",
                "All Along the Watchtower",
                6,
                Some("2010"),
                &["US-QX9-09-00001"],
            )]
        },
        |lengths| {
            Arc::new(Releases(vec![hendrix_release(
                lengths,
                &["USQX90900001"],
                1_000,
            )]))
        },
        None,
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-isrc"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "flac").len(), 1, "{case}");
    assert!(
        check_note(&acquire, "t-credit-isrc", "close_album_match")
            .as_deref()
            .is_some_and(|note| note.contains("ISRC")),
        "{case}"
    );

    // 2. Same download without ISRCs using unmeasured-duration MP3 confirms via
    // AcoustID + merged recording MBID in 1 AcoustID call total (reused by intake).
    let case = "acoustid merged recording on unmeasured mp3";
    let fp_merged_mp3 =
        CountingFingerprints::new(HashMap::from([("0".to_owned(), vec![RETIRED.to_owned()])]));
    let mut mb_merged_mp3: Option<Arc<CountingMerged>> = None;
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-acoustid-mp3",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("hendrix-mp3"),
                "06 - All Along the Watchtower.mp3",
                "mp3_vbr_no_xing.mp3",
                "Jimi Hendrix",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &[],
            )]
        },
        |lengths| {
            let rel = hendrix_release(lengths, &[], 1_000);
            let source = CountingMerged::new(
                vec![rel],
                HashMap::from([(RETIRED.to_owned(), rec_watchtower.to_owned())]),
            );
            mb_merged_mp3 = Some(source.clone());
            source
        },
        Some(fp_merged_mp3.clone()),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-acoustid-mp3"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "mp3").len(), 1, "{case}");
    assert_eq!(
        fp_merged_mp3.calls(),
        1,
        "{case}: AcoustID must be called only once and reused by intake"
    );
    assert!(
        check_note(&acquire, "t-credit-acoustid-mp3", "close_album_match")
            .as_deref()
            .is_some_and(|note| note.contains("AcoustID")),
        "{case}"
    );
    assert_eq!(
        mb_merged_mp3.expect("source").lookups(),
        vec![RETIRED.to_owned()],
        "{case}"
    );

    // 3. Same merged-ID path with a 5s duration gap (> 3s SAME_MASTER_SECS,
    // <= 10s LENGTH_GRACE_SECS): Some(proof) prevents false FingerprintMismatch.
    let case = "acoustid merged recording with >3s gap";
    let fp_gap =
        CountingFingerprints::new(HashMap::from([("0".to_owned(), vec![RETIRED.to_owned()])]));
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-acoustid-gap",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("hendrix-gap"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "Jimi Hendrix",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &[],
            )]
        },
        |lengths| {
            let rel = hendrix_release(lengths, &[], 5_000);
            CountingMerged::new(
                vec![rel],
                HashMap::from([(RETIRED.to_owned(), rec_watchtower.to_owned())]),
            )
        },
        Some(fp_gap.clone()),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-acoustid-gap"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "flac").len(), 1, "{case}");
    assert_eq!(fp_gap.calls(), 1, "{case}");

    // 4. Tribute band stays held as WeakMatch even with copied ISRCs and AcoustID,
    // and never calls AcoustID.
    let case = "tribute band stays held with copied isrc";
    let fp_tribute = CountingFingerprints::new(HashMap::from([(
        "0".to_owned(),
        vec![rec_watchtower.to_owned()],
    )]));
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-tribute",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("tribute"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "The Jimi Hendrix Tribute Band",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &["USQX90900001"],
            )]
        },
        |lengths| {
            Arc::new(Releases(vec![hendrix_release(
                lengths,
                &["USQX90900001"],
                1_000,
            )]))
        },
        Some(fp_tribute.clone()),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-tribute"),
        vec![("held".to_owned(), Some("weak_match".to_owned()))],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");
    assert_eq!(
        fp_tribute.calls(),
        0,
        "{case}: tribute must not query AcoustID"
    );

    // 5. Wrong recording from AcoustID and unconfigured AcoustID both stay held as WeakMatch.
    let case = "wrong recording heard";
    let fp_wrong = CountingFingerprints::new(HashMap::from([(
        "0".to_owned(),
        vec!["fe000616-c72c-43d4-8cba-a4083e99636b".to_owned()],
    )]));
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-wrong-audio",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("wrong-audio"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "Jimi Hendrix",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &[],
            )]
        },
        |lengths| Arc::new(Releases(vec![hendrix_release(lengths, &[], 1_000)])),
        Some(fp_wrong),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-wrong-audio"),
        vec![("held".to_owned(), Some("weak_match".to_owned()))],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");

    let case = "unconfigured acoustid stays held";
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-no-acoustid",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("no-acoustid"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "Jimi Hendrix",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &[],
            )]
        },
        |lengths| Arc::new(Releases(vec![hendrix_release(lengths, &[], 1_000)])),
        None,
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-no-acoustid"),
        vec![("held".to_owned(), Some("weak_match".to_owned()))],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");

    // 6. AcoustID outage defers with acoustid_unavailable.
    let case = "acoustid outage defers";
    let outage = Outage::new(AcoustIdUnavailable::Unreachable);
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-outage",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            vec![tag_file(
                &downloads.join("outage"),
                "06 - All Along the Watchtower.flac",
                "flac_full_01.flac",
                "Jimi Hendrix",
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some("1968"),
                &[],
            )]
        },
        |lengths| Arc::new(Releases(vec![hendrix_release(lengths, &[], 1_000)])),
        Some(outage),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-outage"),
        vec![(
            "deferred".to_owned(),
            Some("acoustid_unavailable".to_owned())
        )],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");

    // 7. Multi-file track download: extra file with matching ISRC/AcoustID cannot
    // vouch for unverified requested file, and AcoustID only fingerprints the requested file.
    let case = "multi-file track download scopes fingerprinting to requested file";
    let fp_multi = CountingFingerprints::new(HashMap::from([
        ("0".to_owned(), vec![rec_intro.to_owned()]),
        (
            "1".to_owned(),
            vec!["fe000616-c72c-43d4-8cba-a4083e99636b".to_owned()],
        ),
    ]));
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-multi-track",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some((rec_watchtower, "All Along the Watchtower")),
        |downloads| {
            let folder = downloads.join("multi");
            vec![
                tag_file(
                    &folder,
                    "01 - And the Gods Made Love.flac",
                    "flac_full_01.flac",
                    "Jimi Hendrix",
                    "Electric Ladyland",
                    "And the Gods Made Love",
                    1,
                    Some("1968"),
                    &["USQX90900099"],
                ),
                tag_file(
                    &folder,
                    "06 - All Along the Watchtower.flac",
                    "flac_full_02.flac",
                    "Jimi Hendrix",
                    "Electric Ladyland",
                    "All Along the Watchtower",
                    6,
                    Some("1968"),
                    &[],
                ),
            ]
        },
        |lengths| {
            let mut rel = hendrix_release(lengths, &[], 0);
            rel.tracks[1].length_ms = lengths[1];
            Arc::new(Releases(vec![rel]))
        },
        Some(fp_multi.clone()),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-multi-track"),
        vec![("held".to_owned(), Some("weak_match".to_owned()))],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");
    assert_eq!(
        fp_multi.seen_files(),
        vec![vec!["1".to_owned()]],
        "{case}: only the requested file (index 1) may be fingerprinted"
    );

    // 8. heard_through_merges skips already-matched pairs and respects the 15-lookup cap.
    let case = "merge lookups skip already-matched pairs and cap at 15";
    let track_count = 22usize;
    let titles: Vec<String> = (1..=track_count)
        .map(|n| format!("Track Number {n:02}"))
        .collect();
    let wanted_ids: Vec<String> = (1..=track_count)
        .map(|n| format!("6d0b7a1e-0000-4000-8000-0000000100{n:02}"))
        .collect();
    let retired_ids: Vec<String> = (1..=track_count)
        .map(|n| format!("6d0b7a1e-0000-4000-8000-0000000200{n:02}"))
        .collect();
    let extra_on_matched = "6d0b7a1e-0000-4000-8000-000000090001";
    let mut answers = HashMap::new();
    let mut merges = HashMap::new();
    for i in 0..track_count {
        if i < 3 {
            answers.insert(
                i.to_string(),
                vec![wanted_ids[i].clone(), extra_on_matched.to_owned()],
            );
        } else {
            answers.insert(i.to_string(), vec![retired_ids[i].clone()]);
            merges.insert(retired_ids[i].clone(), wanted_ids[i].clone());
        }
    }
    let fp_cap = CountingFingerprints::new(answers);
    let mut mb_cap: Option<Arc<CountingMerged>> = None;
    let titles_for_files = titles.clone();
    let titles_for_release = titles.clone();
    let wanted_for_release = wanted_ids.clone();
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-merge-cap",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        None,
        |downloads| {
            let folder = downloads.join("cap-album");
            titles_for_files
                .iter()
                .enumerate()
                .map(|(i, title)| {
                    tag_file(
                        &folder,
                        &format!("{:02} - {title}.flac", i + 1),
                        "flac_full_01.flac",
                        "Jimi Hendrix",
                        "Electric Ladyland",
                        title,
                        (i + 1) as u32,
                        Some("1968"),
                        &[],
                    )
                })
                .collect()
        },
        |lengths| {
            let refs: Vec<&str> = titles_for_release.iter().map(String::as_str).collect();
            let mut rel = release(GOOD_RELEASE, GOOD_GROUP, &refs, lengths);
            rel.title = "Electric Ladyland".to_owned();
            rel.date = Some("1968-10-16".to_owned());
            rel.artists[0].name = "The Jimi Hendrix Experience".to_owned();
            for (track, rec) in rel.tracks.iter_mut().zip(&wanted_for_release) {
                track.recording_id = rec.clone();
            }
            let source = CountingMerged::new(vec![rel], merges);
            mb_cap = Some(source.clone());
            source
        },
        Some(fp_cap),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-merge-cap"),
        vec![("imported".to_owned(), None)],
        "{case}"
    );
    assert_eq!(files_under(&music, "flac").len(), track_count, "{case}");
    let lookups = mb_cap.expect("source").lookups();
    assert_eq!(
        lookups.len(),
        15,
        "{case}: must cap canonical_recording lookups at 15, got {lookups:?}"
    );
    assert!(
        !lookups.contains(&extra_on_matched.to_owned())
            && wanted_ids[..3].iter().all(|id| !lookups.contains(id)),
        "{case}: already-matched pairs must be skipped: {lookups:?}"
    );

    // 9. heard_through_merges stops early once strict majority becomes impossible.
    let case = "merge lookups stop early when strict majority becomes impossible";
    let early_titles = ["One", "Two", "Three", "Four"];
    let mut early_answers = HashMap::new();
    for i in 0..4 {
        early_answers.insert(
            i.to_string(),
            vec![format!("6d0b7a1e-0000-4000-8000-00000003000{i}")],
        );
    }
    let fp_early = CountingFingerprints::new(early_answers);
    let mut mb_early: Option<Arc<CountingMerged>> = None;
    let (acquire, music, _grounds) = land_credit_case(
        "t-credit-early-stop",
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        None,
        |downloads| {
            let folder = downloads.join("early-album");
            early_titles
                .iter()
                .enumerate()
                .map(|(i, title)| {
                    tag_file(
                        &folder,
                        &format!("{:02} - {title}.flac", i + 1),
                        "flac_full_01.flac",
                        "Jimi Hendrix",
                        "Electric Ladyland",
                        title,
                        (i + 1) as u32,
                        Some("1968"),
                        &[],
                    )
                })
                .collect()
        },
        |lengths| {
            let mut rel = release(GOOD_RELEASE, GOOD_GROUP, &early_titles, lengths);
            rel.title = "Electric Ladyland".to_owned();
            rel.date = Some("1968-10-16".to_owned());
            rel.artists[0].name = "The Jimi Hendrix Experience".to_owned();
            let source = CountingMerged::new(vec![rel], HashMap::new());
            mb_early = Some(source.clone());
            source
        },
        Some(fp_early),
    )
    .await;
    assert_eq!(
        decisions(&acquire, "t-credit-early-stop"),
        vec![("held".to_owned(), Some("weak_match".to_owned()))],
        "{case}"
    );
    assert!(files_under(&music, "flac").is_empty(), "{case}");
    let early_lookups = mb_early.expect("source").lookups();
    assert_eq!(
        early_lookups.len(),
        2,
        "{case}: after 2 non-matches out of 4, strict majority is impossible: {early_lookups:?}"
    );
}

#[tokio::test]
async fn processing_task_never_repolls_slskd_and_scopes_landing_waits_by_attempt() {
    use crate::common::bundles::{closed_catalog, idle_host, quiet_ticks};
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

    let mock = MockSlskd::start().await.expect("mock starts");
    // Outage::Refused spends landing waits on every pass.
    let outage = Outage::new(AcoustIdUnavailable::Refused);
    let LandingRig {
        db,
        dir,
        platform,
        library,
        ..
    } = LandingRig::builder()
        .fingerprints(outage.clone())
        .build()
        .await;
    let config = platform.settings.clone();

    let slskd_downloads = dir.join("slskd");
    let album_dir = slskd_downloads.join("Dummy");
    let track_file = land_file(
        &album_dir,
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let file_size = std::fs::metadata(&track_file).expect("meta").len() as i64;
    let lengths = vec![length_ms(&track_file)];
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons"],
        &lengths,
    )]));

    config
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&config);

    let remote = r"@@music\Dummy\01 - Mysterons.flac".to_owned();
    mock.inject_transfer(
        "peer",
        &remote,
        file_size,
        "Completed, Succeeded",
        None,
        None,
    );

    let catalog = closed_catalog(db.db()).await;
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(releases.clone()),
        )),
        config.live(),
        dir.join("held"),
        config.live(),
        config.live(),
    ));
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        catalog,
    ));
    let build_worker = |landing: Arc<LandingService>, journal: Arc<Journal>| {
        crate::common::acquire::worker_with(
            &platform,
            idle_host(&platform, library.core.clone()),
            journal,
            &config,
            slskd_downloads.clone(),
            targets.clone(),
            landing,
            Arc::new(droppedneedle_providers::health::ServiceHealth::new()),
            droppedneedle_kernel::events::EventHub::new(),
        )
    };
    let worker = build_worker(landing.clone(), journal.clone());

    let handle = SourceHandle {
        username: "peer".to_owned(),
        filenames: vec![remote.clone()],
        sizes: vec![file_size],
        job_name: "slskd-proc-0".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_json = serde_json::to_string(&handle).expect("handle");
    journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task("t-proc", GOOD_GROUP), 1.0)?;
            store.transition_task("t-proc", TaskStatus::Downloading, 1.0, None)?;
            store.insert_attempt(
                "t-proc-a0",
                "t-proc",
                "soulseek",
                0,
                "slskd-proc-0",
                &handle_json,
                AttemptState::Acquiring,
                1.0,
            )
        })
        .await
        .expect("seed");

    // Pass 1: polls slskd once, transitions attempt Acquiring -> InUse and task -> Processing,
    // starts landing which defers once on AcoustIdUnavailable::Refused.
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    let task = journal.read_task("t-proc").await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Processing);
    let attempts = journal.read_attempts("t-proc").await.unwrap();
    assert_eq!(
        attempts[0].state,
        AttemptState::InUse,
        "start_landing must move attempt to InUse"
    );
    let reqs_after_pass1 = mock.statuses().requests();
    assert!(reqs_after_pass1 >= 1, "first pass polled slskd");

    // Pass 2: task is Processing -> MUST resume landing without polling slskd again!
    worker.run_once(2).await;
    worker.wait_for_landings().await;
    assert_eq!(
        mock.statuses().requests(),
        reqs_after_pass1,
        "Processing task must never re-poll slskd"
    );

    // Disabling slskd leaves the Processing task alone (never requeued to Queued).
    config
        .save_secret_blocking(SlskdConnection {
            enabled: false,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd disables");
    worker.run_once(20).await;
    worker.wait_for_landings().await;
    assert_eq!(
        journal.read_task("t-proc").await.unwrap().unwrap().status,
        TaskStatus::Processing,
        "absent source adapter must leave Processing task in Processing"
    );
    config
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd re-enables");

    // Non-wait deferrals must spend ZERO waits across restarts: insert several outage/busy rows.
    journal
        .run("test.nonwait", |store| {
            for (reason, detail) in [
                (Reason::JournalUnreadable, "busy"),
                (Reason::LibraryFolderMissing, "gone"),
                (Reason::LibraryOff, "off"),
                (
                    Reason::AcoustidUnavailable,
                    &AcoustIdUnavailable::Unreachable.to_string(),
                ),
            ] {
                store.record_import_decision(&ImportDecisionRow {
                    task_id: "t-proc".to_owned(),
                    attempt_id: Some("t-proc-a0".to_owned()),
                    outcome: ImportOutcome::Deferred,
                    reason_code: Some(reason),
                    detail: Some(detail.to_owned()),
                    release_mbid: None,
                    distance: None,
                    files_total: 1,
                    files_imported: 0,
                    files_held: 0,
                    checks_json: "[]".to_owned(),
                    missing_positions: "[]".to_owned(),
                    decided_at: 2.0,
                })?;
            }
            Ok(())
        })
        .await
        .expect("non-wait rows");

    // Simulate restart with a fresh DownloadWorker (empty in-memory landing_waits).
    // 2 Refused rows are already in DB; 7 more passes reach 9 (still Processing), 8th reaches 10 (Failed).
    let restarted = build_worker(landing.clone(), journal.clone());
    for pass in 3..=9 {
        restarted.run_once(pass).await;
        restarted.wait_for_landings().await;
        let t = journal.read_task("t-proc").await.unwrap().unwrap();
        assert_eq!(
            t.status,
            TaskStatus::Processing,
            "pass {pass}: non-wait rows must not count; Refused waits persist across restart"
        );
    }
    restarted.run_once(10).await;
    restarted.wait_for_landings().await;
    let final_task = journal.read_task("t-proc").await.unwrap().unwrap();
    assert_eq!(
        final_task.status,
        TaskStatus::Failed,
        "10th total Refused wait across restart settles as Failed"
    );
    assert_eq!(
        mock.statuses().requests(),
        reqs_after_pass1,
        "slskd was never polled during any Processing resume pass"
    );
}

#[tokio::test]
async fn partial_audio_soulseek_batch_lands_completed_tracks_and_refills_missing() {
    use crate::common::bundles::{closed_catalog, idle_host, quiet_ticks};
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_acquire::target::Targets;
    use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack};
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

    let mock = MockSlskd::start().await.expect("mock starts");
    let LandingRig {
        db,
        dir,
        platform,
        library,
        music,
        ..
    } = LandingRig::new().await;
    let config = platform.settings.clone();

    let slskd_downloads = dir.join("slskd");
    let album_dir = slskd_downloads.join("Dummy");
    let t1 = land_file(
        &album_dir,
        "01 - Mysterons.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let t2 = land_file(
        &album_dir,
        "02 - Sour Times.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    // Track 3 exists only for length measurement, not on disk for peer-1!
    let scratch_t3 = land_file(
        &dir.join("tmp"),
        "03 - Strangers.flac",
        "flac_full_01.flac",
        "Strangers",
        3,
    );
    let s1 = std::fs::metadata(&t1).expect("s1").len() as i64;
    let s2 = std::fs::metadata(&t2).expect("s2").len() as i64;
    let s3 = std::fs::metadata(&scratch_t3).expect("s3").len() as i64;
    let lengths = vec![length_ms(&t1), length_ms(&t2), length_ms(&scratch_t3)];
    let rel = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times", "Strangers"],
        &lengths,
    );
    let releases: Arc<dyn ReleaseSource> = Arc::new(Releases(vec![rel]));

    config
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&config);

    let r1 = r"@@music\Dummy\01 - Mysterons.flac".to_owned();
    let r2 = r"@@music\Dummy\02 - Sour Times.flac".to_owned();
    let r3 = r"@@music\Dummy\03 - Strangers.flac".to_owned();
    // 2/3 FLACs succeed, 1 errors -> partial terminal batch!
    mock.inject_transfer("peer-partial", &r1, s1, "Completed, Succeeded", None, None);
    mock.inject_transfer("peer-partial", &r2, s2, "Completed, Succeeded", None, None);
    mock.inject_transfer_progress("peer-partial", &r3, s3, 0, "Completed, Errored", None, None);

    // Peer-2 holds all 3 tracks so Attempt 2 should refill ONLY Track 3.
    let p2_r1 = r"@@p2\Dummy\01 - Mysterons.flac".to_owned();
    let p2_r2 = r"@@p2\Dummy\02 - Sour Times.flac".to_owned();
    let p2_r3 = r"@@p2\Dummy\03 - Strangers.flac".to_owned();
    mock.script_responses(vec![serde_json::json!({
        "username": "peer-refill",
        "hasFreeUploadSlot": true,
        "uploadSpeed": 1_000_000,
        "queueLength": 0,
        "fileCount": 3,
        "lockedFileCount": 0,
        "files": [
            {"filename": p2_r1, "size": s1, "extension": "flac", "length": lengths[0].unwrap_or(1000) as f64 / 1000.0, "bitDepth": 16, "sampleRate": 44100, "code": 1, "isLocked": false},
            {"filename": p2_r2, "size": s2, "extension": "flac", "length": lengths[1].unwrap_or(1000) as f64 / 1000.0, "bitDepth": 16, "sampleRate": 44100, "code": 1, "isLocked": false},
            {"filename": p2_r3, "size": s3, "extension": "flac", "length": lengths[2].unwrap_or(1000) as f64 / 1000.0, "bitDepth": 16, "sampleRate": 44100, "code": 1, "isLocked": false}
        ],
        "lockedFiles": [],
        "token": 1
    })]);
    mock.queue_enqueued(true);

    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let mut fixed_albums = crate::common::acquire::FixedAlbums::default();
    fixed_albums.releases.insert(
        GOOD_RELEASE.to_owned(),
        AlbumRelease {
            id: GOOD_RELEASE.to_owned(),
            release_group_mbid: GOOD_GROUP.to_owned(),
            title: "Dummy".to_owned(),
            artist: "Portishead".to_owned(),
            various_artists: false,
            year: Some(1994),
            barcode: None,
            tracks: vec![
                AlbumTrack {
                    disc: 1,
                    position: 1,
                    title: "Mysterons".to_owned(),
                    duration_seconds: lengths[0].map(|m| m as f64 / 1000.0),
                    recording_mbid: format!("{}8", &GOOD_GROUP[..GOOD_GROUP.len() - 1]),
                    release_track_mbid: format!("{}8", &GOOD_RELEASE[..GOOD_RELEASE.len() - 1]),
                    isrcs: Vec::new(),
                },
                AlbumTrack {
                    disc: 1,
                    position: 2,
                    title: "Sour Times".to_owned(),
                    duration_seconds: lengths[1].map(|m| m as f64 / 1000.0),
                    recording_mbid: format!("{}9", &GOOD_GROUP[..GOOD_GROUP.len() - 1]),
                    release_track_mbid: format!("{}9", &GOOD_RELEASE[..GOOD_RELEASE.len() - 1]),
                    isrcs: Vec::new(),
                },
                AlbumTrack {
                    disc: 1,
                    position: 3,
                    title: "Strangers".to_owned(),
                    duration_seconds: lengths[2].map(|m| m as f64 / 1000.0),
                    recording_mbid: format!("{}a", &GOOD_GROUP[..GOOD_GROUP.len() - 1]),
                    release_track_mbid: format!("{}a", &GOOD_RELEASE[..GOOD_RELEASE.len() - 1]),
                    isrcs: Vec::new(),
                },
            ],
        },
    );

    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(fixed_albums),
        closed_catalog(db.db()).await,
    ));
    let landing = Arc::new(LandingService::new(
        journal.clone(),
        Arc::new(LibraryLanding::new(&library, every_priority(releases))),
        config.live(),
        dir.join("held"),
        config.live(),
        config.live(),
    ));
    let worker = crate::common::acquire::worker_with(
        &platform,
        idle_host(&platform, library.core.clone()),
        journal.clone(),
        &config,
        slskd_downloads.clone(),
        targets,
        landing,
        Arc::new(droppedneedle_providers::health::ServiceHealth::new()),
        droppedneedle_kernel::events::EventHub::new(),
    );

    let handle = SourceHandle {
        username: "peer-partial".to_owned(),
        filenames: vec![r1, r2, r3],
        sizes: vec![s1, s2, s3],
        job_name: "slskd-partial-0".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_json = serde_json::to_string(&handle).expect("encode");
    journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task("t-partial", GOOD_GROUP), 1.0)?;
            store.set_task_plan(
                "t-partial",
                &droppedneedle_acquire::downloads::TaskPlan {
                    release_mbid: Some(GOOD_RELEASE.to_owned()),
                    ..Default::default()
                },
                1.0,
            )?;
            store.transition_task("t-partial", TaskStatus::Downloading, 1.0, None)?;
            store.insert_attempt(
                "t-partial-a0",
                "t-partial",
                "soulseek",
                0,
                "slskd-partial-0",
                &handle_json,
                AttemptState::Acquiring,
                1.0,
            )
        })
        .await
        .expect("seed");

    // Pass 1: partial audio batch starts landing instead of discarding!
    worker.run_once(1).await;
    worker.wait_for_landings().await;
    assert_eq!(
        files_under(&music, "flac").len(),
        2,
        "2 completed FLAC tracks must be imported into library"
    );

    // Pass 2: failover enqueues peer-refill requesting ONLY Track 3!
    worker.run_once(2).await;
    let attempts = journal.read_attempts("t-partial").await.unwrap();
    assert_eq!(attempts.len(), 2, "refill attempt enqueued");
    let handle2_json = journal
        .read_attempt_handle(&attempts[1].id)
        .await
        .unwrap()
        .expect("handle 2");
    let handle2: SourceHandle = serde_json::from_str(&handle2_json).expect("decode");
    assert_eq!(handle2.username, "peer-refill");
    assert_eq!(
        handle2.filenames,
        vec![p2_r3],
        "Attempt 2 must request only missing Track 3"
    );
}

#[tokio::test]
async fn pinned_digital_accepts_and_retags_picard_us_cd_with_matching_recordings() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_library::tags::save::read_document;

    let lengths = fixture_lengths();
    // Scenario 90 (fresh pinned download) & Scenario 91 (Manual upgrade).
    let make_pair = |scenario: u16| -> (Release, Release) {
        let mut digital = edition(scenario, 0, 1, &[&[0, 1]], &lengths);
        digital.old_ids = vec![mb(scenario, 2, 99)];
        digital.barcode = None;
        digital.catalog_numbers = Vec::new();
        digital.labels = Vec::new();
        digital.country = None;
        digital.media[0].format = Some("Digital Media".to_owned());

        let mut us_cd = edition(scenario, 0, 2, &[&[0, 1]], &lengths);
        us_cd.barcode = Some("0123456789012".to_owned());
        us_cd.catalog_numbers = vec!["EPIC-001".to_owned()];
        us_cd.labels = vec!["Epic".to_owned()];
        us_cd.country = Some("US".to_owned());
        us_cd.media[0].format = Some("CD".to_owned());
        (digital, us_cd)
    };
    let (digital, us_cd) = make_pair(90);
    let (digital_up, us_cd_up) = make_pair(91);

    let rig = join_rig(vec![
        digital.clone(),
        us_cd.clone(),
        digital_up.clone(),
        us_cd_up.clone(),
    ])
    .await;

    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let write_us_cd_files = |dir: &Path, release: &Release| -> Vec<PathBuf> {
        std::fs::create_dir_all(dir).expect("download dir");
        release
            .tracks
            .iter()
            .enumerate()
            .map(|(idx, track)| {
                let path = dir.join(format!("0{} - {}.flac", idx + 1, track.title));
                std::fs::copy(fixture(FIXTURES[idx]), &path).expect("copy fixture");
                save_tags(
                    &path,
                    &[
                        tag(TagField::Title, &track.title),
                        tag(TagField::Artist, "Portishead"),
                        tag(TagField::AlbumArtist, "Portishead"),
                        tag(TagField::Album, &release.title),
                        tag(TagField::TrackNumber, &track.position.to_string()),
                        tag(TagField::DiscNumber, &track.disc.to_string()),
                        tag(TagField::MusicBrainzReleaseId, &release.id),
                        tag(
                            TagField::MusicBrainzReleaseGroupId,
                            &release.release_group_id,
                        ),
                        tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                        tag(TagField::MusicBrainzReleaseTrackId, &track.id),
                        tag(TagField::Barcode, "0123456789012"),
                        tag(TagField::CatalogNumber, "EPIC-001"),
                        tag(TagField::Label, "Epic"),
                        tag(TagField::ReleaseCountry, "US"),
                        tag(TagField::Media, "CD"),
                    ],
                )
                .expect("write cd tags");
                path
            })
            .collect()
    };

    // Part A: Fresh pinned Digital download (pinned via uppercase redirected MBID)
    // receiving Picard-tagged US CD with matching recordings -> accepted, retagged
    // to Digital, stale CD tags cleared, album_identity sealed to Digital.
    let files_a = write_us_cd_files(&rig.downloads.join("retag-a"), &us_cd);
    let task_a = NewTask {
        album_title: digital.title.clone(),
        origin: "user".to_owned(),
        ..new_task("t-retag-a", &digital.release_group_id)
    };
    let redirected_upper = digital.old_ids[0].to_ascii_uppercase();
    let details_a = TaskDetails {
        release_mbid: Some(redirected_upper.clone()),
        ..Default::default()
    };
    let plan_a = TaskPlan {
        release_mbid: Some(redirected_upper),
        edition_mode: Some(EditionMode::Pinned),
        ..TaskPlan::default()
    };
    rig.acquire
        .journal
        .run("test.seed_a", move |store| {
            store.insert_task(&task_a, 1.0)?;
            store.set_task_details("t-retag-a", &details_a, 1.0)?;
            store.set_task_plan("t-retag-a", &plan_a, 1.0)
        })
        .await
        .expect("seed a");
    let row_a = rig.task("t-retag-a").await;
    let report_a = rig
        .acquire
        .landing
        .land(
            &row_a,
            None,
            Landed {
                mounts: vec![rig.downloads.clone().into()],
                files: files_a.into_iter().map(Reported::path).collect(),
            },
            false,
        )
        .await;
    assert_eq!(
        report_a.result,
        LandingResult::Imported { complete: true },
        "equivalent US CD must import for pinned Digital edition: {report_a:?}"
    );
    let imported_a = files_under(&rig.music, "flac");
    assert_eq!(imported_a.len(), 2, "both tracks imported");
    for path in &imported_a {
        let doc = read_document(track_file(path)).expect("read imported tags");
        assert_eq!(
            doc.values.get(&TagField::MusicBrainzReleaseId),
            Some(&vec![digital.id.clone()]),
            "release MBID must be rewritten to pinned Digital release"
        );
        assert_eq!(
            doc.values.get(&TagField::Barcode),
            None,
            "stale CD BARCODE must be cleared when absent on Digital"
        );
        assert_eq!(
            doc.values.get(&TagField::CatalogNumber),
            None,
            "stale CD CATALOGNUMBER must be cleared when absent on Digital"
        );
        assert_eq!(
            doc.values.get(&TagField::Label),
            None,
            "stale CD LABEL must be cleared when absent on Digital"
        );
        assert_eq!(
            doc.values.get(&TagField::ReleaseCountry),
            None,
            "stale CD RELEASECOUNTRY must be cleared when absent on Digital"
        );
        assert_eq!(
            doc.values.get(&TagField::Media),
            Some(&vec!["Digital Media".to_owned()]),
            "MEDIA must be rewritten to Digital Media"
        );
    }
    let sealed_a: (Option<String>, String) = rig.acquire.db.db().row(
        "SELECT release_mbid, decision_source FROM local_album_external_identities \
         WHERE release_group_mbid = ?1",
        rusqlite::params![&digital.release_group_id],
    );
    assert_eq!(sealed_a.0.as_deref(), Some(digital.id.as_str()));

    // Part B: Settled-release Upgrade of a Manual library copy (MP3 on Digital)
    // receiving lossless FLAC US CD pressing -> replaces old MP3s cleanly and
    // preserves Manual identity on Digital with zero orphaned tracks.
    let folder_b = "Portishead/Dummy 91/";
    rig.plant_from(
        &format!("{folder_b}01 - Mysterons.mp3"),
        "mp3_full_01.mp3",
        0,
        &digital_up,
    );
    rig.plant_from(
        &format!("{folder_b}02 - Sour Times.mp3"),
        "mp3_full_01.mp3",
        1,
        &digital_up,
    );
    rig.scan().await;
    let album_b = rig.album_of(&rig.track_at(&format!("{folder_b}01 - Mysterons.mp3")));
    rig.set_edition(
        &album_b,
        &digital_up.release_group_id,
        &digital_up.id,
        "manual",
    );

    let files_b = write_us_cd_files(&rig.downloads.join("retag-b"), &us_cd_up);
    let task_b = NewTask {
        album_title: digital_up.title.clone(),
        origin: "upgrade".to_owned(),
        ..new_task("t-retag-b", &digital_up.release_group_id)
    };
    let details_b = TaskDetails {
        release_mbid: Some(digital_up.id.clone()),
        ..Default::default()
    };
    let plan_b = TaskPlan {
        release_mbid: Some(digital_up.id.clone()),
        edition_mode: Some(EditionMode::Pinned),
        ..TaskPlan::default()
    };
    rig.acquire
        .journal
        .run("test.seed_b", move |store| {
            store.insert_task(&task_b, 2.0)?;
            store.set_task_details("t-retag-b", &details_b, 2.0)?;
            store.set_task_plan("t-retag-b", &plan_b, 2.0)
        })
        .await
        .expect("seed b");
    let row_b = rig.task("t-retag-b").await;
    let report_b = rig
        .acquire
        .landing
        .land(
            &row_b,
            None,
            Landed {
                mounts: vec![rig.downloads.clone().into()],
                files: files_b.into_iter().map(Reported::path).collect(),
            },
            false,
        )
        .await;
    assert_eq!(
        report_b.result,
        LandingResult::Imported { complete: true },
        "lossless sibling pressing must upgrade pinned Manual copy cleanly: {report_b:?}"
    );
    let live_formats: Vec<String> = rig.acquire.db.db().column(
        "SELECT file_format FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed' ORDER BY track_number",
        rusqlite::params![&album_b],
    );
    assert_eq!(
        live_formats,
        vec!["flac", "flac"],
        "old MP3 tracks must be replaced by the two new FLAC tracks with zero orphans"
    );
    let identity_b: (Option<String>, String) = rig.acquire.db.db().row(
        "SELECT release_mbid, decision_source FROM local_album_external_identities \
         WHERE local_album_id = ?1",
        rusqlite::params![&album_b],
    );
    assert_eq!(
        identity_b,
        (Some(digital_up.id.clone()), "manual".to_owned()),
        "Manual identity on pinned Digital edition must remain intact after sibling upgrade"
    );
}

#[tokio::test]
async fn pinned_remaster_rejects_untagged_original_pressing_whose_mb_recordings_differ() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::landing::matching::{SiblingCheck, find};
    use droppedneedle_acquire::landing::probe::probe_landed;
    use droppedneedle_acquire::landing::specs::Target;

    let lengths = fixture_lengths();
    let mut remaster = edition(92, 0, 1, &[&[0, 1]], &lengths);
    remaster.tracks[0].recording_id = mb(92, 3, 10);
    remaster.tracks[1].recording_id = mb(92, 3, 11);

    let mut original = edition(92, 0, 2, &[&[0, 1]], &lengths);
    original.tracks[0].recording_id = mb(92, 3, 20);
    original.tracks[1].recording_id = mb(92, 3, 21);

    let rig = join_rig(vec![remaster.clone(), original.clone()]).await;
    let dl_dir = rig.downloads.join("orig-pressing");
    std::fs::create_dir_all(&dl_dir).expect("dl dir");
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let files: Vec<PathBuf> = original
        .tracks
        .iter()
        .enumerate()
        .map(|(idx, track)| {
            let path = dl_dir.join(format!("0{} - {}.flac", idx + 1, track.title));
            std::fs::copy(fixture(FIXTURES[idx]), &path).expect("copy fixture");
            // Carry ONLY MUSICBRAINZ_ALBUMID of 1977 original — NO per-track recording/track IDs!
            save_tags(
                &path,
                &[
                    tag(TagField::Title, &track.title),
                    tag(TagField::Artist, "Portishead"),
                    tag(TagField::AlbumArtist, "Portishead"),
                    tag(TagField::Album, &original.title),
                    tag(TagField::TrackNumber, &track.position.to_string()),
                    tag(TagField::DiscNumber, &track.disc.to_string()),
                    tag(TagField::MusicBrainzReleaseId, &original.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &original.release_group_id,
                    ),
                    TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
                    TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                ],
            )
            .expect("tag original pressing");
            path
        })
        .collect();

    // Direct matching::find check: must classify as TracklistDiffers.
    let landing = probe_landed(&files, &[]);
    let target = Target {
        artist_name: "Portishead".to_owned(),
        album_title: remaster.title.clone(),
        release_group_mbid: remaster.release_group_id.clone(),
        release_mbid: Some(remaster.id.clone()),
        edition_mode: EditionMode::Pinned,
        writes_tags: true,
        ..Target::default()
    };
    let summary = find(rig.acquire.landing.library().as_ref(), &target, &landing).await;
    assert_eq!(
        summary.sibling_check,
        SiblingCheck::TracklistDiffers {
            source_release_id: original.id.clone(),
        },
        "differing MB recordings on tagged release must be classified TracklistDiffers"
    );

    // End-to-end landing must reject as NotPinnedEdition with NO quarantine and import 0 files.
    let task = NewTask {
        album_title: remaster.title.clone(),
        origin: "user".to_owned(),
        ..new_task("t-remaster", &remaster.release_group_id)
    };
    let details = TaskDetails {
        release_mbid: Some(remaster.id.clone()),
        ..Default::default()
    };
    let plan = TaskPlan {
        release_mbid: Some(remaster.id.clone()),
        edition_mode: Some(EditionMode::Pinned),
        ..TaskPlan::default()
    };
    rig.acquire
        .journal
        .run("test.seed_remaster", move |store| {
            store.insert_task(&task, 1.0)?;
            store.set_task_details("t-remaster", &details, 1.0)?;
            store.set_task_plan("t-remaster", &plan, 1.0)
        })
        .await
        .expect("seed remaster");
    let row = rig.task("t-remaster").await;
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                mounts: vec![rig.downloads.clone().into()],
                files: files.into_iter().map(Reported::path).collect(),
            },
            false,
        )
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Rejected(Rejection {
                code: Reason::NotPinnedEdition,
                disposition: Disposition::Permanent,
                quarantine: None,
                ..
            })
        ),
        "remaster must reject differing original pressing without quarantine: {report:?}"
    );
    assert!(
        files_under(&rig.music, "flac").is_empty(),
        "original pressing must never be imported under pinned remaster"
    );
}

#[tokio::test]
async fn pinned_equivalent_sibling_defers_on_unreadable_settings_and_holds_on_readonly_or_local_metadata()
 {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::landing::LandingService;
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    struct UnreadableTagSettings(Arc<dyn LandingLibrary>);

    impl LandingLibrary for UnreadableTagSettings {
        fn search<'a>(
            &'a self,
            title: &'a str,
            artist: &'a str,
            priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.0.search(title, artist, priority)
        }
        fn release<'a>(
            &'a self,
            mbid: &'a str,
            priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
            self.0.release(mbid, priority)
        }
        fn canonical_recording<'a>(
            &'a self,
            mbid: &'a str,
            priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
            self.0.canonical_recording(mbid, priority)
        }
        fn chosen_edition<'a>(
            &'a self,
            group: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
            self.0.chosen_edition(group)
        }
        fn owned<'a>(
            &'a self,
            group: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, OwnedTracks> {
            self.0.owned(group, album)
        }
        fn held_tier<'a>(
            &'a self,
            group: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, Option<String>> {
            self.0.held_tier(group, album)
        }
        fn owned_copies<'a>(
            &'a self,
            group: &'a str,
            album: Option<&'a str>,
            release: &'a str,
            rt: &'a str,
            rec: &'a str,
        ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
            self.0.owned_copies(group, album, release, rt, rec)
        }
        fn version_row<'a>(
            &'a self,
            track_id: &'a str,
            planned: &'a PlannedAlbum,
            release: &'a Release,
        ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>> {
            self.0.version_row(track_id, planned, release)
        }
        fn fingerprints(
            &self,
            files: Vec<(String, PathBuf)>,
            priority: RequestPriority,
        ) -> BoxFuture<'_, HeardFiles> {
            self.0.fingerprints(files, priority)
        }
        fn library_dirs(&self) -> Vec<PathBuf> {
            self.0.library_dirs()
        }
        fn import_writes_tags(&self) -> Option<bool> {
            None
        }
        fn import(
            &self,
            request: ImportRequest,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.0.import(request)
        }
        fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            self.0.publish_settled(task_id)
        }
        fn placed_sources<'a>(
            &'a self,
            staging: &'a str,
        ) -> BoxFuture<
            'a,
            Result<
                Option<std::collections::HashSet<String>>,
                droppedneedle_acquire::landing::ports::JournalReadError,
            >,
        > {
            self.0.placed_sources(staging)
        }
    }

    let lengths = fixture_lengths();
    let digital = edition(93, 0, 1, &[&[0, 1]], &lengths);
    let us_cd = edition(93, 0, 2, &[&[0, 1]], &lengths);
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let write_files = |dir: &Path| -> Vec<PathBuf> {
        std::fs::create_dir_all(dir).expect("dir");
        us_cd
            .tracks
            .iter()
            .enumerate()
            .map(|(idx, track)| {
                let path = dir.join(format!("0{} - {}.flac", idx + 1, track.title));
                std::fs::copy(fixture(FIXTURES[idx]), &path).expect("copy");
                save_tags(
                    &path,
                    &[
                        tag(TagField::Title, &track.title),
                        tag(TagField::Artist, "Portishead"),
                        tag(TagField::AlbumArtist, "Portishead"),
                        tag(TagField::Album, &us_cd.title),
                        tag(TagField::TrackNumber, &track.position.to_string()),
                        tag(TagField::DiscNumber, &track.disc.to_string()),
                        tag(TagField::MusicBrainzReleaseId, &us_cd.id),
                        tag(TagField::MusicBrainzReleaseGroupId, &us_cd.release_group_id),
                        tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                        tag(TagField::MusicBrainzReleaseTrackId, &track.id),
                    ],
                )
                .expect("save tags");
                path
            })
            .collect()
    };

    // Case (a): Unreadable library settings (`import_writes_tags() == None`) ->
    // immediately defers with Reason::SettingsUnreadable, Disposition::Temporary, quarantine: None.
    {
        let rig = join_rig(vec![digital.clone(), us_cd.clone()]).await;
        let files = write_files(&rig.downloads.join("case-a"));
        let task = NewTask {
            album_title: digital.title.clone(),
            origin: "user".to_owned(),
            ..new_task("t-unreadable", &digital.release_group_id)
        };
        let details = TaskDetails {
            release_mbid: Some(digital.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(digital.id.clone()),
            edition_mode: Some(EditionMode::Pinned),
            ..TaskPlan::default()
        };
        rig.acquire
            .journal
            .run("test.seed_a", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-unreadable", &details, 1.0)?;
                store.set_task_plan("t-unreadable", &plan, 1.0)
            })
            .await
            .expect("seed a");
        let landing_svc = LandingService::new(
            rig.acquire.journal.clone(),
            Arc::new(UnreadableTagSettings(rig.acquire.landing.library().clone())),
            rig._grounds.0.settings.live(),
            rig._grounds.0.config.root_app_dir.join("held-a"),
            rig._grounds.0.settings.live(),
            rig._grounds.0.settings.live(),
        );
        let row = rig.task("t-unreadable").await;
        let report = landing_svc
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![rig.downloads.clone().into()],
                    files: files.into_iter().map(Reported::path).collect(),
                },
                false,
            )
            .await;
        assert!(
            matches!(
                report.result,
                LandingResult::Rejected(Rejection {
                    code: Reason::SettingsUnreadable,
                    disposition: Disposition::Temporary,
                    quarantine: None,
                    ..
                })
            ),
            "unreadable library settings must defer as SettingsUnreadable: {report:?}"
        );
    }

    // Case (b): `import_write_tags == false` -> holds in acquire_held_files as
    // `not_chosen_edition` and settles via settle_short with 0 failover and 0 quarantine!
    {
        let rig = join_rig(vec![digital.clone(), us_cd.clone()]).await;
        crate::common::acquire::review_off(&rig._grounds.0);
        let mut lib_cfg = (**rig
            ._grounds
            .0
            .settings
            .live::<TypedLibrary>()
            .read()
            .expect("library settings"))
        .clone();
        lib_cfg.import_write_tags = false;
        rig._grounds
            .0
            .settings
            .save_secret_blocking(lib_cfg)
            .expect("save import_write_tags=false");
        let files = write_files(&rig.downloads.join("case-b"));
        rig.fixed.serve(&rig.downloads, &files);
        let task = NewTask {
            album_title: digital.title.clone(),
            origin: "user".to_owned(),
            ..new_task("t-readonly", &digital.release_group_id)
        };
        let details = TaskDetails {
            release_mbid: Some(digital.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(digital.id.clone()),
            edition_mode: Some(EditionMode::Pinned),
            ..TaskPlan::default()
        };
        rig.acquire
            .journal
            .run("test.seed_b", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-readonly", &details, 1.0)?;
                store.set_task_plan("t-readonly", &plan, 1.0)
            })
            .await
            .expect("seed b");
        rig.acquire.worker.run_once(1).await;
        rig.acquire.worker.run_once(2).await;
        rig.acquire.worker.wait_for_landings().await;

        let held_reasons: Vec<String> = rig.acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-readonly'",
            [],
        );
        assert_eq!(
            held_reasons,
            vec!["not_chosen_edition", "not_chosen_edition"],
            "import_write_tags=false must persist holds as not_chosen_edition"
        );
        let attempts = rig
            .acquire
            .journal
            .read_attempts("t-readonly")
            .await
            .expect("attempts");
        assert_eq!(
            attempts.len(),
            1,
            "must settle via settle_short with zero failover"
        );
        let quarantine_count: i64 = rig.scalar("SELECT COUNT(*) FROM download_quarantine");
        assert_eq!(quarantine_count, 0, "must write zero quarantine rows");
        assert!(files_under(&rig.music, "flac").is_empty());
    }

    // Case (c): `import_write_tags == true` on EffectivePolicy::LocalMetadata root ->
    // import refuses with ImportError::ReadOnlyTags -> intake holds both files as
    // `not_chosen_edition`, 0 disk imports, 0 failover, 0 quarantine!
    {
        let rig = LandingRig::builder()
            .root("local-meta", "music-local", EffectivePolicy::LocalMetadata)
            .build()
            .await;
        crate::common::acquire::review_off(&rig.platform);
        rig.set_import_write_tags(true);
        let (acquire, fixed) = rig.serving_releases(vec![digital.clone(), us_cd.clone()]);
        let downloads = rig.downloads.clone();
        let music = rig.music.clone();
        let files = write_files(&downloads.join("case-c"));
        fixed.serve(&downloads, &files);
        let task = NewTask {
            album_title: digital.title.clone(),
            origin: "user".to_owned(),
            ..new_task("t-localmeta", &digital.release_group_id)
        };
        let details = TaskDetails {
            release_mbid: Some(digital.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(digital.id.clone()),
            edition_mode: Some(EditionMode::Pinned),
            ..TaskPlan::default()
        };
        acquire
            .journal
            .run("test.seed_c", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-localmeta", &details, 1.0)?;
                store.set_task_plan("t-localmeta", &plan, 1.0)
            })
            .await
            .expect("seed c");
        acquire.worker.run_once(1).await;
        acquire.worker.run_once(2).await;
        acquire.worker.wait_for_landings().await;

        let held_reasons: Vec<String> = acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-localmeta'",
            [],
        );
        assert_eq!(
            held_reasons,
            vec!["not_chosen_edition", "not_chosen_edition"],
            "LocalMetadata destination must hold as not_chosen_edition on ReadOnlyTags"
        );
        let attempts = acquire
            .journal
            .read_attempts("t-localmeta")
            .await
            .expect("attempts");
        assert_eq!(
            attempts.len(),
            1,
            "LocalMetadata hold must settle without failover"
        );
        let quarantine_count: i64 = acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM download_quarantine", []);
        assert_eq!(
            quarantine_count, 0,
            "LocalMetadata hold must not quarantine"
        );
        assert!(
            files_under(&music, "flac").is_empty(),
            "zero mis-tagged files may land in LocalMetadata root"
        );
    }
}

#[tokio::test]
async fn pinned_tracklist_mismatch_holds_only_on_person_pinned_attempt_and_fails_over_without_quarantine()
 {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;

    // DB failover/quarantine boundary: pure `PinnedEdition` decision matrix
    // (person-picked vs automatic) lives in `landing::specs::tests`. Here we
    // prove that `download_attempts` `SourceHandle { pinned }` persists a
    // person-pinned hold in `acquire_held_files` while an unpinned failover
    // attempt rejects without writing `download_quarantine`.
    let lengths = fixture_lengths();
    // Pinned 2-track Deluxe vs landed 1-track Standard (track count differs).
    let deluxe = edition(94, 0, 1, &[&[0, 1]], &lengths);
    let standard = edition(94, 0, 2, &[&[0]], &lengths);
    let rig = join_rig(vec![deluxe.clone(), standard.clone()]).await;
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let land_mismatch = |id: &'static str, subdir: &'static str, pinned_handle: bool| {
        let deluxe = deluxe.clone();
        let standard = standard.clone();
        let rig_ref = &rig;
        async move {
            let track = &standard.tracks[0];
            let path = plant_tagged_fixture(
                &rig_ref.downloads.join(subdir),
                &format!("01 - {}.flac", track.title),
                FIXTURES[0],
                &[
                    tag(TagField::Title, &track.title),
                    tag(TagField::Artist, "Portishead"),
                    tag(TagField::AlbumArtist, "Portishead"),
                    tag(TagField::Album, &standard.title),
                    tag(TagField::TrackNumber, "1"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseId, &standard.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &standard.release_group_id,
                    ),
                    tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                    tag(TagField::MusicBrainzReleaseTrackId, &track.id),
                ],
            );
            let task = NewTask {
                album_title: deluxe.title.clone(),
                origin: "user".to_owned(),
                ..new_task(id, &deluxe.release_group_id)
            };
            let details = TaskDetails {
                release_mbid: Some(deluxe.id.clone()),
                ..Default::default()
            };
            let plan = TaskPlan {
                release_mbid: Some(deluxe.id.clone()),
                edition_mode: Some(EditionMode::Pinned),
                ..TaskPlan::default()
            };
            let handle_json = serde_json::to_string(&SourceHandle {
                pinned: pinned_handle,
                ..SourceHandle::new(SourceTag::Soulseek)
            })
            .expect("handle json");
            let attempt_id = format!("{id}-a0");
            rig_ref
                .acquire
                .journal
                .run("test.seed_mismatch", {
                    let attempt_id = attempt_id.clone();
                    move |store| {
                        store.insert_task(&task, 1.0)?;
                        store.set_task_details(id, &details, 1.0)?;
                        store.set_task_plan(id, &plan, 1.0)?;
                        store.link_candidate(id, "soulseek", Some("peer"), "j1", 0, true, 1.0)?;
                        store.insert_attempt(
                            &attempt_id,
                            id,
                            "soulseek",
                            0,
                            "job",
                            &handle_json,
                            AttemptState::Acquiring,
                            1.0,
                        )
                    }
                })
                .await
                .expect("seed mismatch");
            let row = rig_ref.task(id).await;
            rig_ref
                .acquire
                .landing
                .land(
                    &row,
                    Some(&attempt_id),
                    Landed {
                        mounts: vec![rig_ref.downloads.clone().into()],
                        files: vec![Reported::path(path)],
                    },
                    false,
                )
                .await
        }
    };

    // Person-picked AND attempt_pinned -> holds as NotChosenEdition with local_only = true.
    let rep1 = land_mismatch("t-picked-pinned", "m1", true).await;
    assert!(
        matches!(
            rep1.result,
            LandingResult::Held {
                code: Reason::NotChosenEdition,
                ..
            }
        ),
        "person-pinned tracklist mismatch must hold as NotChosenEdition: {rep1:?}"
    );
    assert!(
        rep1.local_only,
        "NotChosenEdition hold must set local_only=true"
    );
    let held1: Vec<String> = rig.acquire.db.db().column(
        "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-picked-pinned'",
        [],
    );
    assert_eq!(held1, vec!["not_chosen_edition"]);

    // Automatic failover after a manual pick (`task.picked_by_person == true`,
    // `handle.pinned == false`) -> rejects as NotPinnedEdition with quarantine: None.
    let rep2 = land_mismatch("t-failover-after-pick", "m2", false).await;
    assert!(
        matches!(
            rep2.result,
            LandingResult::Rejected(Rejection {
                code: Reason::NotPinnedEdition,
                disposition: Disposition::Permanent,
                quarantine: None,
                ..
            })
        ),
        "failover attempt after manual pick must reject without quarantine: {rep2:?}"
    );
    let quarantine_count: i64 = rig.scalar("SELECT COUNT(*) FROM download_quarantine");
    assert_eq!(
        quarantine_count, 0,
        "pinned mismatch must write zero download_quarantine rows"
    );
}

#[tokio::test]
async fn pinned_sibling_retags_under_fill_missing_management_profile() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment,
    };
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest,
    };
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::matching::model::{
        RELATIONS_VERSION, RecordingRelations, ReleaseRelations,
    };
    use droppedneedle_library::tags::save::read_document;

    let lengths = fixture_lengths();
    let with_relations = |mut rel: Release, now_ms: i64| -> Release {
        let tracks = rel
            .tracks
            .iter()
            .map(|track| {
                (
                    track.id.clone(),
                    RecordingRelations {
                        recording_id: track.recording_id.clone(),
                        ..RecordingRelations::default()
                    },
                )
            })
            .collect();
        rel.recording_relations = Some(ReleaseRelations {
            fetched_at_ms: now_ms,
            version: RELATIONS_VERSION,
            tracks,
        });
        rel
    };
    let mut digital = edition(95, 0, 1, &[&[0, 1]], &lengths);
    digital.barcode = None;
    digital.catalog_numbers = Vec::new();
    digital.labels = Vec::new();
    digital.country = None;
    digital.media[0].format = Some("Digital Media".to_owned());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let digital = with_relations(digital, now_ms);

    let mut us_cd = edition(95, 0, 2, &[&[0, 1]], &lengths);
    us_cd.barcode = Some("0123456789012".to_owned());
    us_cd.catalog_numbers = vec!["EPIC-095".to_owned()];
    us_cd.labels = vec!["Epic".to_owned()];
    us_cd.country = Some("US".to_owned());
    us_cd.media[0].format = Some("CD".to_owned());

    let rig = join_rig(vec![digital.clone(), us_cd.clone()]).await;

    // Activate the default FillMissing management profile on the Automatic root
    // (`names_folders_and_missing_tags_profile`) via the real preflight + confirm flow.
    let mut seed_mgmt = lm::initial_settings();
    for script in &mut seed_mgmt.naming_scripts {
        if script.id == lm::PICARD_NAMING_SCRIPT_ID
            || script.id == lm::PICARD_MULTI_DISC_NAMING_SCRIPT_ID
        {
            script.source = "Managed/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned();
            script.revision = "rev-fill-missing-single-pass".to_owned();
        }
    }
    rig._grounds
        .0
        .settings
        .save_blocking(seed_mgmt)
        .expect("seed management settings");
    let current = rig
        .library
        .management_settings
        .get_settings()
        .expect("get management settings");
    let registry = rig.library.core.live_registry();
    let root_id = registry.roots()[0].id.clone();
    let policy_rev = rig.library.core.policy_revision().expect("policy revision");
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != root_id);
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: root_id.clone(),
            enabled: true,
            profile_id: Some(lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: true,
            ..LibraryManagementRootAssignment::default()
        });
    let management = Management::new(&rig.library);
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let proposed = proposed.clone();
        let root_id = root_id.clone();
        let expected_settings_revision = current.settings_revision.clone();
        move || {
            management.activation_preflight(
                ActivationPreflightRequest {
                    root_id,
                    settings: proposed,
                    expected_settings_revision,
                    expected_policy_revision: policy_rev,
                    sample_size: Some(5),
                },
                "admin",
            )
        }
    })
    .await
    .expect("spawn_blocking preflight")
    .expect("preflight succeeds");
    management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs: vec![ActivationPreflightProof {
                    root_id: preflight.root_id,
                    preflight_token: preflight.preflight_token,
                    proposed_settings_revision: preflight.proposed_settings_revision,
                    profile_revision: preflight.profile_revision,
                    naming_revision: preflight.naming_revision,
                    root_policy_revision: preflight.root_policy_revision,
                    expires_at: Some(preflight.expires_at),
                }],
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("confirm activation");
    let _ = rig
        ._grounds
        .0
        .settings
        .live::<LibraryManagement>()
        .read()
        .expect("confirmed settings read");

    // Control check: verify single-pass FillMissing management actually fires on
    // this root when require_tag_write is false (files land under `Managed/`).
    {
        use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
        let ctrl_rel = with_relations(edition(96, 0, 1, &[&[0]], &lengths), now_ms);
        let ctrl_file = rig.downloads.join("ctrl-single-pass.flac");
        std::fs::create_dir_all(&rig.downloads).expect("downloads dir");
        std::fs::copy(fixture(FIXTURES[0]), &ctrl_file).expect("copy ctrl");
        let imports = rig.library.imports.clone();
        let ctrl_done = tokio::task::spawn_blocking(move || {
            imports.import_download_joined(
                &DownloadImport {
                    task_id: "t-ctrl-sp".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release: ctrl_rel,
                    files: vec![ImportSource {
                        path: ctrl_file,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
        })
        .await
        .expect("spawn_blocking")
        .expect("control import");
        assert!(
            ctrl_done.paths[0].starts_with(rig.music.join("Managed")),
            "control import must run through single-pass management (got {:?})",
            ctrl_done.paths[0]
        );
    }

    // Prepare landed FLACs tagged as the US CD sibling pressing.
    let dl_dir = rig.downloads.join("fill-missing-retag");
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let files: Vec<PathBuf> = us_cd
        .tracks
        .iter()
        .enumerate()
        .map(|(idx, track)| {
            plant_tagged_fixture(
                &dl_dir,
                &format!("0{} - {}.flac", idx + 1, track.title),
                FIXTURES[idx],
                &[
                    tag(TagField::Title, &track.title),
                    tag(TagField::Artist, "Portishead"),
                    tag(TagField::AlbumArtist, "Portishead"),
                    tag(TagField::Album, &us_cd.title),
                    tag(TagField::TrackNumber, &track.position.to_string()),
                    tag(TagField::DiscNumber, &track.disc.to_string()),
                    tag(TagField::MusicBrainzReleaseId, &us_cd.id),
                    tag(TagField::MusicBrainzReleaseGroupId, &us_cd.release_group_id),
                    tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                    tag(TagField::MusicBrainzReleaseTrackId, &track.id),
                    tag(TagField::Barcode, "0123456789012"),
                    tag(TagField::CatalogNumber, "EPIC-095"),
                    tag(TagField::Label, "Epic"),
                    tag(TagField::ReleaseCountry, "US"),
                    tag(TagField::Media, "CD"),
                ],
            )
        })
        .collect();

    let task = NewTask {
        album_title: digital.title.clone(),
        origin: "user".to_owned(),
        ..new_task("t-fill-missing", &digital.release_group_id)
    };
    let details = TaskDetails {
        release_mbid: Some(digital.id.clone()),
        ..Default::default()
    };
    let plan = TaskPlan {
        release_mbid: Some(digital.id.clone()),
        edition_mode: Some(EditionMode::Pinned),
        ..TaskPlan::default()
    };
    rig.acquire
        .journal
        .run("test.seed_fill_missing", move |store| {
            store.insert_task(&task, 1.0)?;
            store.set_task_details("t-fill-missing", &details, 1.0)?;
            store.set_task_plan("t-fill-missing", &plan, 1.0)
        })
        .await
        .expect("seed");
    let row = rig.task("t-fill-missing").await;
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                mounts: vec![rig.downloads.clone().into()],
                files: files.into_iter().map(Reported::path).collect(),
            },
            false,
        )
        .await;
    assert_eq!(
        report.result,
        LandingResult::Imported { complete: true },
        "sibling pressing must import under active FillMissing profile: {report:?}"
    );

    let imported: Vec<PathBuf> = files_under(&rig.music, "flac")
        .into_iter()
        .filter(|path| path.to_string_lossy().contains("Dummy 95"))
        .collect();
    assert_eq!(imported.len(), 2, "both Dummy 95 tracks imported");
    let expected_release_tracks: std::collections::HashSet<&str> = digital
        .tracks
        .iter()
        .map(|track| track.id.as_str())
        .collect();
    for path in &imported {
        let doc = read_document(track_file(path)).expect("read imported tags");
        assert_eq!(
            doc.values.get(&TagField::MusicBrainzReleaseId),
            Some(&vec![digital.id.clone()]),
            "MUSICBRAINZ_ALBUMID must be rewritten to pinned Digital release under FillMissing"
        );
        let rt = doc
            .values
            .get(&TagField::MusicBrainzReleaseTrackId)
            .and_then(|vals| vals.first())
            .map(String::as_str);
        assert!(
            rt.is_some_and(|id| expected_release_tracks.contains(id)),
            "MUSICBRAINZ_RELEASETRACKID must be rewritten to pinned Digital release track, got {rt:?}"
        );
        assert_eq!(
            doc.values.get(&TagField::Media),
            Some(&vec!["Digital Media".to_owned()]),
            "MEDIA must be rewritten from CD to Digital Media under FillMissing"
        );
        assert_eq!(
            doc.values.get(&TagField::Barcode),
            None,
            "stale CD BARCODE must be cleared"
        );
        assert_eq!(
            doc.values.get(&TagField::CatalogNumber),
            None,
            "stale CD CATALOGNUMBER must be cleared"
        );
    }
}

#[tokio::test]
async fn single_landing_accepts_parent_album_track_across_all_4_proofs_and_retags() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::landing::matching::{MatchState, SingleFromParent, find};
    use droppedneedle_acquire::landing::probe::probe_landed;
    use droppedneedle_acquire::landing::specs::Target;
    use droppedneedle_acquire::wiring::AcquireSetup;
    use droppedneedle_library::tags::save::read_document;

    /// ReleaseSource that also resolves a retired recording MBID into the single's
    /// canonical recording MBID (for Proof 3 `heard_through_merges`).
    struct SingleReleases {
        releases: Vec<Release>,
        merges: HashMap<String, String>,
    }

    impl ReleaseSource for SingleReleases {
        fn search<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            let hits = self
                .releases
                .iter()
                .map(|release| ReleaseHit {
                    id: release.id.clone(),
                    release_group_id: release.release_group_id.clone(),
                    score: 100,
                    track_count: Some(release.tracks.len() as u32),
                    title: release.title.clone(),
                })
                .collect();
            Box::pin(async move { Ok(hits) })
        }

        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
            let found = self
                .releases
                .iter()
                .find(|release| release.answers_to(mbid))
                .cloned();
            Box::pin(async move { Ok(found) })
        }

        fn canonical_recording<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
            let canon = self.merges.get(&mbid.trim().to_ascii_lowercase()).cloned();
            Box::pin(async move { Ok(canon) })
        }
    }

    let lengths = fixture_lengths();
    let fixture_ms = lengths[0].expect("fixture 0 duration");
    let vana = CreditedArtist {
        id: mb(97, 0, 1),
        name: "Vana".to_owned(),
        sort_name: Some("Vana".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    let make_pair = |seed: u16, single_len_ms: u64, same_rec: bool| -> (Release, Release) {
        let single_rg = mb(seed, 1, 1);
        let single_rel_id = mb(seed, 2, 1);
        let single_rec_id = mb(seed, 3, 1);
        let single_rt_id = mb(seed, 4, 1);
        let parent_rg = mb(seed, 1, 2);
        let parent_rel_id = mb(seed, 2, 2);
        let parent_rec_id = if same_rec {
            single_rec_id.clone()
        } else {
            mb(seed, 3, 2)
        };
        let single = Release {
            id: single_rel_id,
            release_group_id: single_rg,
            title: "Pray".to_owned(),
            artists: vec![vana.clone()],
            status: Some("Official".to_owned()),
            primary_type: Some("Single".to_owned()),
            barcode: None,
            catalog_numbers: Vec::new(),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("Digital Media".to_owned()),
                title: None,
                track_count: 1,
            }],
            tracks: vec![ReleaseTrack {
                id: single_rt_id,
                recording_id: single_rec_id,
                title: "Pray".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(single_len_ms),
                isrcs: vec!["USVNA2500001".to_owned()],
                genres: Vec::new(),
            }],
            ..Release::default()
        };
        let parent = Release {
            id: parent_rel_id,
            release_group_id: parent_rg,
            title: "Bleeding Heart".to_owned(),
            artists: vec![vana.clone()],
            status: Some("Official".to_owned()),
            primary_type: Some("Album".to_owned()),
            barcode: Some("9999999999999".to_owned()),
            catalog_numbers: vec!["PARENT-001".to_owned()],
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 3,
            }],
            tracks: vec![
                ReleaseTrack {
                    id: mb(seed, 4, 10),
                    recording_id: mb(seed, 3, 10),
                    title: "Intro".to_owned(),
                    artists: vec![vana.clone()],
                    disc: 1,
                    position: 1,
                    absolute_position: 1,
                    length_ms: Some(fixture_ms),
                    isrcs: Vec::new(),
                    genres: Vec::new(),
                },
                ReleaseTrack {
                    id: mb(seed, 4, 11),
                    recording_id: mb(seed, 3, 11),
                    title: "Other Song".to_owned(),
                    artists: vec![vana.clone()],
                    disc: 1,
                    position: 2,
                    absolute_position: 2,
                    length_ms: Some(fixture_ms),
                    isrcs: Vec::new(),
                    genres: Vec::new(),
                },
                ReleaseTrack {
                    id: mb(seed, 4, 12),
                    recording_id: parent_rec_id,
                    title: "Pray".to_owned(),
                    artists: vec![vana.clone()],
                    disc: 1,
                    position: 3,
                    absolute_position: 3,
                    length_ms: Some(fixture_ms),
                    isrcs: vec!["USVNA2500001".to_owned()],
                    genres: Vec::new(),
                },
            ],
            ..Release::default()
        };
        (single, parent)
    };

    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    let clear = |field| TagEdit::new(field, Vec::new());

    let build_env = |releases: Vec<Release>,
                     merges: HashMap<String, String>,
                     heard: Option<String>| async move {
        let rig = LandingRig::builder()
            .fingerprints(Arc::new(Hears(heard)))
            .build()
            .await;
        let source: Arc<dyn ReleaseSource> = Arc::new(SingleReleases { releases, merges });
        let (acquire, _) = rig.serving(source);
        (acquire, rig.music, rig.downloads, rig.platform, rig.db)
    };

    let seed_single_task = |acquire: &AcquireSetup, id: &str, single: &Release| {
        let task = NewTask {
            id: id.to_owned(),
            user_id: "u-ada".to_owned(),
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single.release_group_id.clone(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let details = TaskDetails {
            release_mbid: Some(single.id.clone()),
            ..Default::default()
        };
        // Intentionally leave `expected_tracks` EMPTY to verify Phase 1 single bypass
        // works even when `plan.expected_tracks` is empty!
        let plan = TaskPlan {
            release_mbid: Some(single.id.clone()),
            edition_mode: Some(EditionMode::AnyOfGroup),
            expected_tracks: Vec::new(),
            ..TaskPlan::default()
        };
        let id = id.to_owned();
        let id_for_get = id.clone();
        let journal = acquire.journal.clone();
        async move {
            journal
                .run("test.seed_single", move |store| {
                    store.insert_task(&task, 1.0)?;
                    store.set_task_details(&id, &details, 1.0)?;
                    store.set_task_plan(&id, &plan, 1.0)
                })
                .await
                .expect("seed single");
            journal
                .read("test.get_single", move |store| store.get_task(&id_for_get))
                .await
                .expect("get task")
                .expect("task exists")
        }
    };

    let verify_imported_single =
        |acquire: &AcquireSetup, music: &Path, single: &Release, label: &str| {
            let flacs = files_under(music, "flac");
            assert_eq!(flacs.len(), 1, "{label}: expected 1 imported FLAC");
            let doc = read_document(track_file(&flacs[0])).expect("read tags");
            assert_eq!(
                doc.values.get(&TagField::Album),
                Some(&vec!["Pray".to_owned()]),
                "{label}: ALBUM must be rewritten to single title"
            );
            assert_eq!(
                doc.values.get(&TagField::TrackNumber),
                Some(&vec!["1".to_owned()]),
                "{label}: TRACKNUMBER must be rewritten to 1"
            );
            assert_eq!(
                doc.values.get(&TagField::MusicBrainzReleaseId),
                Some(&vec![single.id.clone()]),
                "{label}: MUSICBRAINZ_ALBUMID must be rewritten to single release"
            );
            assert_eq!(
                doc.values.get(&TagField::MusicBrainzReleaseGroupId),
                Some(&vec![single.release_group_id.clone()]),
                "{label}: MUSICBRAINZ_RELEASEGROUPID must be rewritten to single group"
            );
            assert_eq!(
                doc.values.get(&TagField::MusicBrainzRecordingId),
                Some(&vec![single.tracks[0].recording_id.clone()]),
                "{label}: MUSICBRAINZ_TRACKID must be rewritten to single recording"
            );
            assert_eq!(
                doc.values.get(&TagField::Barcode),
                None,
                "{label}: stale parent BARCODE must be cleared"
            );
            let identity: (Option<String>, Option<String>) = acquire.db.db().row(
                "SELECT release_mbid, release_group_mbid \
             FROM local_album_external_identities LIMIT 1",
                [],
            );
            assert_eq!(
                identity,
                (
                    Some(single.id.clone()),
                    Some(single.release_group_id.clone())
                ),
                "{label}: album_identity must be sealed to the single release"
            );
        };

    // Proof 1: Matching recording MBID on Picard-tagged parent album track.
    {
        let (single, parent) = make_pair(101, fixture_ms, true);
        let (acquire, music, downloads, _platform, _db) =
            build_env(vec![single.clone(), parent.clone()], HashMap::new(), None).await;
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "03 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "3"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(
                    TagField::MusicBrainzRecordingId,
                    &single.tracks[0].recording_id,
                ),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[2].id),
                tag(TagField::Barcode, "9999999999999"),
            ],
        );

        // Direct matching::find verification: MatchState::Matched, other_album cleared, Retag set.
        let probed = probe_landed(std::slice::from_ref(&path), &[]);
        let target = Target {
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single.release_group_id.clone(),
            release_mbid: Some(single.id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            writes_tags: true,
            ..Target::default()
        };
        let summary = find(acquire.landing.library().as_ref(), &target, &probed).await;
        assert_eq!(
            summary.state,
            MatchState::Matched,
            "Proof 1 must set Matched"
        );
        assert!(
            summary.other_album.is_none(),
            "Proof 1 must clear other_album"
        );
        assert!(
            matches!(
                summary.single_from_parent,
                Some(SingleFromParent::Retag { .. })
            ),
            "Proof 1 must classify as Retag: {:?}",
            summary.single_from_parent
        );

        let row = seed_single_task(&acquire, "t-proof1", &single).await;
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "Proof 1 must import cleanly: {report:?}"
        );
        verify_imported_single(&acquire, &music, &single, "Proof 1");
    }

    // Proof 2: Matching ISRC + length variance (+5s: > 3s SAME_MASTER_SECS, <= 10s LENGTH_GRACE_SECS)
    // with differing parent recording MBID AND AcoustID hearing parent_rec ->
    // `own_album_recording_agrees` must let `intake/place.rs` pass!
    {
        let (single, parent) = make_pair(102, fixture_ms + 5_000, false);
        let parent_rec = parent.tracks[2].recording_id.clone();
        let (acquire, music, downloads, _platform, _db) = build_env(
            vec![single.clone(), parent.clone()],
            HashMap::new(),
            Some(parent_rec.clone()),
        )
        .await;
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "03 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "3"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::Isrc, "US-VNA-25-00001"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &parent_rec),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[2].id),
                tag(TagField::Barcode, "9999999999999"),
            ],
        );

        let row = seed_single_task(&acquire, "t-proof2", &single).await;
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "Proof 2 (ISRC + 5s variance + own_album_recording_agrees) must import cleanly: {report:?}"
        );
        verify_imported_single(&acquire, &music, &single, "Proof 2");
    }

    // Proof 3: Differing parent recording MBID, NO ISRC -> NeedsHearing -> decide_hearing
    // + heard_through_merges resolves retired AcoustID recording into single's recording.
    {
        let (mut single, parent) = make_pair(103, fixture_ms, false);
        single.tracks[0].isrcs.clear();
        let parent_rec = parent.tracks[2].recording_id.clone();
        let retired_single_rec = mb(103, 9, 9);
        let merges = HashMap::from([(
            retired_single_rec.clone(),
            single.tracks[0].recording_id.clone(),
        )]);
        let (acquire, music, downloads, _platform, _db) = build_env(
            vec![single.clone(), parent.clone()],
            merges,
            Some(retired_single_rec),
        )
        .await;
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "03 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "3"),
                tag(TagField::DiscNumber, "1"),
                clear(TagField::Isrc),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &parent_rec),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[2].id),
                tag(TagField::Barcode, "9999999999999"),
            ],
        );

        let probed = probe_landed(std::slice::from_ref(&path), &[]);
        let target = Target {
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single.release_group_id.clone(),
            release_mbid: Some(single.id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            writes_tags: true,
            ..Target::default()
        };
        let summary = find(acquire.landing.library().as_ref(), &target, &probed).await;
        assert_eq!(summary.state, MatchState::Matched);
        assert!(
            matches!(
                summary.single_from_parent,
                Some(SingleFromParent::NeedsHearing { .. })
            ),
            "Proof 3 must classify as NeedsHearing: {:?}",
            summary.single_from_parent
        );

        let row = seed_single_task(&acquire, "t-proof3", &single).await;
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "Proof 3 (NeedsHearing + heard_through_merges) must import cleanly: {report:?}"
        );
        verify_imported_single(&acquire, &music, &single, "Proof 3");
    }

    // Proof 3 negative: AcoustID hears a different unrelated recording -> holds as
    // Reason::AlbumVersionOnly (never imports, never quarantines).
    {
        let (mut single, parent) = make_pair(106, fixture_ms, false);
        single.tracks[0].isrcs.clear();
        let parent_rec = parent.tracks[2].recording_id.clone();
        let unrelated_rec = mb(106, 9, 8);
        let (acquire, music, downloads, _platform, _db) = build_env(
            vec![single.clone(), parent.clone()],
            HashMap::new(),
            Some(unrelated_rec),
        )
        .await;
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "03 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "3"),
                tag(TagField::DiscNumber, "1"),
                clear(TagField::Isrc),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &parent_rec),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[2].id),
            ],
        );
        let row = seed_single_task(&acquire, "t-proof3-neg", &single).await;
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert!(
            matches!(
                report.result,
                LandingResult::Held {
                    code: Reason::AlbumVersionOnly,
                    ..
                }
            ),
            "unconfirmed Proof 3 must hold as AlbumVersionOnly: {report:?}"
        );
        assert!(files_under(&music, "flac").is_empty());
    }

    // Proof 4: Clean untagged / no-recording-MBID metadata match (title + artist + length within 10s).
    {
        let (single, parent) = make_pair(104, fixture_ms + 2_000, false);
        let (acquire, music, downloads, _platform, _db) =
            build_env(vec![single.clone(), parent], HashMap::new(), None).await;
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "03 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "3"),
                tag(TagField::DiscNumber, "1"),
                clear(TagField::Isrc),
                clear(TagField::MusicBrainzReleaseId),
                clear(TagField::MusicBrainzReleaseGroupId),
                clear(TagField::MusicBrainzRecordingId),
                clear(TagField::MusicBrainzReleaseTrackId),
                tag(TagField::Barcode, "9999999999999"),
            ],
        );

        let row = seed_single_task(&acquire, "t-proof4", &single).await;
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "Proof 4 (clean no-MBID metadata match) must import cleanly: {report:?}"
        );
        verify_imported_single(&acquire, &music, &single, "Proof 4");
    }
}

#[tokio::test]
async fn single_landing_rejects_compilation_and_wrong_song_and_holds_on_readonly_or_local_metadata()
{
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;

    let lengths = fixture_lengths();
    let fixture_ms = lengths[0].expect("fixture 0 duration");
    let vana = CreditedArtist {
        id: mb(105, 0, 1),
        name: "Vana".to_owned(),
        sort_name: Some("Vana".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    let va_artist = CreditedArtist {
        id: "89ad4ac3-39f7-470e-963a-56509c546377".to_owned(),
        name: "Various Artists".to_owned(),
        sort_name: Some("Various Artists".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    let single_rec_id = mb(105, 3, 1);
    let single = Release {
        id: mb(105, 2, 1),
        release_group_id: mb(105, 1, 1),
        title: "Pray".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Single".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("Digital Media".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: mb(105, 4, 1),
            recording_id: single_rec_id.clone(),
            title: "Pray".to_owned(),
            artists: vec![vana.clone()],
            disc: 1,
            position: 1,
            absolute_position: 1,
            length_ms: Some(fixture_ms),
            isrcs: vec!["USVNA2500001".to_owned()],
            genres: Vec::new(),
        }],
        ..Release::default()
    };
    let parent = Release {
        id: mb(105, 2, 2),
        release_group_id: mb(105, 1, 2),
        title: "Bleeding Heart".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Album".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: mb(105, 4, 21),
                recording_id: mb(105, 3, 21),
                title: "Other Song".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(fixture_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: mb(105, 4, 22),
                recording_id: single_rec_id.clone(),
                title: "Pray".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(fixture_ms),
                isrcs: vec!["USVNA2500001".to_owned()],
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    };
    let va_comp = Release {
        id: mb(105, 2, 3),
        release_group_id: mb(105, 1, 3),
        title: "Indie Hits 2025".to_owned(),
        artists: vec![va_artist],
        status: Some("Official".to_owned()),
        primary_type: Some("Album".to_owned()),
        secondary_types: vec!["Compilation".to_owned()],
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: mb(105, 4, 31),
            recording_id: single_rec_id.clone(),
            title: "Pray".to_owned(),
            artists: vec![vana.clone()],
            disc: 1,
            position: 1,
            absolute_position: 1,
            length_ms: Some(fixture_ms),
            isrcs: Vec::new(),
            genres: Vec::new(),
        }],
        ..Release::default()
    };
    let artist_comp = Release {
        id: mb(105, 2, 4),
        release_group_id: mb(105, 1, 4),
        title: "Essentials".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Album".to_owned()),
        secondary_types: vec!["Compilation".to_owned()],
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: mb(105, 4, 41),
            recording_id: single_rec_id.clone(),
            title: "Pray".to_owned(),
            artists: vec![vana.clone()],
            disc: 1,
            position: 1,
            absolute_position: 1,
            length_ms: Some(fixture_ms),
            isrcs: Vec::new(),
            genres: Vec::new(),
        }],
        ..Release::default()
    };
    let all_releases = vec![
        single.clone(),
        parent.clone(),
        va_comp.clone(),
        artist_comp.clone(),
    ];
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);

    // Cases 1-4: Reject compilation = true, Various Artists, MB Compilation secondary_type, and wrong song.
    {
        let rig = join_rig(all_releases.clone()).await;
        let seed = |id: &str| {
            let task = NewTask {
                id: id.to_owned(),
                user_id: "u-ada".to_owned(),
                artist_name: "Vana".to_owned(),
                album_title: "Pray".to_owned(),
                release_group_mbid: single.release_group_id.clone(),
                origin: "user".to_owned(),
                retry_count: 0,
            };
            let details = TaskDetails {
                release_mbid: Some(single.id.clone()),
                ..Default::default()
            };
            let plan = TaskPlan {
                release_mbid: Some(single.id.clone()),
                edition_mode: Some(EditionMode::AnyOfGroup),
                ..TaskPlan::default()
            };
            let id = id.to_owned();
            let journal = rig.acquire.journal.clone();
            async move {
                journal
                    .run("test.seed_reject", move |store| {
                        store.insert_task(&task, 1.0)?;
                        store.set_task_details(&id, &details, 1.0)?;
                        store.set_task_plan(&id, &plan, 1.0)
                    })
                    .await
                    .expect("seed");
            }
        };

        let cases: [(&str, &str, Vec<TagEdit>); 4] = [
            (
                "t-comp-flag",
                "compilation-flag",
                vec![
                    tag(TagField::Title, "Pray"),
                    tag(TagField::Artist, "Vana"),
                    tag(TagField::AlbumArtist, "Vana"),
                    tag(TagField::Album, "Bleeding Heart"),
                    tag(TagField::TrackNumber, "2"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::Compilation, "1"),
                    tag(TagField::MusicBrainzReleaseId, &parent.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &parent.release_group_id,
                    ),
                    tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                ],
            ),
            (
                "t-va",
                "various-artists",
                vec![
                    tag(TagField::Title, "Pray"),
                    tag(TagField::Artist, "Vana"),
                    tag(TagField::AlbumArtist, "Various Artists"),
                    tag(TagField::Album, "Indie Hits 2025"),
                    tag(TagField::TrackNumber, "1"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseId, &va_comp.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &va_comp.release_group_id,
                    ),
                    tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                ],
            ),
            (
                "t-mb-comp",
                "mb-secondary-compilation",
                vec![
                    tag(TagField::Title, "Pray"),
                    tag(TagField::Artist, "Vana"),
                    tag(TagField::AlbumArtist, "Vana"),
                    tag(TagField::Album, "Essentials"),
                    tag(TagField::TrackNumber, "1"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseId, &artist_comp.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &artist_comp.release_group_id,
                    ),
                    tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                ],
            ),
            (
                "t-wrong-song",
                "wrong-song",
                vec![
                    tag(TagField::Title, "Other Song"),
                    tag(TagField::Artist, "Vana"),
                    tag(TagField::AlbumArtist, "Vana"),
                    tag(TagField::Album, "Bleeding Heart"),
                    tag(TagField::TrackNumber, "1"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseId, &parent.id),
                    tag(
                        TagField::MusicBrainzReleaseGroupId,
                        &parent.release_group_id,
                    ),
                    tag(
                        TagField::MusicBrainzRecordingId,
                        &parent.tracks[0].recording_id,
                    ),
                ],
            ),
        ];

        for (task_id, dir_name, edits) in cases {
            seed(task_id).await;
            let path = plant_tagged_fixture(
                &rig.downloads.join(dir_name),
                "01 - Track.flac",
                FIXTURES[0],
                &edits,
            );
            let row = rig.task(task_id).await;
            let report = rig
                .acquire
                .landing
                .land(
                    &row,
                    None,
                    Landed {
                        mounts: vec![rig.downloads.clone().into()],
                        files: vec![Reported::path(path)],
                    },
                    false,
                )
                .await;
            assert!(
                matches!(
                    report.result,
                    LandingResult::Rejected(Rejection {
                        code: Reason::WrongAlbum,
                        ..
                    })
                ),
                "{dir_name} must reject as WrongAlbum: {report:?}"
            );
        }
        assert!(
            files_under(&rig.music, "flac").is_empty(),
            "none of the rejected cases may import files"
        );
    }

    // Case 5: `import_write_tags == false` -> holds as Reason::AlbumVersionOnly with
    // zero failover and zero 7-day quarantine.
    {
        let rig = LandingRig::new().await;
        crate::common::acquire::review_off(&rig.platform);
        rig.set_import_write_tags(false);
        let (acquire, fixed) = rig.serving_releases(all_releases.clone());
        let downloads = rig.downloads.clone();
        let music = rig.music.clone();
        let path = plant_tagged_fixture(
            &downloads.join("ro-tags"),
            "02 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "2"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[1].id),
            ],
        );
        fixed.serve(&downloads, &[path]);

        let task = NewTask {
            id: "t-single-ro".to_owned(),
            user_id: "u-ada".to_owned(),
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single.release_group_id.clone(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let details = TaskDetails {
            release_mbid: Some(single.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(single.id.clone()),
            edition_mode: Some(EditionMode::AnyOfGroup),
            ..TaskPlan::default()
        };
        acquire
            .journal
            .run("test.seed_ro", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-single-ro", &details, 1.0)?;
                store.set_task_plan("t-single-ro", &plan, 1.0)
            })
            .await
            .expect("seed ro");
        acquire.worker.run_once(1).await;
        acquire.worker.run_once(2).await;
        acquire.worker.wait_for_landings().await;

        let held_reasons: Vec<String> = acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-single-ro'",
            [],
        );
        assert_eq!(
            held_reasons,
            vec!["album_version_only"],
            "import_write_tags == false must hold single from parent as album_version_only"
        );
        let attempts = acquire
            .journal
            .read_attempts("t-single-ro")
            .await
            .expect("attempts");
        assert_eq!(attempts.len(), 1, "must settle without failover");
        let quarantine_count: i64 = acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM download_quarantine", []);
        assert_eq!(quarantine_count, 0, "must never quarantine");
        assert!(files_under(&music, "flac").is_empty());
    }

    // Case 6: `EffectivePolicy::LocalMetadata` destination root with `import_write_tags == true`
    // -> ImportError::ReadOnlyTags holds as Reason::AlbumVersionOnly, zero imports, zero failover,
    // zero quarantine.
    {
        let rig = LandingRig::builder()
            .root("music", "music", EffectivePolicy::LocalMetadata)
            .build()
            .await;
        crate::common::acquire::review_off(&rig.platform);
        rig.set_import_write_tags(true);
        let (acquire, fixed) = rig.serving_releases(all_releases);
        let downloads = rig.downloads.clone();
        let music = rig.music.clone();
        let path = plant_tagged_fixture(
            &downloads.join("localmeta"),
            "02 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "2"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[1].id),
            ],
        );
        fixed.serve(&downloads, &[path]);

        let task = NewTask {
            id: "t-single-localmeta".to_owned(),
            user_id: "u-ada".to_owned(),
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single.release_group_id.clone(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let details = TaskDetails {
            release_mbid: Some(single.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(single.id.clone()),
            edition_mode: Some(EditionMode::AnyOfGroup),
            ..TaskPlan::default()
        };
        acquire
            .journal
            .run("test.seed_localmeta", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-single-localmeta", &details, 1.0)?;
                store.set_task_plan("t-single-localmeta", &plan, 1.0)
            })
            .await
            .expect("seed localmeta");
        acquire.worker.run_once(1).await;
        acquire.worker.run_once(2).await;
        acquire.worker.wait_for_landings().await;

        let held_reasons: Vec<String> = acquire.db.db().column(
            "SELECT reason FROM acquire_held_files WHERE source_task_id = 't-single-localmeta'",
            [],
        );
        assert_eq!(
            held_reasons,
            vec!["album_version_only"],
            "LocalMetadata destination must hold single from parent as album_version_only"
        );
        let attempts = acquire
            .journal
            .read_attempts("t-single-localmeta")
            .await
            .expect("attempts");
        assert_eq!(attempts.len(), 1, "must settle without failover");
        let quarantine_count: i64 = acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM download_quarantine", []);
        assert_eq!(quarantine_count, 0, "must never quarantine");
        assert!(
            files_under(&music, "flac").is_empty(),
            "zero mis-tagged files may land in LocalMetadata root"
        );
    }
}

#[tokio::test]
async fn single_landing_pinned_no_duplicate_lookup_and_same_group_safe() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::landing::matching::{MatchState, find};
    use droppedneedle_acquire::landing::probe::probe_landed;
    use droppedneedle_acquire::landing::specs::Target;
    use droppedneedle_library::tags::save::read_document;
    use std::sync::Mutex;

    /// ReleaseSource that counts every `release(mbid)` lookup per MBID.
    struct ReleaseCountSource {
        inner: Releases,
        counts: Arc<Mutex<HashMap<String, usize>>>,
    }

    impl ReleaseSource for ReleaseCountSource {
        fn search<'a>(
            &'a self,
            title: &'a str,
            artist: &'a str,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.inner.search(title, artist)
        }

        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
            let key = mbid.trim().to_ascii_lowercase();
            *self.counts.lock().expect("counts").entry(key).or_insert(0) += 1;
            self.inner.release(mbid)
        }

        fn canonical_recording<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
            self.inner.canonical_recording(mbid)
        }
    }

    let lengths = fixture_lengths();
    let fixture_ms = lengths[0].expect("fixture 0 duration");
    let vana = CreditedArtist {
        id: mb(107, 0, 1),
        name: "Vana".to_owned(),
        sort_name: Some("Vana".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    let single_rg = mb(107, 1, 1);
    let single_rec_id = mb(107, 3, 1);
    let single_1track = Release {
        id: mb(107, 2, 1),
        release_group_id: single_rg.clone(),
        title: "Pray".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Single".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("Digital Media".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: mb(107, 4, 1),
            recording_id: single_rec_id.clone(),
            title: "Pray".to_owned(),
            artists: vec![vana.clone()],
            disc: 1,
            position: 1,
            absolute_position: 1,
            length_ms: Some(fixture_ms),
            isrcs: vec!["USVNA2500001".to_owned()],
            genres: Vec::new(),
        }],
        ..Release::default()
    };
    let single_2track_cd = Release {
        id: mb(107, 2, 2),
        release_group_id: single_rg.clone(),
        title: "Pray".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Single".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: mb(107, 4, 21),
                recording_id: single_rec_id.clone(),
                title: "Pray".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(fixture_ms),
                isrcs: vec!["USVNA2500001".to_owned()],
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: mb(107, 4, 22),
                recording_id: mb(107, 3, 22),
                title: "Pray (Instrumental)".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(fixture_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    };
    let parent = Release {
        id: mb(107, 2, 3),
        release_group_id: mb(107, 1, 2),
        title: "Bleeding Heart".to_owned(),
        artists: vec![vana.clone()],
        status: Some("Official".to_owned()),
        primary_type: Some("Album".to_owned()),
        barcode: Some("9999999999999".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: mb(107, 4, 31),
                recording_id: mb(107, 3, 31),
                title: "Intro".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(fixture_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: mb(107, 4, 32),
                recording_id: single_rec_id.clone(),
                title: "Pray".to_owned(),
                artists: vec![vana.clone()],
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(fixture_ms),
                isrcs: vec!["USVNA2500001".to_owned()],
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    };
    let all_releases = vec![
        single_1track.clone(),
        single_2track_cd.clone(),
        parent.clone(),
    ];
    let tag = |field, value: &str| TagEdit::new(field, vec![value.to_owned()]);

    // (a) EditionMode::Pinned 1-track single lands from parent album, retags as
    // single, seals album_identity, and calls `library.release(parent.id)` only once.
    {
        let rig = LandingRig::new().await;
        let counts = Arc::new(Mutex::new(HashMap::new()));
        let source: Arc<dyn ReleaseSource> = Arc::new(ReleaseCountSource {
            inner: Releases(all_releases.clone()),
            counts: counts.clone(),
        });
        let (acquire, _) = rig.serving(source);
        let downloads = rig.downloads.clone();
        let music = rig.music.clone();
        let path = plant_tagged_fixture(
            &downloads.join("Bleeding Heart (2026)"),
            "02 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "2"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                tag(TagField::MusicBrainzReleaseTrackId, &parent.tracks[1].id),
                tag(TagField::Barcode, "9999999999999"),
            ],
        );

        let task = NewTask {
            id: "t-single-pinned".to_owned(),
            user_id: "u-ada".to_owned(),
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single_1track.release_group_id.clone(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let details = TaskDetails {
            release_mbid: Some(single_1track.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(single_1track.id.clone()),
            edition_mode: Some(EditionMode::Pinned),
            ..TaskPlan::default()
        };
        acquire
            .journal
            .run("test.seed_pinned_single", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-single-pinned", &details, 1.0)?;
                store.set_task_plan("t-single-pinned", &plan, 1.0)
            })
            .await
            .expect("seed");
        let row = acquire
            .journal
            .read("test.get_pinned_single", |store| {
                store.get_task("t-single-pinned")
            })
            .await
            .expect("read")
            .expect("task");
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "Pinned 1-track single must accept and retag parent-album track: {report:?}"
        );
        assert_eq!(
            counts.lock().expect("counts").get(&parent.id).copied(),
            Some(1),
            "Pinned 1-track single must look up parent release at most once"
        );
        let flacs = files_under(&music, "flac");
        assert_eq!(flacs.len(), 1);
        let doc = read_document(track_file(&flacs[0])).expect("read tags");
        assert_eq!(
            doc.values.get(&TagField::Album),
            Some(&vec!["Pray".to_owned()])
        );
        assert_eq!(
            doc.values.get(&TagField::MusicBrainzReleaseId),
            Some(&vec![single_1track.id.clone()])
        );
        assert_eq!(doc.values.get(&TagField::Barcode), None);
    }

    // (b1) Unknown MUSICBRAINZ_ALBUMID (`Ok(None)`) must never be fetched twice
    // under either AnyOfGroup or Pinned.
    // (b2) Same-group multi-track sibling already in recalled releases must never
    // be fetched twice and must NOT trigger SingleFromParent.
    // Plus track-artist disagreement check (ALBUMARTIST = Vana, ARTIST = Unrelated Guest).
    {
        let rig = LandingRig::without_root().await;
        let counts = Arc::new(Mutex::new(HashMap::new()));
        let source: Arc<dyn ReleaseSource> = Arc::new(ReleaseCountSource {
            inner: Releases(all_releases.clone()),
            counts: counts.clone(),
        });
        let (acquire, _) = rig.serving(source);
        let downloads = rig.downloads.clone();

        let unknown_id = mb(107, 9, 99);
        let unknown_path = plant_tagged_fixture(
            &downloads,
            "unknown-release.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "2"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &unknown_id),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
            ],
        );
        let unknown_probed = probe_landed(std::slice::from_ref(&unknown_path), &[]);
        for mode in [EditionMode::AnyOfGroup, EditionMode::Pinned] {
            counts.lock().expect("counts").clear();
            let target = Target {
                artist_name: "Vana".to_owned(),
                album_title: "Pray".to_owned(),
                release_group_mbid: single_1track.release_group_id.clone(),
                release_mbid: Some(single_1track.id.clone()),
                edition_mode: mode,
                writes_tags: true,
                ..Target::default()
            };
            let _summary = find(acquire.landing.library().as_ref(), &target, &unknown_probed).await;
            assert_eq!(
                counts.lock().expect("counts").get(&unknown_id).copied(),
                Some(1),
                "{mode:?}: unknown MUSICBRAINZ_ALBUMID must be queried exactly once"
            );
        }

        // Same-group 2-track CD sibling: fetched once by recall(), never re-fetched,
        // and must NOT trigger SingleFromParent even with a qualified ALBUM tag.
        counts.lock().expect("counts").clear();
        let sibling_path = plant_tagged_fixture(
            &downloads,
            "same-group-2track.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Pray (From the Soundtrack)"),
                tag(TagField::TrackNumber, "1"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &single_2track_cd.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &single_2track_cd.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                tag(
                    TagField::MusicBrainzReleaseTrackId,
                    &single_2track_cd.tracks[0].id,
                ),
            ],
        );
        let sibling_probed = probe_landed(std::slice::from_ref(&sibling_path), &[]);
        let target = Target {
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single_1track.release_group_id.clone(),
            release_mbid: Some(single_1track.id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            writes_tags: false,
            ..Target::default()
        };
        let summary = find(acquire.landing.library().as_ref(), &target, &sibling_probed).await;
        assert_eq!(
            counts
                .lock()
                .expect("counts")
                .get(&single_2track_cd.id)
                .copied(),
            Some(1),
            "same-group multi-track sibling must be queried exactly once"
        );
        assert_eq!(
            summary.single_from_parent, None,
            "same-group multi-track sibling must never activate SingleFromParent"
        );

        // Split/producer album track: ALBUMARTIST matches Vana, but track ARTIST is
        // an unrelated artist -> must NOT activate SingleFromParent.
        let split_path = plant_tagged_fixture(
            &downloads,
            "split-artist.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Unrelated Guest"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Bleeding Heart"),
                tag(TagField::TrackNumber, "2"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &parent.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &parent.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
            ],
        );
        let split_probed = probe_landed(std::slice::from_ref(&split_path), &[]);
        let split_target = Target {
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single_1track.release_group_id.clone(),
            release_mbid: Some(single_1track.id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            writes_tags: true,
            ..Target::default()
        };
        let split_summary = find(
            acquire.landing.library().as_ref(),
            &split_target,
            &split_probed,
        )
        .await;
        assert_eq!(
            split_summary.single_from_parent, None,
            "unrelated track-level artist must not activate SingleFromParent"
        );
    }

    // (c) File already tagged with target single's MUSICBRAINZ_ALBUMID + qualified
    // ALBUM tag ("Pray (From the Soundtrack)") under import_write_tags == false
    // must NOT activate SingleFromParent and must NOT hold as AlbumVersionOnly.
    {
        let rig = LandingRig::new().await;
        rig.set_import_write_tags(false);
        let (acquire, _) = rig.serving_releases(all_releases);
        let downloads = rig.downloads.clone();
        let path = plant_tagged_fixture(
            &downloads.join("Pray (From the Soundtrack)"),
            "01 - Pray.flac",
            FIXTURES[0],
            &[
                tag(TagField::Title, "Pray"),
                tag(TagField::Artist, "Vana"),
                tag(TagField::AlbumArtist, "Vana"),
                tag(TagField::Album, "Pray (From the Soundtrack)"),
                tag(TagField::TrackNumber, "1"),
                tag(TagField::DiscNumber, "1"),
                tag(TagField::MusicBrainzReleaseId, &single_1track.id),
                tag(
                    TagField::MusicBrainzReleaseGroupId,
                    &single_1track.release_group_id,
                ),
                tag(TagField::MusicBrainzRecordingId, &single_rec_id),
                tag(
                    TagField::MusicBrainzReleaseTrackId,
                    &single_1track.tracks[0].id,
                ),
            ],
        );

        let probed = probe_landed(std::slice::from_ref(&path), &[]);
        let target = Target {
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single_1track.release_group_id.clone(),
            release_mbid: Some(single_1track.id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            writes_tags: false,
            ..Target::default()
        };
        let summary = find(acquire.landing.library().as_ref(), &target, &probed).await;
        assert_eq!(summary.state, MatchState::Matched);
        assert_eq!(
            summary.single_from_parent, None,
            "file already tagged as target single must not activate SingleFromParent"
        );

        let task = NewTask {
            id: "t-single-qualified".to_owned(),
            user_id: "u-ada".to_owned(),
            artist_name: "Vana".to_owned(),
            album_title: "Pray".to_owned(),
            release_group_mbid: single_1track.release_group_id.clone(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let details = TaskDetails {
            release_mbid: Some(single_1track.id.clone()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: Some(single_1track.id.clone()),
            edition_mode: Some(EditionMode::AnyOfGroup),
            ..TaskPlan::default()
        };
        acquire
            .journal
            .run("test.seed_qualified", move |store| {
                store.insert_task(&task, 1.0)?;
                store.set_task_details("t-single-qualified", &details, 1.0)?;
                store.set_task_plan("t-single-qualified", &plan, 1.0)
            })
            .await
            .expect("seed");
        let row = acquire
            .journal
            .read("test.get_qualified", |store| {
                store.get_task("t-single-qualified")
            })
            .await
            .expect("read")
            .expect("task");
        let report = acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.clone().into()],
                    files: vec![Reported::path(path)],
                },
                false,
            )
            .await;
        assert!(
            !matches!(
                report.result,
                LandingResult::Held {
                    code: Reason::AlbumVersionOnly,
                    ..
                }
            ),
            "target-single file with qualified ALBUM tag must never hold as AlbumVersionOnly: {report:?}"
        );
        assert_eq!(
            report.result,
            LandingResult::Imported { complete: true },
            "target-single file with qualified ALBUM tag must import cleanly: {report:?}"
        );
    }
}

/// A non-upgrade single-track download requested onto a partially owned
/// album (whose Manual or BestFit library copy is on a different pressing
/// lacking the requested recording) must not have its `release_mbid`
/// overwritten to that incompatible pressing and fail with `WrongTrack`.
/// When the library edition's release fetch fails, landing waits with
/// `MusicbrainzUnavailable` (never treats an outage as absence). A wrong
/// track on a release that DOES carry the requested recording is still
/// strictly rejected as `WrongTrack`.
#[tokio::test]
async fn partial_album_song_lands_without_wrong_track_when_library_edition_lacks_recording() {
    use droppedneedle_acquire::downloads::store::TaskDetails;
    use droppedneedle_acquire::edition::EditionMode;

    const REC_A: &str = "6d0b7a1e-0000-4000-8000-000000000101";
    const REC_BONUS: &str = "6d0b7a1e-0000-4000-8000-000000000102";
    const LIB_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000201";
    const DELUXE_RELEASE: &str = "6d0b7a1e-0000-4000-8000-000000000202";

    struct FailingReleaseSource {
        releases: Vec<Release>,
        fail_release: Option<String>,
    }
    impl ReleaseSource for FailingReleaseSource {
        fn search<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            let hits = self
                .releases
                .iter()
                .map(|r| ReleaseHit {
                    id: r.id.clone(),
                    release_group_id: r.release_group_id.clone(),
                    score: 100,
                    track_count: Some(r.tracks.len() as u32),
                    title: r.title.clone(),
                })
                .collect();
            Box::pin(async move { Ok(hits) })
        }
        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
            let fail = self
                .fail_release
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(mbid));
            let found = self.releases.iter().find(|r| r.answers_to(mbid)).cloned();
            Box::pin(async move {
                if fail {
                    Err(SourceError("simulated outage".to_owned()))
                } else {
                    Ok(found)
                }
            })
        }
        fn canonical_recording<'a>(
            &'a self,
            _mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
            Box::pin(async { Ok(None) })
        }
    }

    let tag = |field: TagField, value: &str| TagEdit::new(field, vec![value.to_owned()]);

    let run_case = |tag_name: &'static str,
                    decision_source: &'static str,
                    pin_task_release: bool,
                    fail_lib_fetch: bool,
                    land_wrong_track: bool| async move {
        let LandingRig {
            db,
            platform,
            library,
            music,
            downloads,
            root_id,
            ..
        } = LandingRig::builder().key_byte(13).build().await;
        save_policy(&platform.settings, |policy| {
            policy.quality_recipe =
                droppedneedle_kernel::runtime_config::sections::recipe_for_range(
                    "low",
                    "lossless",
                    &[],
                );
        });
        let root_id = root_id.expect("root id");

        // Seed a partially owned library album pinned on LIB_RELEASE (which only has REC_A).
        let lib_file = music
            .join("Portishead")
            .join("Dummy")
            .join("01 - Mysterons.flac");
        std::fs::create_dir_all(lib_file.parent().unwrap()).unwrap();
        std::fs::copy(fixture("flac_full_01.flac"), &lib_file).unwrap();
        let len_a = length_ms(&lib_file);

        let dl_file = if land_wrong_track {
            land_file(
                &downloads,
                "01 - Mysterons.flac",
                "flac_full_01.flac",
                "Mysterons",
                1,
            )
        } else {
            land_file(
                &downloads,
                "02 - Bonus Cut.flac",
                "flac_full_02.flac",
                "Bonus Cut",
                2,
            )
        };
        let len_bonus = length_ms(&dl_file);

        let mut lib_rel = release(LIB_RELEASE, GOOD_GROUP, &["Mysterons"], &[len_a]);
        lib_rel.tracks[0].recording_id = REC_A.to_owned();

        let mut deluxe_rel = release(
            DELUXE_RELEASE,
            GOOD_GROUP,
            &["Mysterons", "Bonus Cut"],
            &[len_a, len_bonus],
        );
        deluxe_rel.tracks[0].recording_id = REC_A.to_owned();
        deluxe_rel.tracks[1].recording_id = REC_BONUS.to_owned();

        if !land_wrong_track {
            save_tags(
                &dl_file,
                &[
                    tag(TagField::Title, "Bonus Cut"),
                    tag(TagField::Artist, "Portishead"),
                    tag(TagField::AlbumArtist, "Portishead"),
                    tag(TagField::Album, "Dummy"),
                    tag(TagField::TrackNumber, "2"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseGroupId, GOOD_GROUP),
                    tag(TagField::MusicBrainzReleaseId, DELUXE_RELEASE),
                    tag(TagField::MusicBrainzRecordingId, REC_BONUS),
                    tag(
                        TagField::MusicBrainzReleaseTrackId,
                        &deluxe_rel.tracks[1].id,
                    ),
                ],
            )
            .expect("tag bonus file");
        } else {
            save_tags(
                &dl_file,
                &[
                    tag(TagField::Title, "Mysterons"),
                    tag(TagField::Artist, "Portishead"),
                    tag(TagField::AlbumArtist, "Portishead"),
                    tag(TagField::Album, "Dummy"),
                    tag(TagField::TrackNumber, "1"),
                    tag(TagField::DiscNumber, "1"),
                    tag(TagField::MusicBrainzReleaseGroupId, GOOD_GROUP),
                    tag(TagField::MusicBrainzReleaseId, DELUXE_RELEASE),
                    tag(TagField::MusicBrainzRecordingId, REC_A),
                    tag(
                        TagField::MusicBrainzReleaseTrackId,
                        &deluxe_rel.tracks[0].id,
                    ),
                ],
            )
            .expect("tag wrong file");
        }

        let lib_path = lib_file.to_string_lossy().into_owned();
        db.write("test.seed_partial_library", move |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                 VALUES ('ar-p', 'Portishead', 'portishead', 'group', 1, 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES ('alb-p', '{root_id}', 'alb-p', 'Dummy', 'dummy', 'ar-p', 'automatic', 1, 1); \
                 INSERT INTO local_album_external_identities (local_album_id, release_group_mbid, \
                 release_mbid, decision_source, selected_at) \
                 VALUES ('alb-p', '{GOOD_GROUP}', '{LIB_RELEASE}', '{decision_source}', 1); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, disc_number, track_number, \
                 title, title_folded, artist_name, artist_name_folded, album_title, album_title_folded, \
                 duration_seconds, availability, file_format, ingest_source, imported_at, membership_source) \
                 VALUES ('lt-a', 'alb-p', '{root_id}', '{lib_path}', 'Portishead/Dummy/01 - Mysterons.flac', \
                 'hash-a', 100, 1, 's1', 1, 1, 'Mysterons', 'mysterons', 'Portishead', 'portishead', \
                 'Dummy', 'dummy', 3.0, 'indexed', 'flac', 'scan', 1, 'automatic');"
            ))?;
            Ok(())
        })
        .await
        .expect("seed partial library");

        let source = Arc::new(FailingReleaseSource {
            releases: vec![lib_rel, deluxe_rel],
            fail_release: fail_lib_fetch.then(|| LIB_RELEASE.to_owned()),
        });
        let (acquire, _) = acquire_serving(
            &platform,
            &library,
            Arc::new(LibraryLanding::new(&library, every_priority(source))),
        );
        let task_id = format!("t-{tag_name}");
        let task = NewTask {
            id: task_id.clone(),
            user_id: "u-ada".to_owned(),
            artist_name: "Portishead".to_owned(),
            album_title: "Dummy".to_owned(),
            release_group_mbid: GOOD_GROUP.to_owned(),
            origin: "user".to_owned(),
            retry_count: 0,
        };
        let task_release = pin_task_release.then(|| DELUXE_RELEASE.to_owned());
        let details = TaskDetails {
            release_mbid: task_release.clone(),
            track_title: Some("Bonus Cut".to_owned()),
            ..Default::default()
        };
        let plan = TaskPlan {
            release_mbid: task_release,
            edition_mode: Some(EditionMode::AnyOfGroup),
            ..TaskPlan::default()
        };
        let tid = task_id.clone();
        acquire
            .journal
            .run("test.seed_partial_track", move |store| {
                store.insert_track_task(&task, REC_BONUS, 1.0)?;
                store.set_task_details(&tid, &details, 1.0)?;
                store.set_task_plan(&tid, &plan, 1.0)
            })
            .await
            .expect("seed track task");
        let row = acquire
            .journal
            .read_task(&task_id)
            .await
            .expect("read")
            .expect("task");
        acquire
            .landing
            .land(
                &row,
                None,
                Landed {
                    mounts: vec![downloads.into()],
                    files: vec![Reported::path(dl_file)],
                },
                false,
            )
            .await
    };

    // 1. Manual library copy lacking REC_BONUS: lands cleanly on DELUXE_RELEASE.
    let manual = run_case("partial-track-manual", "manual", true, false, false).await;
    assert_eq!(
        manual.result,
        LandingResult::Imported { complete: true },
        "track on deluxe pressing must import over Manual library copy lacking recording: {manual:?}"
    );

    // 2. BestFit library copy lacking REC_BONUS with unpinned track ask (`release_mbid: None`),
    // matching real `file_request_batch` track asks: keeps `EditionMode::AnyOfGroup` without
    // adopting incompatible `LIB_RELEASE` and lands cleanly on DELUXE_RELEASE.
    let best_fit = run_case("partial-track-bestfit", "automatic", false, false, false).await;
    assert_eq!(
        best_fit.result,
        LandingResult::Imported { complete: true },
        "unpinned track on deluxe pressing must import over BestFit library copy lacking recording: {best_fit:?}"
    );

    // 3. Release fetch failure for library edition: waits temporarily as MusicbrainzUnavailable.
    let outage = run_case("partial-track-outage", "manual", true, true, false).await;
    assert!(
        matches!(
            outage.result,
            LandingResult::Rejected(Rejection {
                code: Reason::MusicbrainzUnavailable,
                disposition: Disposition::Temporary,
                ..
            })
        ),
        "unreadable library release must wait as temporary MusicbrainzUnavailable: {outage:?}"
    );

    // 4. Wrong track on a release carrying REC_BONUS still rejects strictly as WrongTrack.
    let wrong = run_case("partial-track-wrong", "manual", true, false, true).await;
    assert!(
        matches!(
            wrong.result,
            LandingResult::Rejected(Rejection {
                code: Reason::WrongTrack,
                ..
            })
        ),
        "wrong track must still reject strictly as WrongTrack: {wrong:?}"
    );
}

/// Unmeasured headerless-VBR MP3 duration estimates must not trigger permanent
/// `Reason::WrongTrack` rejections, false duration-based artist conflicts, or
/// ISRC/single-from-parent duration vetoes, while genuine measured mismatches
/// continue to reject strictly.
#[tokio::test]
async fn unmeasured_vbr_not_wrong_track_measured_still_rejects() {
    use droppedneedle_acquire::edition::EditionMode;
    use droppedneedle_acquire::landing::matching::{
        FoundRelease, MatchState, MatchSummary, SiblingCheck, SingleFromParent, find,
    };
    use droppedneedle_acquire::landing::probe::{LandedFile, Landing};
    use droppedneedle_acquire::landing::specs::{
        QualityPolicy, Subject, Target, Verdict, artist_conflict, artist_mismatch_proof,
        match_specs, run, worst,
    };
    use droppedneedle_library::matching::score::match_release;
    use droppedneedle_library::tags::read::{EditionTags, HeaderInfo};
    use droppedneedle_library::tags::{AudioFormat, AudioTag};

    let track_rec = mb(98, 3, 1);
    let track_rt = mb(98, 4, 1);
    let rel_id = mb(98, 2, 1);
    let rg_id = mb(98, 1, 1);
    let artist_id = mb(98, 0, 1);

    let make_release = |artist: &str, title: &str, track_title: &str, length_ms: u64| Release {
        id: rel_id.clone(),
        release_group_id: rg_id.clone(),
        title: title.to_owned(),
        artists: vec![CreditedArtist {
            id: artist_id.clone(),
            name: artist.to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        status: Some("Official".to_owned()),
        primary_type: Some("Single".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("Digital Media".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: track_rt.clone(),
            recording_id: track_rec.clone(),
            title: track_title.to_owned(),
            artists: vec![CreditedArtist {
                id: artist_id.clone(),
                name: artist.to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            }],
            disc: 1,
            position: 1,
            absolute_position: 1,
            length_ms: Some(length_ms),
            isrcs: vec!["USVBR2400001".to_owned()],
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };

    let make_file = |artist: &str,
                     title: &str,
                     album: &str,
                     duration_seconds: f64,
                     duration_measured: bool,
                     rec: Option<&str>,
                     isrcs: &[&str]| LandedFile {
        path: PathBuf::from("01.mp3"),
        format: AudioFormat::Mp3,
        tag: AudioTag {
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: album.to_owned(),
            album_artist: Some(artist.to_owned()),
            track_number: 1,
            disc_number: 1,
            musicbrainz_recording_id: rec.map(str::to_owned),
            edition: EditionTags {
                isrcs: isrcs.iter().map(|s| (*s).to_owned()).collect(),
                ..EditionTags::default()
            },
            ..AudioTag::default()
        },
        header: HeaderInfo {
            duration_seconds: Some(duration_seconds),
            bitrate_kbps: Some(192),
            duration_measured,
            ..HeaderInfo::default()
        },
        size_bytes: 5_000_000,
    };

    // 1. `RightTrack` / `wrong_track` (`specs.rs:2085`):
    //    Unmeasured VBR MP3 with 2x estimated duration (400s vs 200s) is ACCEPTED;
    //    measured 400s vs 200s is permanently REJECTED as `Reason::WrongTrack`.
    let release = make_release("Portishead", "Roads", "Roads", 200_000);
    let track_target = Target {
        artist_name: "Portishead".to_owned(),
        album_title: "Roads".to_owned(),
        release_group_mbid: rg_id.clone(),
        release_mbid: Some(rel_id.clone()),
        edition_mode: EditionMode::AnyOfGroup,
        is_track: true,
        recording_mbid: Some(track_rec.clone()),
        track_title: Some("Roads".to_owned()),
        ..Target::default()
    };

    let eval_right_track = |duration_measured: bool| {
        let file = make_file(
            "Portishead",
            "Roads",
            "Roads",
            400.0,
            duration_measured,
            Some(&track_rec),
            &["USVBR2400001"],
        );
        let landing = Landing {
            audio: vec![file],
            ..Landing::default()
        };
        let local =
            droppedneedle_acquire::landing::matching::local_album(&landing.audio, &track_target);
        let scored = match_release(&local, &release, &HashMap::new());
        let summary = MatchSummary {
            state: MatchState::Matched,
            found: Some(FoundRelease {
                release: release.clone(),
                scored,
            }),
            considered: Vec::new(),
            owned: OwnedTracks::default(),
            album_copies: HashMap::new(),
            set_aside: HashMap::new(),
            other_album: None,
            preferred_group: None,
            sibling_check: SiblingCheck::None,
            single_from_parent: None,
        };
        let policy = QualityPolicy::default();
        let subject = Subject {
            target: &track_target,
            landing: &landing,
            policy: &policy,
            matched: Some(&summary),
            heard: None,
        };
        let checks = run(&match_specs(), &subject);
        worst(&checks).cloned()
    };

    assert!(
        eval_right_track(false).is_none(),
        "unmeasured VBR estimate must not reject as WrongTrack: {:?}",
        eval_right_track(false)
    );
    assert!(
        matches!(
            eval_right_track(true),
            Some(Verdict::Reject(Rejection {
                code: Reason::WrongTrack,
                disposition: Disposition::Permanent,
                ..
            }))
        ),
        "measured 200s mismatch must permanently reject as WrongTrack: {:?}",
        eval_right_track(true)
    );

    // 2. `artist_conflict` (`specs.rs:1969`):
    //    Same track title with different artist tag and 2x duration estimate:
    //    unmeasured does NOT trigger duration-based conflict; measured DOES.
    let conflict_for = |measured: bool| {
        let file = make_file(
            "Different Artist",
            "Roads",
            "Roads",
            400.0,
            measured,
            None,
            &["USVBR2400001"],
        );
        let landing = Landing {
            audio: vec![file],
            ..Landing::default()
        };
        let album_target = Target {
            artist_name: "Portishead".to_owned(),
            album_title: "Roads".to_owned(),
            release_group_mbid: rg_id.clone(),
            release_mbid: Some(rel_id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            ..Target::default()
        };
        let local =
            droppedneedle_acquire::landing::matching::local_album(&landing.audio, &album_target);
        let scored = match_release(&local, &release, &HashMap::new());
        let pair = scored.pairs.first().cloned().unwrap_or(
            droppedneedle_library::matching::score::TrackPair {
                local: 0,
                track: 0,
                distance: 0.0,
                support: droppedneedle_library::matching::score::Support::Description,
            },
        );
        let found = FoundRelease {
            release: release.clone(),
            scored,
        };
        artist_conflict(&album_target, &landing, &found, &pair)
    };
    assert!(
        conflict_for(false).is_none(),
        "unmeasured VBR duration must not trigger duration-based artist conflict"
    );
    assert!(
        conflict_for(true).is_some(),
        "measured duration mismatch must still trigger artist conflict"
    );

    // 3. `isrc_confirms` via `artist_mismatch_proof` (`specs.rs:1488`):
    //    Matching ISRC confirms artist mismatch for unmeasured VBR (220s vs 200s,
    //    >10s LENGTH_GRACE_SECS), while measured 220s vs 200s still fails ISRC
    //    confirmation even though artist_only_mismatch holds for both.
    let isrc_release = make_release("The Portishead Experience", "Roads", "Roads", 200_000);
    let isrc_confirms_for = |measured: bool| {
        let file = make_file(
            "Portishead",
            "Roads",
            "Roads",
            220.0,
            measured,
            None,
            &["USVBR2400001"],
        );
        let landing = Landing {
            audio: vec![file],
            ..Landing::default()
        };
        let album_target = Target {
            artist_name: "The Portishead Experience".to_owned(),
            album_title: "Roads".to_owned(),
            release_group_mbid: rg_id.clone(),
            release_mbid: Some(rel_id.clone()),
            edition_mode: EditionMode::AnyOfGroup,
            ..Target::default()
        };
        let local =
            droppedneedle_acquire::landing::matching::local_album(&landing.audio, &album_target);
        let scored = match_release(&local, &isrc_release, &HashMap::new());
        let found = FoundRelease {
            release: isrc_release.clone(),
            scored,
        };
        assert!(
            droppedneedle_acquire::landing::specs::artist_only_mismatch(
                &album_target,
                &landing,
                &found,
            ),
            "artist_only_mismatch must hold for measured={measured} so isrc_confirms is tested"
        );
        artist_mismatch_proof(&album_target, &landing, &found, None)
    };
    assert!(
        isrc_confirms_for(false).is_some(),
        "unmeasured VBR estimate must not veto ISRC artist-mismatch proof"
    );
    assert!(
        isrc_confirms_for(true).is_none(),
        "measured >10s mismatch must still veto ISRC confirmation"
    );

    // 4. `single_from_parent` (`landing/matching.rs:631`):
    //    ISRC proof2 succeeds on unmeasured VBR (400s vs 200s) and fails on measured 400s;
    //    untagged proof4 stays strict when unmeasured (does NOT accept without measured length).
    let parent_rg = mb(98, 1, 2);
    let parent_rel_id = mb(98, 2, 2);
    let parent_rec = mb(98, 3, 2);
    let parent_release = Release {
        id: parent_rel_id.clone(),
        release_group_id: parent_rg.clone(),
        title: "Dummy".to_owned(),
        artists: release.artists.clone(),
        status: Some("Official".to_owned()),
        primary_type: Some("Album".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: mb(98, 4, 2),
                recording_id: parent_rec.clone(),
                title: "Roads".to_owned(),
                artists: release.artists.clone(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(200_000),
                isrcs: vec!["USVBR2400001".to_owned()],
                ..ReleaseTrack::default()
            },
            ReleaseTrack {
                id: mb(98, 4, 3),
                recording_id: mb(98, 3, 3),
                title: "Mysterons".to_owned(),
                artists: release.artists.clone(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(300_000),
                ..ReleaseTrack::default()
            },
        ],
        ..Release::default()
    };
    let rig = LandingRig::new().await;
    let sources: Arc<dyn ReleaseSource> =
        Arc::new(Releases(vec![release.clone(), parent_release.clone()]));
    let library = LibraryLanding::new(&rig.library, every_priority(sources));
    let single_target = Target {
        artist_name: "Portishead".to_owned(),
        album_title: "Roads".to_owned(),
        release_group_mbid: rg_id.clone(),
        release_mbid: Some(rel_id.clone()),
        edition_mode: EditionMode::AnyOfGroup,
        is_track: false,
        writes_tags: true,
        ..Target::default()
    };

    let run_single_parent = |measured: bool, isrcs: &[&str]| {
        let mut f = make_file("Portishead", "Roads", "Dummy", 400.0, measured, None, isrcs);
        f.tag.musicbrainz_release_id = Some(parent_rel_id.clone());
        let landing = Landing {
            audio: vec![f],
            ..Landing::default()
        };
        let lib = &library;
        let tgt = &single_target;
        async move { find(lib, tgt, &landing).await }
    };

    let isrc_unmeasured = run_single_parent(false, &["USVBR2400001"]).await;
    assert!(
        matches!(
            isrc_unmeasured.single_from_parent,
            Some(SingleFromParent::Retag { .. })
        ),
        "unmeasured VBR with matching ISRC must pass single_from_parent proof2: {isrc_unmeasured:?}"
    );
    let isrc_measured_bad = run_single_parent(true, &["USVBR2400001"]).await;
    assert!(
        isrc_measured_bad.single_from_parent.is_none(),
        "measured 400s vs 200s must still fail single_from_parent proof2: {isrc_measured_bad:?}"
    );
    let untagged_unmeasured = run_single_parent(false, &[]).await;
    assert!(
        untagged_unmeasured.single_from_parent.is_none(),
        "untagged unmeasured VBR must NOT pass proof4 without measured length: {untagged_unmeasured:?}"
    );
}

/// Holding files re-checks `already_held_files` inside the write transaction:
/// an entry currently in `placing` (being expired or discarded) is never trusted
/// as durable, and a row deleted between the read-pool pre-check and the write
/// transaction is copied and re-committed instead of returning `held == 1` with
/// nothing on disk.
#[tokio::test]
async fn hold_rechecks_already_held_inside_write_tx() {
    use droppedneedle_acquire::held::store::{
        EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
    };
    use droppedneedle_acquire::landing::hold::{HoldItem, hold};
    use droppedneedle_acquire::test_support::hold_before_write;

    let (acquire, dir, _auth) = bare_acquire().await;
    let downloads = dir.join("downloads").canonicalize().unwrap_or_else(|_| {
        std::fs::create_dir_all(dir.join("downloads")).expect("downloads dir");
        dir.join("downloads").canonicalize().expect("canonical")
    });
    let held_dir = dir.join("held-toctou");
    std::fs::create_dir_all(&held_dir).expect("held dir");
    let src = downloads.join("01.flac");
    std::fs::write(&src, b"track-one-audio").expect("source file");

    let entry = NewEntry {
        user_id: Some("u-ada".to_owned()),
        origin: EntryOrigin::Download,
        key: GroupKey::Album(GOOD_GROUP.to_owned()),
        release_group_mbid: Some(GOOD_GROUP.to_owned()),
        recording_mbid: None,
        drop_item_id: None,
        artist_name: Some("Portishead".to_owned()),
        album_title: Some("Dummy".to_owned()),
    };
    let make_file =
        |name: &str| NewFile::new(HeldRoot::Held, name, Reason::TagMismatch, "soulseek");

    // 1. Existing held row in a `placing` entry (mid-discard / mid-expire) must
    //    never be counted as durable: `hold()` must return 0 so sources stay safe.
    let seeded_entry = entry.clone();
    let seeded_file = make_file("existing_01.flac");
    let entry_id = acquire
        .db
        .write("test.seed_placing", move |tx| {
            let rows = HeldRows::new(tx);
            let (entry_id, _) = rows.hold(&seeded_entry, &[seeded_file], 1_000)?;
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'placing' WHERE id = ?1",
                [entry_id],
            )?;
            Ok(entry_id)
        })
        .await
        .expect("seed placing entry");

    let mut item_for_placing = make_file("01.flac");
    item_for_placing.original_name = "existing_01.flac".to_owned();
    let held_during_placing = hold(
        &acquire.db,
        &held_dir,
        std::slice::from_ref(&downloads),
        &entry,
        vec![HoldItem {
            source: src.clone(),
            file: item_for_placing.clone(),
        }],
    )
    .await;
    assert_eq!(
        held_during_placing, 0,
        "an entry in state='placing' must never count existing SAME_FILE hits as durable"
    );

    // 2. Deterministic vanish between read-pool pre-check and Pass 0 write tx:
    //    return entry to `held`, delete the held row inside `before_write` right
    //    after `downloads.held_known` reads `[true]`, and verify Pass 0 detects
    //    the vanish and completes the bounded 1-retry copy & commit.
    acquire
        .db
        .write("test.reopen_entry", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'held' WHERE id = ?1",
                [entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("reopen entry");

    let db_delete = acquire.db.clone();
    let held_after_vanish = hold_before_write(
        &acquire.db,
        &held_dir,
        std::slice::from_ref(&downloads),
        &entry,
        vec![HoldItem {
            source: src.clone(),
            file: item_for_placing.clone(),
        }],
        move || async move {
            db_delete
                .write("test.vanish_before_write", move |tx| {
                    tx.execute(
                        "UPDATE acquire_held_files SET state = 'discarded', resolved_at = 2000 \
                         WHERE entry_id = ?1",
                        [entry_id],
                    )?;
                    tx.execute(
                        "UPDATE acquire_held_entries SET state = 'resolved', resolved_at = 2000 \
                         WHERE id = ?1",
                        [entry_id],
                    )?;
                    Ok(())
                })
                .await
                .expect("discard commits between read and write");
        },
    )
    .await;

    assert_eq!(
        held_after_vanish, 1,
        "hold must recover via bounded 1-retry"
    );
    let live_paths: Vec<String> = acquire.db.db().column(
        "SELECT f.path FROM acquire_held_files f \
         JOIN acquire_held_entries e ON e.id = f.entry_id \
         WHERE f.state = 'held' AND e.state IN ('held', 'placing')",
        [],
    );
    assert_eq!(
        live_paths.len(),
        1,
        "a durable held file row must exist after the bounded retry: {live_paths:?}"
    );
    assert!(
        held_dir.join(&live_paths[0]).is_file(),
        "the re-copied held file must exist on disk at {}",
        live_paths[0]
    );

    // 2b. Expiry boundary when `copied_files` is empty: a non-expired entry's
    //     expiry is left untouched (zero extra WAL writes), while an entry that
    //     has reached `expires_at <= now` is extended inside Pass 0 so
    //     `expire_due` cannot prune it immediately after `hold` returns `1`.
    let live_entry_id: i64 = acquire.db.db().one(
        "SELECT id FROM acquire_held_entries WHERE state = 'held'",
        [],
    );
    let initial_expiry: i64 = acquire.db.db().one(
        "SELECT expires_at FROM acquire_held_entries WHERE id = ?1",
        [live_entry_id],
    );
    let confirmed_non_expired = hold(
        &acquire.db,
        &held_dir,
        std::slice::from_ref(&downloads),
        &entry,
        vec![HoldItem {
            source: src.clone(),
            file: item_for_placing.clone(),
        }],
    )
    .await;
    assert_eq!(confirmed_non_expired, 1);
    let after_non_expired: i64 = acquire.db.db().one(
        "SELECT expires_at FROM acquire_held_entries WHERE id = ?1",
        [live_entry_id],
    );
    assert_eq!(
        after_non_expired, initial_expiry,
        "non-expired confirmation must not rewrite expires_at"
    );

    let now_ms = acquire.db.clock().now_ms();
    acquire
        .db
        .write("test.at_expiry_boundary", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET expires_at = ?2 WHERE id = ?1",
                rusqlite::params![live_entry_id, now_ms],
            )?;
            Ok(())
        })
        .await
        .expect("set entry at expiry boundary");
    let confirmed_at_expiry = hold(
        &acquire.db,
        &held_dir,
        std::slice::from_ref(&downloads),
        &entry,
        vec![HoldItem {
            source: src.clone(),
            file: item_for_placing.clone(),
        }],
    )
    .await;
    assert_eq!(confirmed_at_expiry, 1);
    let extended_expiry: i64 = acquire.db.db().one(
        "SELECT expires_at FROM acquire_held_entries WHERE id = ?1",
        [live_entry_id],
    );
    assert!(
        extended_expiry > now_ms,
        "confirmation at expires_at <= now must extend expiry ({extended_expiry} vs {now_ms})"
    );

    // 3. Vanish between read & write when the source is also gone on retry:
    //    bounded retry fails to copy and returns 0 (`unheld == 1`) so callers
    //    preserve source files rather than deleting them.
    let db_delete2 = acquire.db.clone();
    let src_to_remove = src.clone();
    let held_when_retry_cannot_copy = hold_before_write(
        &acquire.db,
        &held_dir,
        std::slice::from_ref(&downloads),
        &entry,
        vec![HoldItem {
            source: src,
            file: item_for_placing,
        }],
        move || async move {
            db_delete2
                .write("test.vanish_and_lose_source", |tx| {
                    tx.execute(
                        "UPDATE acquire_held_files SET state = 'discarded', resolved_at = 3000 \
                         WHERE state = 'held'",
                        [],
                    )?;
                    tx.execute(
                        "UPDATE acquire_held_entries SET state = 'resolved', resolved_at = 3000 \
                         WHERE state IN ('held', 'placing')",
                        [],
                    )?;
                    Ok(())
                })
                .await
                .expect("discard second entry");
            std::fs::remove_file(&src_to_remove).expect("remove source before retry copy");
        },
    )
    .await;
    assert_eq!(
        held_when_retry_cannot_copy, 0,
        "failed retry copy must be excluded from returned held count"
    );
}

/// An import folder overlapping a download client's folder in either direction
/// (nested inside OR holding it) is refused by its own guard and must never be
/// placed in `skipped` where it would drop every download there.
#[tokio::test]
async fn nested_refused_import_folder_never_skips_downloads() {
    use droppedneedle_kernel::runtime_config::sections::ImportFolder;

    let (acquire, dir, _auth) = bare_acquire().await;
    let mount = dir.join("downloads");
    let file = land_file(
        &mount.join("music").join("job"),
        "01.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    for (case, import_dir) in [("inside", mount.join("music")), ("holding", dir.clone())] {
        let settings = dir.join(format!("settings-import-{case}"));
        std::fs::create_dir_all(&settings).expect("settings dir");
        let store =
            droppedneedle_acquire::test_support::scratch_settings(&settings).expect("settings");
        store
            .save_blocking(ImportFolder {
                path: import_dir.to_string_lossy().into_owned(),
            })
            .expect("import folder saves");
        let landing = droppedneedle_acquire::landing::LandingService::new(
            acquire.journal.clone(),
            acquire.landing.library().clone(),
            store.live(),
            dir.join("held"),
            store.live(),
            store.live(),
        );
        let task_id = format!("t-import-overlap-{case}");
        let task = new_task(&task_id, GOOD_GROUP);
        acquire
            .journal
            .run("test.seed", move |store| store.insert_task(&task, 1.0))
            .await
            .expect("task");
        let task = acquire.journal.read_task(&task_id).await.unwrap().unwrap();
        let landed = Landed {
            mounts: vec![mount.clone().into()],
            files: vec![Reported::path(file.clone())],
        };
        let LandingResult::Rejected(rejection) =
            landing.land(&task, None, landed, false).await.result
        else {
            panic!("{case}: this rig's MusicBrainz is closed, so the landing stops");
        };
        assert_eq!(
            rejection.code,
            Reason::MusicbrainzUnavailable,
            "{case}: overlapping import folder must never skip downloads (got {:?})",
            rejection.code
        );
        assert!(file.exists(), "{case}");
    }
}

/// `LibraryLanding::placed_sources` escapes non-alphanumeric staging names
/// through `import_staging::staging_rel` (`safe_name`), matching committed rows
/// and returning `Ok(None)` while an unsettled publish exists under that folder.
#[tokio::test]
async fn placed_sources_uses_safe_name_staging_rel() {
    let rig = LandingRig::new().await;
    let landing = LibraryLanding::new(&rig.library, every_priority(Arc::new(Releases(vec![]))));

    let source_rel = format!(
        "{}import/task_abc_1/00_01.flac",
        droppedneedle_library::publish::HIDDEN_PREFIX
    );
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    rig.db
        .write("test.seed_publish_journal", move |tx| {
            tx.execute(
                "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, \
                 source_rel, dest_root, dest_rel, staged, source_sha256, staged_sha256, \
                 state, seq, commit_as) \
                 VALUES ('j-1', 'b-1', 'audio', 'r1', ?1, 'r1', 'Artist/Album/01.flac', \
                 'staged/01', ?2, ?2, 'cleaned', 0, 'imported')",
                rusqlite::params![source_rel, sha],
            )?;
            Ok(())
        })
        .await
        .expect("seed committed journal row");

    let placed = landing
        .placed_sources("task:abc/1")
        .await
        .expect("placed_sources succeeds");
    assert_eq!(
        placed.as_ref().map(|hashes| hashes.contains(sha)),
        Some(true),
        "placed_sources must escape 'task:abc/1' via safe_name() to match task_abc_1: {placed:?}"
    );

    let open_rel = format!(
        "{}import/task_abc_1/01_02.flac",
        droppedneedle_library::publish::HIDDEN_PREFIX
    );
    rig.db
        .write("test.seed_open_journal", move |tx| {
            tx.execute(
                "INSERT INTO library_publish_journal (id, bundle_id, kind, source_root, \
                 source_rel, dest_root, dest_rel, staged, source_sha256, staged_sha256, \
                 state, seq, commit_as) \
                 VALUES ('j-2', 'b-2', 'audio', 'r1', ?1, 'r1', 'Artist/Album/02.flac', \
                 'staged/02', ?2, ?2, 'staged', 0, 'imported')",
                rusqlite::params![open_rel, sha],
            )?;
            Ok(())
        })
        .await
        .expect("seed unsettled journal row");

    let unsettled = landing
        .placed_sources("task:abc/1")
        .await
        .expect("placed_sources succeeds while unsettled");
    assert_eq!(
        unsettled, None,
        "unsettled publish under safe_name folder must return Ok(None)"
    );
}

#[tokio::test]
async fn held_list_paginates_by_cursor_with_total_and_rejects_bad_cursor() {
    use axum::http::StatusCode;

    let rig = LandingRig::new().await;
    let acquire = rig.acquire_over(Arc::new(Releases(vec![])));
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);

    // Seed 3 open held entries with distinct timestamps.
    acquire
        .db
        .write("test.seed_held_page", |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
                 VALUES ('u-ada', 'Ada', 'user', 0)",
                [],
            )?;
            for (idx, ts) in [(1_i64, 1_000_i64), (2, 2_000), (3, 3_000)] {
                tx.execute(
                    "INSERT INTO acquire_held_entries (id, user_id, origin, group_key,
                     artist_name, album_title, state, created_at, expires_at)
                     VALUES (?1, 'u-ada', 'download', ?2, 'Artist', ?3, 'held', ?4, ?5)",
                    rusqlite::params![
                        idx,
                        format!("task:t-{idx}"),
                        format!("Album {idx}"),
                        ts,
                        ts + 86_400_000,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name,
                     source, reason, state, created_at)
                     VALUES (?1, ?1, 'held', ?2, ?3, 'soulseek', 'tag_mismatch', 'held', ?4)",
                    rusqlite::params![
                        idx,
                        format!("t-{idx}/01.flac"),
                        format!("01-{idx}.flac"),
                        ts
                    ],
                )?;
            }
            Ok(())
        })
        .await
        .expect("seed held entries");

    let (status, p1) = held_call(&acquire, "GET", "/api/v3/held?limit=2", None, ada).await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    assert_eq!(p1["total"], 3, "{p1}");
    let p1_ids: Vec<i64> = p1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(p1_ids, vec![3, 2], "newest first: {p1}");
    let cursor = p1["next_cursor"].as_str().expect("next_cursor present");

    let (status, p2) = held_call(
        &acquire,
        "GET",
        &format!("/api/v3/held?limit=2&cursor={cursor}"),
        None,
        ada,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert_eq!(p2["total"], 3, "{p2}");
    let p2_ids: Vec<i64> = p2["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(p2_ids, vec![1], "second page has remaining entry: {p2}");
    assert!(p2["next_cursor"].is_null(), "last page ends cursor: {p2}");

    let (bad_status, bad_body) =
        held_call(&acquire, "GET", "/api/v3/held?cursor=!!!bad!!!", None, ada).await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST, "{bad_body}");
}

#[tokio::test]
async fn held_list_entry_id_filter_keeps_owner_and_admin_scope() {
    use axum::http::StatusCode;

    let rig = LandingRig::new().await;
    let acquire = rig.acquire_over(Arc::new(Releases(vec![])));
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let bob = &test_principal("u-bob", Role::User, "sess-bob", SessionKind::Standard);
    let admin = &test_principal("u-root", Role::Admin, "sess-root", SessionKind::Standard);

    acquire
        .db
        .write("test.seed_held_entry_id", |tx| {
            for (id, name) in [("u-ada", "Ada"), ("u-bob", "Bob"), ("u-root", "Root")] {
                tx.execute(
                    "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
                     VALUES (?1, ?2, 'user', 0)",
                    rusqlite::params![id, name],
                )?;
            }
            for (id, owner, origin, expires) in [
                (1_i64, Some("u-ada"), "download", Some(2_i64)),
                (2, Some("u-bob"), "download", Some(2)),
                (3, None, "import_folder", None),
            ] {
                tx.execute(
                    "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, \
                     artist_name, album_title, state, created_at, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, 'Artist', ?5, 'held', 1, ?6)",
                    rusqlite::params![
                        id,
                        owner,
                        origin,
                        format!("task:t-{id}"),
                        format!("Album {id}"),
                        expires,
                    ],
                )?;
            }
            Ok(())
        })
        .await
        .expect("seed held entries");

    let ids = |body: &serde_json::Value| -> Vec<i64> {
        body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|entry| entry["id"].as_i64().expect("id"))
            .collect()
    };

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?entry_id=1", None, ada).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(ids(&body), vec![1], "{body}");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?entry_id=2", None, ada).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 0,
        "another user's entry is not listed: {body}"
    );
    assert!(ids(&body).is_empty(), "{body}");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?entry_id=3", None, ada).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "ownerless entry is admin-only: {body}");
    assert!(ids(&body).is_empty(), "{body}");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?entry_id=1", None, bob).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "non-admin asking for Ada's entry: {body}");
    assert!(ids(&body).is_empty(), "{body}");

    let (status, body) = held_call(
        &acquire,
        "GET",
        "/api/v3/held?all=true&entry_id=1",
        None,
        admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(ids(&body), vec![1], "{body}");

    let (status, body) = held_call(
        &acquire,
        "GET",
        "/api/v3/held?all=true&entry_id=3",
        None,
        admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(ids(&body), vec![3], "{body}");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held?entry_id=1", None, admin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 0,
        "admin without all=true stays on own entries: {body}"
    );
    assert!(ids(&body).is_empty(), "{body}");

    let (status, body) = held_call(
        &acquire,
        "GET",
        "/api/v3/held?all=true&entry_id=999",
        None,
        admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 0, "missing entry is an empty page: {body}");
    assert!(ids(&body).is_empty(), "{body}");
}

struct HearsDetailed {
    recording_id: &'static str,
    title: Option<&'static str>,
    artist: Option<&'static str>,
    score: f64,
}

impl FingerprintSource for HearsDetailed {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [droppedneedle_library::identify::models::LocalTrackFacts],
        _priority: droppedneedle_providers::RequestPriority,
    ) -> BoxFuture<
        'a,
        Result<
            droppedneedle_library::identify::sources::AudioMatches,
            droppedneedle_library::identify::sources::AcoustIdUnavailable,
        >,
    > {
        Box::pin(async { Ok(Default::default()) })
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: droppedneedle_providers::RequestPriority,
    ) -> BoxFuture<'a, droppedneedle_library::identify::sources::HeardFiles> {
        let recording = self.recording_id.to_owned();
        Box::pin(async move {
            Ok(files
                .iter()
                .map(|(id, _)| (id.clone(), vec![recording.clone()]))
                .collect())
        })
    }

    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        _priority: droppedneedle_providers::RequestPriority,
    ) -> BoxFuture<'a, droppedneedle_library::identify::sources::HeardFilesDetailed> {
        let recording = self.recording_id.to_owned();
        let evidence = droppedneedle_providers::acoustid::AcoustIdEvidence {
            recording_id: recording.clone(),
            title: self.title.map(str::to_owned),
            artist: self.artist.map(str::to_owned),
            score: self.score,
        };
        Box::pin(async move {
            Ok(files
                .iter()
                .map(|(id, _)| {
                    (
                        id.clone(),
                        droppedneedle_library::identify::sources::HeardAudio {
                            recording_ids: vec![recording.clone()],
                            top_evidence: Some(evidence.clone()),
                        },
                    )
                })
                .collect())
        })
    }
}

#[tokio::test]
async fn acoustid_heard_evidence_recorded_on_fingerprint_mismatch_without_tag_fallback() {
    // 1. Rich AcoustID evidence writes AcoustID's heard title/artist/score (never file tags).
    let (acquire, _music, _platform) = land_heard(
        new_task("t-heard-rich", GOOD_GROUP),
        &[],
        |downloads| {
            let folder = downloads.join("dummy");
            vec![land_file(
                &folder,
                "01 - Mysterons.flac",
                "flac_full_01.flac",
                "Mysterons",
                1,
            )]
        },
        |lengths| {
            let lengths = [lengths[0].map(|ms| ms + 6_000)];
            Arc::new(Releases(vec![release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons"],
                &lengths,
            )]))
        },
        Some(Arc::new(HearsDetailed {
            recording_id: "fe000616-c72c-43d4-8cba-a4083e99636b",
            title: Some("Voodoo Child (Slight Return)"),
            artist: Some("Jimi Hendrix"),
            score: 0.94,
        })),
    )
    .await;
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200, "{body}");
    let file = &body["items"][0]["files"][0];
    assert_eq!(file["reason"], "fingerprint_mismatch", "{body}");
    assert_eq!(
        file["evidence_title"], "Voodoo Child (Slight Return)",
        "{body}"
    );
    assert_eq!(file["evidence_artist"], "Jimi Hendrix", "{body}");
    assert!(
        (file["evidence_score"].as_f64().unwrap_or(0.0) - 0.94).abs() < 1e-6,
        "{body}"
    );

    // 2. When AcoustID has no evidence summary, fingerprint_mismatch leaves evidence_* null
    //    rather than leaking file tags pretending to be AcoustID output.
    let (acquire_plain, _music2, _platform2) = land_heard(
        new_task("t-heard-plain", GOOD_GROUP),
        &[],
        |downloads| {
            let folder = downloads.join("dummy");
            vec![land_file(
                &folder,
                "01 - Mysterons.flac",
                "flac_full_01.flac",
                "Mysterons",
                1,
            )]
        },
        |lengths| {
            let lengths = [lengths[0].map(|ms| ms + 6_000)];
            Arc::new(Releases(vec![release(
                GOOD_RELEASE,
                GOOD_GROUP,
                &["Mysterons"],
                &lengths,
            )]))
        },
        Some(Arc::new(HearsEverywhere(
            "fe000616-c72c-43d4-8cba-a4083e99636b",
        ))),
    )
    .await;
    let (status, body) = held_call(&acquire_plain, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200, "{body}");
    let file = &body["items"][0]["files"][0];
    assert_eq!(file["reason"], "fingerprint_mismatch", "{body}");
    assert!(
        file["evidence_title"].is_null(),
        "must not fall back to tags: {body}"
    );
    assert!(
        file["evidence_artist"].is_null(),
        "must not fall back to tags: {body}"
    );
    assert!(file["evidence_score"].is_null(), "{body}");
}

#[tokio::test]
async fn held_list_exposes_drop_only_display_name_and_is_loose_unit() {
    let rig = LandingRig::new().await;
    let acquire = rig.acquire_over(Arc::new(Releases(vec![])));
    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);

    acquire
        .db
        .write("test.seed_display_and_loose", |tx| {
            tx.execute(
                "INSERT INTO drop_import_jobs (id, user_id, user_name, status, created_at, upload_name, staging_dir, source) \
                 VALUES ('job-loose', 'u-ada', 'ada', 'completed', 1.0, 'loose.zip', '/tmp/job-loose', 'upload')",
                [],
            )?;
            tx.execute(
                "INSERT INTO drop_import_items (id, job_id, folder_name, status, files_total, staging_paths, updated_at) \
                 VALUES (101, 'job-loose', ?1, 'needs_review', 1, '[]', 1.0)",
                rusqlite::params![droppedneedle_acquire::drop_import::extract::LOOSE_UNIT_NAME],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, drop_item_id, state, created_at, expires_at) \
                 VALUES (10, 'u-ada', 'upload', 'upload:101', 101, 'held', 2000, 999999)",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, state, created_at) \
                 VALUES (10, 'drop', 'job-loose/000_01 - Lantern Light.flac', '000_01 - Lantern Light.flac', 'upload', 'no_album_match', 'held', 2000)",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at) \
                 VALUES (11, 'u-ada', 'download', 'task:t-dl', 'held', 1000, 999999)",
                [],
            )?;
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, source, reason, state, created_at) \
                 VALUES (11, 'held', 't-dl/001_Intro.flac', '001_Intro.flac', 'soulseek', 'tag_mismatch', 'held', 1000)",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("seed held entries");

    let (status, body) = held_call(&acquire, "GET", "/api/v3/held", None, ada).await;
    assert_eq!(status, 200, "{body}");
    let items = body["items"].as_array().expect("items array");
    assert_eq!(items.len(), 2, "{body}");
    assert_eq!(items[0]["id"], 10);
    assert_eq!(items[0]["is_loose_unit"], true, "{body}");
    assert_eq!(
        items[0]["files"][0]["original_name"],
        "000_01 - Lantern Light.flac"
    );
    assert_eq!(
        items[0]["files"][0]["display_name"],
        "01 - Lantern Light.flac"
    );

    assert_eq!(items[1]["id"], 11);
    assert_eq!(items[1]["is_loose_unit"], false, "{body}");
    assert_eq!(items[1]["files"][0]["original_name"], "001_Intro.flac");
    assert_eq!(items[1]["files"][0]["display_name"], "001_Intro.flac");
}

#[tokio::test]
async fn bulk_import_queues_durable_job_over_5_with_isolation_and_progress() {
    use droppedneedle_kernel::jobs::queue::{Handlers, JobQueue, start_runners};

    let release = release(GOOD_RELEASE, GOOD_GROUP, &["Mysterons"], &[None]);
    let track = release.tracks[0].clone();
    let (rig, acquire, _fixed) = LandingRig::with_releases(vec![release]).await;
    let queue = JobQueue::new(rig.platform.db.clone(), rig.platform.clock.clone());
    start_runners(
        &queue,
        &rig.platform.supervisor,
        Handlers::default().with(
            droppedneedle_acquire::held::bulk_job::SPEC,
            acquire.held_bulk_jobs.clone(),
        ),
    )
    .expect("held bulk runner starts");

    // Seed 6 entries for Ada: 5 importable (entry 1..=5) + 1 un-importable (entry 6, album_version_only).
    let held_dir = acquire.held.folders().held.clone();
    for idx in 1..=6_i64 {
        land_file(
            &held_dir,
            &format!("bulk-{idx}.flac"),
            "flac_full_01.flac",
            "Mysterons",
            1,
        );
    }
    let (rt_id, rec_id) = (track.id.clone(), track.recording_id.clone());
    acquire
        .db
        .write("test.seed_bulk_6", move |tx| {
            for idx in 1..=6_i64 {
                tx.execute(
                    "INSERT INTO acquire_held_entries (id, user_id, origin, group_key, release_group_mbid, state, created_at, expires_at) \
                     VALUES (?1, 'u-ada', 'download', ?2, ?3, 'held', ?1, 9999999999999)",
                    rusqlite::params![idx, format!("task:bulk-{idx}"), GOOD_GROUP],
                )?;
                let reason = if idx == 6 {
                    "album_version_only"
                } else {
                    "fingerprint_mismatch"
                };
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, release_mbid, release_track_mbid, recording_mbid, track_number, disc_number, reason, source, state, created_at) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, ?6, 'soulseek', 'held', ?1)",
                    rusqlite::params![
                        idx,
                        format!("bulk-{idx}.flac"),
                        GOOD_RELEASE,
                        rt_id,
                        rec_id,
                        reason
                    ],
                )?;
            }
            Ok(())
        })
        .await
        .expect("seed 6 held entries");

    let ada = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let bob = &test_principal("u-bob", Role::User, "sess-bob", SessionKind::Standard);
    let admin = &test_principal("u-admin", Role::Admin, "sess-admin", SessionKind::Standard);

    // Foreign user cannot enqueue a bulk job over Ada's 6 entries (404).
    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/bulk",
        Some(serde_json::json!({ "entry_ids": [1, 2, 3, 4, 5, 6], "action": "import" })),
        bob,
    )
    .await;
    assert_eq!(status, 404, "foreign enqueue must 404: {body}");

    // Ada queues 6 entries -> 202 Accepted with job_id and queued = 6.
    let (status, body) = held_call(
        &acquire,
        "POST",
        "/api/v3/held/bulk",
        Some(serde_json::json!({ "entry_ids": [1, 2, 3, 4, 5, 6], "action": "import" })),
        ada,
    )
    .await;
    assert_eq!(status, 202, "6 entries must return 202: {body}");
    assert_eq!(body["queued"], 6, "{body}");
    assert_eq!(body["results"], serde_json::json!([]), "{body}");
    let job_id = body["job_id"].as_str().expect("job_id present").to_owned();

    // Foreign user gets 404 on GET /api/v3/held/bulk/{job_id}.
    let status_url = format!("/api/v3/held/bulk/{job_id}");
    let (status, body) = held_call(&acquire, "GET", &status_url, None, bob).await;
    assert_eq!(status, 404, "foreign status read must 404: {body}");

    // Wait for durable job runner to complete all 6 entries.
    let mut final_body = serde_json::Value::Null;
    for _ in 0..100 {
        let (status, body) = held_call(&acquire, "GET", &status_url, None, ada).await;
        assert_eq!(status, 200, "{body}");
        if body["state"] == "done" {
            final_body = body;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(final_body["state"], "done", "{final_body}");
    assert_eq!(final_body["processed"], 6, "{final_body}");
    assert_eq!(final_body["total"], 6, "{final_body}");
    let results = final_body["results"].as_array().expect("results");
    assert_eq!(results.len(), 6, "{final_body}");
    assert_eq!(results[5]["entry_id"], 6);
    assert_eq!(results[5]["status"], "failed");
    assert!(
        results[5]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("Nothing here can be imported in bulk")),
        "{final_body}"
    );

    // Admin can also inspect the job status.
    let (status, _) = held_call(&acquire, "GET", &status_url, None, admin).await;
    assert_eq!(status, 200);

    rig.platform
        .supervisor
        .shutdown(std::time::Duration::from_secs(5))
        .await;
}

#[tokio::test]
async fn resolve_mbid_resolves_release_and_bare_uuid_and_enforces_curator_and_validation() {
    let mut rel = release(
        GOOD_RELEASE,
        GOOD_GROUP,
        &["Mysterons", "Sour Times"],
        &[None, None],
    );
    rel.date = Some("1994-08-22".to_owned());
    rel.primary_type = Some("Album".to_owned());
    let rig = LandingRig::new().await;
    let mb_base = "http://127.0.0.1:9/musicbrainz/ws/2";
    let wire = Arc::new(droppedneedle_providers::test_support::ScriptedWire::new());
    wire.answer(
        &format!("{mb_base}/release/{GOOD_RELEASE}"),
        200,
        &[("content-type", "application/json")],
        serde_json::json!({
            "id": GOOD_RELEASE,
            "title": "Dummy",
            "date": "1994-08-22",
            "artist-credit": [{
                "name": "Portishead",
                "artist": {"id": "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11", "name": "Portishead"}
            }],
            "release-group": {
                "id": GOOD_GROUP,
                "title": "Dummy",
                "primary-type": "Album",
                "secondary-types": []
            },
            "media": [{
                "position": 1,
                "format": "CD",
                "track-count": 2,
                "tracks": [
                    {"id": "11111111-1111-4111-8111-111111111111", "title": "Mysterons"},
                    {"id": "22222222-2222-4222-8222-222222222222", "title": "Sour Times"}
                ]
            }]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{mb_base}/release-group/{GOOD_GROUP}"),
        200,
        &[("content-type", "application/json")],
        serde_json::json!({
            "id": GOOD_GROUP,
            "title": "Dummy",
            "primary-type": "Album",
            "secondary-types": [],
            "artist-credit": [{
                "name": "Portishead",
                "artist": {"id": "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11", "name": "Portishead"}
            }],
            "releases": [{
                "id": "33333333-3333-4333-8333-333333333333",
                "title": "Dummy",
                "status": "Official",
                "date": "1994-08-22",
                "media": [{"position": 1, "format": "CD", "track-count": 2}]
            }, {
                "id": "44444444-4444-4444-8444-444444444444",
                "title": "Dummy",
                "status": "Official",
                "date": "1994-08-22",
                "media": [{"position": 1, "format": "12\" Vinyl", "track-count": 3}]
            }]
        })
        .to_string(),
    );
    let catalog = crate::common::bundles::catalog_on_wire(rig.db.db(), wire, mb_base).await;
    let landing = Arc::new(LibraryLanding::new(
        &rig.library,
        every_priority(Arc::new(Releases(vec![rel]))),
    ));
    let acquire =
        crate::common::bundles::acquire_on_catalog(&rig.platform, &rig.library, landing, catalog);

    let user = &test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let curator = &test_principal("u-tia", Role::Trusted, "sess-tia", SessionKind::Standard);

    // Plain user is forbidden (403).
    let (status, body) = held_call(
        &acquire,
        "GET",
        &format!("/api/v3/held/resolve-mbid?input={GOOD_RELEASE}"),
        None,
        user,
    )
    .await;
    assert_eq!(status, 403, "{body}");

    // Non-MBID / non-MB host / artist URL rejected with 400.
    for (label, encoded) in [
        ("non-mbid", "not-an-mbid".to_owned()),
        (
            "non-mb-host",
            format!("https%3A%2F%2Fevil.example%2Frelease%2F{GOOD_RELEASE}"),
        ),
        (
            "artist-url",
            format!("https%3A%2F%2Fmusicbrainz.org%2Fartist%2F{GOOD_RELEASE}"),
        ),
        ("multibyte", "a%C3%A9%C3%A9%C3%A9%C3%A9".to_owned()),
    ] {
        let (status, body) = held_call(
            &acquire,
            "GET",
            &format!("/api/v3/held/resolve-mbid?input={encoded}"),
            None,
            curator,
        )
        .await;
        assert_eq!(status, 400, "bad input {label}: {body}");
    }

    // MusicBrainz release URL resolves cleanly to canonical release_group_mbid + track count.
    let rel_url = format!("https%3A%2F%2Fmusicbrainz.org%2Frelease%2F{GOOD_RELEASE}");
    let (status, body) = held_call(
        &acquire,
        "GET",
        &format!("/api/v3/held/resolve-mbid?input={rel_url}"),
        None,
        curator,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["release_group_mbid"], GOOD_GROUP, "{body}");
    assert_eq!(body["release_mbid"], GOOD_RELEASE, "{body}");
    assert_eq!(body["matched_release_track_count"], 2, "{body}");
    assert_eq!(
        body["track_counts"],
        serde_json::json!([2, 3]),
        "held resolve-mbid includes edition track counts: {body}"
    );
    assert_eq!(
        body["formats"],
        serde_json::json!(["CD", "12\" Vinyl"]),
        "held resolve-mbid includes edition formats: {body}"
    );
    assert_eq!(body["year"], 1994, "{body}");
}

/// A health replacement replaces an equal-tier damaged target without
/// touching healthy siblings, and never imports unowned tracks on the release.
#[tokio::test]
async fn health_replace_replaces_equal_tier_target_without_touching_healthy_siblings_or_unowned() {
    let lengths = fixture_lengths();
    let e = editions(40, &lengths);
    let rig = join_rig(vec![e.old.clone(), e.new2.clone()]).await;

    // A copy with both tracks owned on NEW2; track 1 is flagged suspect.
    rig.plant(&copy_rel(40, MYSTERONS), 0, &e.old);
    rig.plant(&copy_rel(40, SOUR_TIMES), 1, &e.old);
    rig.scan().await;
    let old_target = rig.track_at(&copy_rel(40, MYSTERONS));
    let old_sibling = rig.track_at(&copy_rel(40, SOUR_TIMES));
    let album = rig.album_of(&old_target);
    rig.set_edition(&album, &e.group, &e.new2.id, "manual");
    rig.place(&old_target, &e.new2, 0, "manual");
    rig.place(&old_sibling, &e.new2, 1, "manual");
    rig.sql(&format!(
        "INSERT OR REPLACE INTO library_loudness_measurements \
         (local_track_id, stat_revision, outcome, peak, blocks, measure_version, \
          measured_at, flac_md5_status, transcode_verdict, spectral_cutoff_hz, \
          transcode_confidence, bit_depth_padded, effective_bit_depth) \
         SELECT id, stat_revision, 'measured', 0.9, X'01', 3, 1700000000000, \
          'pass', 'suspect', 16000, 0.92, 0, 16 FROM local_tracks WHERE id = '{old_target}'"
    ));
    let old_bytes = std::fs::read(rig.music.join(copy_rel(40, MYSTERONS))).expect("old bytes");
    rig.ask_health_replace(
        "t-health-sibling",
        &e.group,
        &e.new2,
        &album,
        &[(old_target.clone(), 1, 1, 0)],
    )
    .await;
    let row = rig.task("t-health-sibling").await;
    let file = rig.landed("t-health-sibling", &e.new2, 0, FIXTURES[0]);
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                files: vec![Reported::path(file)],
                mounts: vec![rig.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report.result,
        LandingResult::Imported { complete: true },
        "{report:?}"
    );
    let new_target = rig.track_at(&copy_rel(40, MYSTERONS));
    assert_eq!(rig.identity(&new_target), Some(placed_on(&e.new2, 0)));
    assert_ne!(
        std::fs::read(rig.music.join(copy_rel(40, MYSTERONS))).expect("new bytes"),
        old_bytes,
        "equal-tier target file is replaced"
    );
    assert!(
        files_under(&rig.music.join(".recycle"), "flac")
            .iter()
            .any(|path| path
                .file_name()
                .is_some_and(|name| name == "0101 Mysterons.flac")),
        "old target copy moves to the recycle bin"
    );
    assert_eq!(
        rig.track_at(&copy_rel(40, SOUR_TIMES)),
        old_sibling,
        "healthy sibling is untouched"
    );
    assert!(rig.music.join(copy_rel(40, SOUR_TIMES)).is_file());

    // Only track 1 owned on a fresh album: landing both tracks imports the
    // target and leaves the unowned sibling out.
    let e2 = editions(41, &lengths);
    let rig2 = join_rig(vec![e2.old.clone(), e2.new2.clone()]).await;
    rig2.plant(&copy_rel(41, MYSTERONS), 0, &e2.old);
    rig2.scan().await;
    let owned = rig2.track_at(&copy_rel(41, MYSTERONS));
    let album2 = rig2.album_of(&owned);
    rig2.set_edition(&album2, &e2.group, &e2.new2.id, "manual");
    rig2.place(&owned, &e2.new2, 0, "manual");
    let old_bytes2 = std::fs::read(rig2.music.join(copy_rel(41, MYSTERONS))).expect("old bytes");
    rig2.ask_health_replace(
        "t-health-unowned",
        &e2.group,
        &e2.new2,
        &album2,
        &[(owned.clone(), 1, 1, 0)],
    )
    .await;
    let row2 = rig2.task("t-health-unowned").await;
    let target_file = rig2.landed("t-health-unowned", &e2.new2, 0, FIXTURES[0]);
    let sibling_file = rig2.landed("t-health-unowned", &e2.new2, 1, FIXTURES[1]);
    let report2 = rig2
        .acquire
        .landing
        .land(
            &row2,
            None,
            Landed {
                files: vec![Reported::path(target_file), Reported::path(sibling_file)],
                mounts: vec![rig2.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report2.result,
        LandingResult::Imported { complete: true },
        "{report2:?}"
    );
    assert_ne!(
        std::fs::read(rig2.music.join(copy_rel(41, MYSTERONS))).expect("new bytes"),
        old_bytes2,
        "owned target replaced"
    );
    assert!(
        files_under(&rig2.music.join(".recycle"), "flac")
            .iter()
            .any(|path| path
                .file_name()
                .is_some_and(|name| name == "0101 Mysterons.flac")),
        "owned target copy moves to the recycle bin"
    );
    let siblings: i64 = rig2.scalar(&format!(
        "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = '{album2}' \
         AND title = 'Sour Times' AND availability = 'indexed'"
    ));
    assert_eq!(siblings, 0, "unowned track is not imported automatically");
}

/// A partial health landing prunes its completed target from the task plan,
/// an auto-merged planned album still replaces, and ordinary upgrades still
/// reject equal-tier healthy FLACs.
#[tokio::test]
async fn health_replace_partial_landing_prunes_completed_targets_and_auto_merged_planned_album_still_replaces()
 {
    let lengths = fixture_lengths();
    let e = editions(42, &lengths);
    let rig = join_rig(vec![e.old.clone(), e.new2.clone()]).await;

    rig.plant(&copy_rel(42, MYSTERONS), 0, &e.old);
    rig.plant(&copy_rel(42, SOUR_TIMES), 1, &e.old);
    rig.scan().await;
    let target = rig.track_at(&copy_rel(42, MYSTERONS));
    let sibling = rig.track_at(&copy_rel(42, SOUR_TIMES));
    let album = rig.album_of(&target);
    rig.set_edition(&album, &e.group, &e.new2.id, "manual");
    rig.place(&target, &e.new2, 0, "manual");
    rig.place(&sibling, &e.new2, 1, "manual");
    rig.ask_health_replace(
        "t-health-partial",
        &e.group,
        &e.new2,
        &album,
        &[(target.clone(), 1, 1, 0), (sibling.clone(), 1, 2, 1)],
    )
    .await;
    let row = rig.task("t-health-partial").await;
    let file = rig.landed("t-health-partial", &e.new2, 0, FIXTURES[0]);
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                files: vec![Reported::path(file)],
                mounts: vec![rig.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report.result,
        LandingResult::Imported { complete: false },
        "{report:?}"
    );
    let plan = rig.plan("t-health-partial").await;
    let plan_json = serde_json::to_value(&plan).expect("plan json");
    let targets = plan_json["health_replace"]["targets"]
        .as_array()
        .expect("health plan remains");
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["local_track_id"], sibling);
    assert_eq!(
        plan.album_wanted,
        vec![droppedneedle_acquire::downloads::TrackPosition { disc: 1, track: 2 }]
    );

    // Auto-merged planned album still replaces its moved track.
    let e2 = editions(43, &lengths);
    let rig2 = join_rig(vec![e2.old.clone(), e2.new2.clone()]).await;
    rig2.plant(&copy_rel(43, MYSTERONS), 0, &e2.old);
    rig2.plant(&copy_rel(43, SOUR_TIMES), 1, &e2.old);
    rig2.scan().await;
    let old = rig2.track_at(&copy_rel(43, MYSTERONS));
    let old_sibling = rig2.track_at(&copy_rel(43, SOUR_TIMES));
    let album_a = rig2.album_of(&old);
    rig2.set_edition(&album_a, &e2.group, &e2.new2.id, "manual");
    rig2.place(&old, &e2.new2, 0, "manual");
    rig2.place(&old_sibling, &e2.new2, 1, "manual");
    // A second copy album B to merge A into, holding only track 2.
    let e3 = editions(44, &lengths);
    let other = copy_rel(44, SOUR_TIMES);
    rig2.plant(&other, 1, &e3.old);
    rig2.scan().await;
    let other_track = rig2.track_at(&other);
    let album_b = rig2.album_of(&other_track);
    assert_ne!(album_a, album_b);
    rig2.set_edition(&album_b, &e2.group, &e2.new2.id, "manual");
    rig2.place(&other_track, &e2.new2, 1, "manual");
    rig2.sql(&format!(
        "UPDATE local_tracks SET local_album_id = '{album_b}' WHERE local_album_id = '{album_a}'; \
         UPDATE local_albums SET retired_into_album_id = '{album_b}' WHERE id = '{album_a}';"
    ));
    rig2.ask_health_replace(
        "t-health-merged",
        &e2.group,
        &e2.new2,
        &album_a,
        &[(old.clone(), 1, 1, 0)],
    )
    .await;
    let row2 = rig2.task("t-health-merged").await;
    let file2 = rig2.landed("t-health-merged", &e2.new2, 0, FIXTURES[0]);
    let report2 = rig2
        .acquire
        .landing
        .land(
            &row2,
            None,
            Landed {
                files: vec![Reported::path(file2)],
                mounts: vec![rig2.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report2.result,
        LandingResult::Imported { complete: true },
        "{report2:?}"
    );
    let merged_track: String = rig2.acquire.db.db().one(
        "SELECT id FROM local_tracks WHERE local_album_id = ?1 AND title = 'Mysterons' \
         AND availability = 'indexed'",
        rusqlite::params![&album_b],
    );
    let merged_album: String = rig2.acquire.db.db().one(
        "SELECT local_album_id FROM local_tracks WHERE id = ?1",
        rusqlite::params![&merged_track],
    );
    assert_eq!(merged_album, album_b);
    assert_eq!(rig2.identity(&merged_track), Some(placed_on(&e2.new2, 0)));
    assert!(
        files_under(&rig2.music.join(".recycle"), "flac")
            .iter()
            .any(|path| path
                .file_name()
                .is_some_and(|name| name == "0101 Mysterons.flac")),
        "merged planned album target is replaced"
    );
    let _ = old;

    // Ordinary upgrade still rejects an equal-tier healthy FLAC.
    let e3 = editions(45, &lengths);
    let rig3 = join_rig(vec![e3.old.clone(), e3.new2.clone()]).await;
    rig3.plant(&copy_rel(45, MYSTERONS), 0, &e3.old);
    rig3.scan().await;
    let healthy = rig3.track_at(&copy_rel(45, MYSTERONS));
    let album3 = rig3.album_of(&healthy);
    rig3.set_edition(&album3, &e3.group, &e3.new2.id, "manual");
    rig3.place(&healthy, &e3.new2, 0, "manual");
    rig3.ask(
        "t-upgrade-equal",
        &e3.group,
        &e3.new2.title,
        "upgrade",
        None,
        None,
        &[],
    )
    .await;
    rig3.land(vec![rig3.landed(
        "t-upgrade-equal",
        &e3.new2,
        0,
        FIXTURES[0],
    )])
    .await;
    assert_eq!(rig3.track_at(&copy_rel(45, MYSTERONS)), healthy);
    assert_eq!(
        decisions(&rig3.acquire, "t-upgrade-equal"),
        vec![("rejected".to_owned(), Some("not_an_upgrade".to_owned()))]
    );
}

/// A health replacement asking for a position absent from the release
/// tracklist never settles as completed: the unfulfilled requested position
/// keeps the landing partial.
#[tokio::test]
async fn health_replace_requested_position_absent_from_release_is_partial_not_completed() {
    let lengths = fixture_lengths();
    let e = editions(47, &lengths);
    let rig = join_rig(vec![e.old.clone(), e.new2.clone()]).await;

    rig.plant(&copy_rel(47, MYSTERONS), 0, &e.old);
    rig.scan().await;
    let target = rig.track_at(&copy_rel(47, MYSTERONS));
    let album = rig.album_of(&target);
    rig.set_edition(&album, &e.group, &e.new2.id, "manual");
    rig.place(&target, &e.new2, 0, "manual");
    rig.ask_health_replace(
        "t-health-absent",
        &e.group,
        &e.new2,
        &album,
        &[
            (target.clone(), 1, 1, 0),
            ("ghost-track".to_owned(), 2, 5, 1),
        ],
    )
    .await;
    let row = rig.task("t-health-absent").await;
    let file = rig.landed("t-health-absent", &e.new2, 0, FIXTURES[0]);
    let report = rig
        .acquire
        .landing
        .land(
            &row,
            None,
            Landed {
                files: vec![Reported::path(file)],
                mounts: vec![rig.downloads.clone().into()],
            },
            false,
        )
        .await;
    assert_eq!(
        report.result,
        LandingResult::Imported { complete: false },
        "{report:?}"
    );
    assert_eq!(
        decisions(&rig.acquire, "t-health-absent"),
        vec![("partial".to_owned(), Some("tracks_missing".to_owned()))]
    );
    let plan = rig.plan("t-health-absent").await;
    assert_eq!(
        plan.album_wanted,
        vec![droppedneedle_acquire::downloads::TrackPosition { disc: 2, track: 5 }]
    );
}

/// Held-file Import & Match on a health replacement keep the target ids and
/// strict forensics: Match holds a corrupt file under global Off, Match
/// replaces a clean equal-tier target, and Import accepts a held equal-tier
/// replacement instead of re-holding it as no better.
#[tokio::test]
async fn health_replace_held_import_and_match_preserve_health_replace_and_strict_forensics() {
    let lengths = fixture_lengths();
    let e = editions(46, &lengths);
    let rig = join_rig_hearing(
        vec![e.old.clone(), e.new2.clone()],
        e.new2.tracks[0].recording_id.clone(),
    )
    .await;
    rig.plant(&copy_rel(46, MYSTERONS), 0, &e.old);
    rig.scan().await;
    let owned = rig.track_at(&copy_rel(46, MYSTERONS));
    let album = rig.album_of(&owned);
    rig.set_edition(&album, &e.group, &e.new2.id, "manual");
    rig.place(&owned, &e.new2, 0, "manual");
    let held_dir = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held dir");

    let seed_held = |task_id: &str, name: &str, held_dir: &Path| {
        let src = rig.landed(task_id, &e.new2, 0, FIXTURES[0]);
        std::fs::copy(&src, held_dir.join(name)).expect("copy held");
    };
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let release_id = e.new2.id.clone();
    let release_track_id = e.new2.tracks[0].id.clone();
    let recording_id = e.new2.tracks[0].recording_id.clone();
    let insert_held = |task_id: String,
                       group: String,
                       name: String,
                       reason: &'static str,
                       release: String,
                       release_track: String,
                       recording: String| {
        let db = rig.acquire.db.clone();
        async move {
            db.write("test.seed_health_held", move |tx| {
                let key = format!("task:{task_id}");
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                     release_group_mbid, state, created_at, expires_at) \
                     VALUES ('u-ada', 'download', ?1, ?2, 'held', 1, 9999999999)",
                    rusqlite::params![key, group],
                )?;
                let entry = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     release_mbid, release_track_mbid, recording_mbid, track_number, \
                     disc_number, reason, source, source_task_id, state, created_at) \
                     VALUES (?1, 'held', ?2, ?2, ?3, ?4, ?5, 1, 1, ?6, 'soulseek', ?7, \
                     'held', 1)",
                    rusqlite::params![
                        entry,
                        name,
                        release,
                        release_track,
                        recording,
                        reason,
                        task_id
                    ],
                )?;
                Ok::<_, DbError>((entry, tx.last_insert_rowid()))
            })
            .await
            .expect("seed held")
        }
    };

    // 1. Match a corrupt held replacement: strict forensics holds it.
    rig.ask_health_replace(
        "t-held-match-corrupt",
        &e.group,
        &e.new2,
        &album,
        &[(owned.clone(), 1, 1, 0)],
    )
    .await;
    rig.sql("UPDATE download_tasks SET status = 'failed' WHERE id = 't-held-match-corrupt'");
    seed_held(
        "t-held-match-corrupt",
        "health-match-corrupt.flac",
        &held_dir,
    );
    {
        let path = held_dir.join("health-match-corrupt.flac");
        let mut raw = std::fs::read(&path).expect("read held flac");
        raw[26] ^= 0xFF;
        std::fs::write(&path, raw).expect("write corrupt held flac");
    }
    let (corrupt_entry, _) = insert_held(
        "t-held-match-corrupt".to_owned(),
        e.group.clone(),
        "health-match-corrupt.flac".to_owned(),
        "no_album_match",
        release_id.clone(),
        release_track_id.clone(),
        recording_id.clone(),
    )
    .await;
    let matched = rig
        .acquire
        .held
        .match_album(&viewer, corrupt_entry, &e.group, None, "u-ada")
        .await
        .expect("match corrupt runs");
    assert_eq!(matched.imported, 0);
    assert_eq!(matched.held, vec![Reason::Corrupt]);
    assert_eq!(rig.track_at(&copy_rel(46, MYSTERONS)), owned);

    // 2. Match a clean equal-tier held replacement: target ids replace it.
    rig.ask_health_replace(
        "t-held-match-clean",
        &e.group,
        &e.new2,
        &album,
        &[(owned.clone(), 1, 1, 0)],
    )
    .await;
    rig.sql("UPDATE download_tasks SET status = 'failed' WHERE id = 't-held-match-clean'");
    seed_held("t-held-match-clean", "health-match-clean.flac", &held_dir);
    let (clean_entry, _) = insert_held(
        "t-held-match-clean".to_owned(),
        e.group.clone(),
        "health-match-clean.flac".to_owned(),
        "no_album_match",
        release_id.clone(),
        release_track_id.clone(),
        recording_id.clone(),
    )
    .await;
    let before_clean =
        std::fs::read(rig.music.join(copy_rel(46, MYSTERONS))).expect("before clean");
    let matched_clean = rig
        .acquire
        .held
        .match_album(&viewer, clean_entry, &e.group, None, "u-ada")
        .await
        .expect("match clean runs");
    assert_eq!(matched_clean.imported, 1, "{matched_clean:?}");
    assert_ne!(
        std::fs::read(rig.music.join(copy_rel(46, MYSTERONS))).expect("after clean"),
        before_clean,
        "clean match replaces equal-tier target"
    );
    let replaced = rig.track_at(&copy_rel(46, MYSTERONS));

    // 3. Import a held equal-tier replacement flagged suspect: target ids let
    //    the person's import replace it rather than re-hold as no better.
    rig.ask_health_replace(
        "t-held-import",
        &e.group,
        &e.new2,
        &album,
        &[(replaced.clone(), 1, 1, 0)],
    )
    .await;
    rig.sql("UPDATE download_tasks SET status = 'failed' WHERE id = 't-held-import'");
    seed_held("t-held-import", "health-import.flac", &held_dir);
    {
        let path = held_dir.join("health-import.flac");
        let mut raw = std::fs::read(&path).expect("read held import flac");
        raw[26] ^= 0xFF;
        std::fs::write(&path, raw).expect("write held import flac");
    }
    let (import_entry, import_file) = insert_held(
        "t-held-import".to_owned(),
        e.group.clone(),
        "health-import.flac".to_owned(),
        "suspect_transcode",
        release_id,
        release_track_id,
        recording_id,
    )
    .await;
    let before_import =
        std::fs::read(rig.music.join(copy_rel(46, MYSTERONS))).expect("before import");
    let imported = rig
        .acquire
        .held
        .import(&viewer, import_entry, Some(vec![import_file]), "u-ada")
        .await
        .expect("held import runs");
    assert_eq!(imported.imported, 1, "{imported:?}");
    assert_ne!(
        std::fs::read(rig.music.join(copy_rel(46, MYSTERONS))).expect("after import"),
        before_import,
        "held import replaces equal-tier health target"
    );
}
