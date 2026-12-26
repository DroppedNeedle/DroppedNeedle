//! The import folder: an album copied in goes into the library with its
//! cover and leaves the folder, as a local-only album when nothing
//! identifies it; a song no album names goes on the one its sound proves;
//! what nothing places stays there, listed for admins only and never
//! pruned; a folder still changing waits; a link is never followed and a
//! folder overlapping the library imports nothing. Real landing port,
//! publisher and catalog over one scratch database on a manual clock;
//! MusicBrainz and AcoustID are scripted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::queue_rows::Viewer;
use droppedneedle_acquire::held::http::audio_handler;
use droppedneedle_acquire::held::store::{EntryOrigin, EntryState, HeldRoot};
use droppedneedle_acquire::import_folder::ImportFolderState;
use droppedneedle_acquire::import_folder::site::ImportFolderOverlap;
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::landing::ports::{
    ImportFile, ImportOrigin, ImportRequest, LandingLibrary as _,
};
use droppedneedle_acquire::target::lookup::{AlbumRelease, AlbumTrack, ReleaseCandidate};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::{Role, User};
use droppedneedle_kernel::runtime_config::sections::ImportFolder;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_library::identify::models::LocalTrackFacts;
use droppedneedle_library::identify::sources::{
    AcoustIdUnavailable, AudioMatches, FingerprintSource, HeardFiles,
};
use droppedneedle_library::import::SidecarSource;
use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::save_tags;
use droppedneedle_providers::RequestPriority;
use futures_util::future::BoxFuture;

use crate::common::ScratchDir;
use crate::common::acquire::FixedAlbums;
use crate::common::auth::{AuthRig, test_principal};
use crate::common::library::{every_priority, library_at};
use crate::common::probe::Probe as _;

const GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000011";
const RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000012";
/// Three minutes and a second: longer than the quiet window.
const QUIET: i64 = 181_000;

use crate::common::library::FixedReleases;

fn release() -> Release {
    let titles = ["Mysterons", "Sour Times"];
    Release {
        id: RELEASE.to_owned(),
        release_group_id: GROUP.to_owned(),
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
            track_count: titles.len() as u32,
        }],
        tracks: titles
            .iter()
            .enumerate()
            .map(|(index, title)| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("7d0b7a1e-0000-4000-8000-0000000003{index:02}"),
                recording_id: format!("7d0b7a1e-0000-4000-8000-0000000004{index:02}"),
                title: (*title).to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: None,
            })
            .collect(),
        ..Release::default()
    }
}

/// AcoustID hearing one recording in each file it is told of, by file name.
struct Hears(HashMap<&'static str, String>);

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
        let heard = files
            .iter()
            .filter_map(|(id, path)| {
                let recording = self.0.get(path.file_name()?.to_str()?)?;
                Some((id.clone(), vec![recording.clone()]))
            })
            .collect();
        Box::pin(async move { Ok(heard) })
    }
}

/// A fixture copy at `path`, tagged as one track of `album` (none when
/// empty), without MusicBrainz ids.
fn tagged(path: &Path, fixture: &str, album: &str, title: &str, track: u32) {
    std::fs::create_dir_all(path.parent().expect("folder")).expect("album folder");
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/library")
            .join(fixture),
        path,
    )
    .expect("copy fixture");
    let mut edits = vec![
        TagEdit::new(TagField::Title, vec![title.to_owned()]),
        TagEdit::new(TagField::Artist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::AlbumArtist, vec!["Portishead".to_owned()]),
        TagEdit::new(
            TagField::Album,
            (!album.is_empty())
                .then(|| album.to_owned())
                .into_iter()
                .collect(),
        ),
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
    save_tags(path, &edits).expect("tags save");
}

/// The acquire bundle over a scratch library with a `music` root, on a
/// manual clock, with an admin and a user, and an import folder of its own.
struct Rig {
    acquire: droppedneedle_acquire::AcquireSetup,
    port: Arc<LibraryLanding>,
    config: Arc<ConfigStore>,
    clock: Arc<ManualClock>,
    music: PathBuf,
    import: ScratchDir,
    /// The plugins folder the bundle reads.
    plugins: PathBuf,
    _db: AcquireDb,
}

impl Rig {
    async fn new() -> Self {
        Self::hearing(vec![release()], HashMap::new(), Arc::default()).await
    }

    /// A rig whose MusicBrainz knows `releases` to match files to and
    /// `albums` to look a song's album up in, and whose AcoustID hears
    /// `heard` ([`Hears`]).
    async fn hearing(
        releases: Vec<Release>,
        heard: HashMap<&'static str, String>,
        albums: Arc<FixedAlbums>,
    ) -> Self {
        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-admin", "Ada", "admin").await.expect("admin");
        db.add_user("u-user", "Una", "user").await.expect("user");
        let dir = scratch.path().parent().expect("scratch dir").to_path_buf();
        let config = Arc::new(
            ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
                .expect("config"),
        );
        let platform = crate::common::TestPlatform::on(db.db(), &dir)
            .clock(clock.clone())
            .settings(config.clone())
            .build()
            .await;
        let (mut library, _) = library_at(&platform);
        library.imports.fingerprints = Arc::new(Hears(heard));
        let music = dir.join("music");
        std::fs::create_dir_all(&music).expect("music root");
        library
            .scans
            .add_root(
                Some("music".to_owned()),
                music.to_string_lossy().into_owned(),
                EffectivePolicy::Automatic,
            )
            .expect("root adds");
        let auth = AuthRig::on(&platform);
        let port = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases(releases))),
        ));
        let acquire = crate::common::bundles::acquire_knowing(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            port.clone(),
            albums,
        );
        let import = ScratchDir::new("import-folder");
        let rig = Self {
            acquire,
            port,
            config,
            clock,
            music,
            import,
            plugins: auth.platform.config.plugins_dir(),
            _db: scratch,
        };
        rig.set_folder(&rig.import);
        rig
    }

    fn set_folder(&self, path: &Path) {
        self.config
            .save_blocking(ImportFolder {
                path: path.to_string_lossy().into_owned(),
            })
            .expect("import folder saves");
    }

    /// One pass of the loop. A pass that ends waiting on an outside
    /// service answers an error for the loop's backoff; what it did is
    /// what the tests look at.
    async fn pass(&self) {
        let _ = self.acquire.import_folder.pass().await;
    }

    /// One pass after the album folders have been still for long enough.
    async fn pass_after_quiet(&self) {
        self.pass().await;
        self.clock.advance(QUIET);
        self.pass().await;
    }

    /// The import folder's real path, as its jobs name it.
    fn folder(&self) -> PathBuf {
        self.import.canonicalize().expect("import folder")
    }

    /// An album of the import folder as a restart left it: queued, its
    /// files and cover already published under its staging name, nothing
    /// recorded. Answers its item.
    async fn cut_off(&self, album: &str, files: &[&str]) -> i64 {
        let (dir, album_name) = (
            self.folder().to_string_lossy().into_owned(),
            album.to_owned(),
        );
        let paths: Vec<String> = files.iter().map(|file| format!("{album}/{file}")).collect();
        let staged = serde_json::to_string(&paths).expect("paths");
        let item = self
            .acquire
            .db
            .write("test.cut_off", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-cut', NULL, 'processing', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-cut', ?1, 'processing', 2, ?2, 1)",
                    rusqlite::params![album_name, staged],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .expect("seeded");
        let album_dir = self.folder().join(album);
        self.port
            .import(ImportRequest {
                task_id: format!("drop-{item}"),
                origin: ImportOrigin::Folder,
                staging: None,
                read_beneath: Some(vec![self.folder()]),
                release: release(),
                join: None,
                files: files
                    .iter()
                    .enumerate()
                    .map(|(track, file)| ImportFile {
                        path: album_dir.join(file),
                        track,
                        replaces: Vec::new(),
                        set_aside: false,
                    })
                    .collect(),
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                sidecars: vec![SidecarSource {
                    path: album_dir.join("cover.jpg"),
                    rel: "cover.jpg".to_owned(),
                }],
                require_tag_write: false,
            })
            .await
            .expect("the publish committed");
        item
    }

    fn item_status(&self, item: i64) -> String {
        self.acquire.db.db().one(
            "SELECT status FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item],
        )
    }

    fn drop_tracks(&self, imported: &str) -> i64 {
        self.acquire.db.db().one(
            "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed' \
             AND ingest_source = ?1",
            rusqlite::params![imported],
        )
    }
}

/// An album folder the import folder cannot place, `Odds`: nothing names an
/// album for its two files. Answers the first file's path.
fn leftover(folder: &Path) -> PathBuf {
    let odd = folder.join("Odds/09 Glory Box.flac");
    tagged(&odd, "flac_full_01.flac", "", "Glory Box", 9);
    tagged(
        &folder.join("Odds/10 Roads.flac"),
        "flac_full_02.flac",
        "",
        "Roads",
        10,
    );
    odd
}

fn admin() -> Viewer {
    Viewer {
        user_id: "u-admin".to_owned(),
        admin: true,
    }
}

fn user() -> Viewer {
    Viewer {
        user_id: "u-user".to_owned(),
        admin: false,
    }
}

/// The matched album goes in with its cover and leaves the folder; a file
/// the patterns do not name stays. The album nothing names stays where it is, listed for the admin with no expiry and hidden from a user, and a
/// held prune 91 days later leaves it in place; Discard deletes it.
#[tokio::test]
async fn an_album_goes_in_and_leaves_the_folder() {
    let rig = Rig::new().await;
    let album = rig.import.join("Portishead - Dummy");
    tagged(
        &album.join("01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    tagged(
        &album.join("02 Sour Times.flac"),
        "flac_full_02.flac",
        "Dummy",
        "Sour Times",
        2,
    );
    std::fs::write(album.join("cover.jpg"), b"a front cover").expect("cover");
    std::fs::write(album.join("notes.txt"), b"ripped in 1998").expect("notes");
    let odd = leftover(&rig.import);

    rig.pass_after_quiet().await;

    let shelf = rig.music.join("Portishead/Dummy");
    assert!(shelf.join("0101 Mysterons.flac").is_file());
    assert!(shelf.join("0102 Sour Times.flac").is_file());
    assert_eq!(
        std::fs::read(shelf.join("cover.jpg")).expect("cover in the library"),
        b"a front cover"
    );
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        2,
        "filed as from the import folder"
    );
    for gone in ["01 Mysterons.flac", "02 Sour Times.flac", "cover.jpg"] {
        assert!(!album.join(gone).exists(), "{gone} left the import folder");
    }
    assert!(
        album.join("notes.txt").is_file(),
        "a file no pattern names stays"
    );
    assert!(odd.is_file(), "an album it cannot place stays where it is");

    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    let entry = listed
        .iter()
        .find(|entry| entry.origin == EntryOrigin::ImportFolder)
        .expect("the leftover is listed for the admin");
    assert_eq!(entry.user_id, None);
    assert_eq!(entry.expires_at, None, "a person's own copy never expires");
    assert_eq!(entry.files.len(), 2);
    assert!(entry.files.iter().all(|file| file.root == HeldRoot::Import));
    assert!(
        entry
            .files
            .iter()
            .any(|file| file.path == "Odds/09 Glory Box.flac")
    );
    let mine = rig
        .acquire
        .held
        .list(&user(), None, None, false)
        .await
        .expect("held list");
    assert!(mine.is_empty(), "a user sees none of it: {mine:?}");
    assert!(
        rig.acquire
            .held
            .discard(&user(), entry.id, None)
            .await
            .is_err(),
        "a user cannot act on it"
    );

    rig.clock.advance(91 * 86_400_000);
    rig.acquire.held.tend().await;
    assert!(odd.is_file(), "the prune never touches the import folder");
    assert!(
        rig.acquire.held.get(&admin(), entry.id).await.is_ok(),
        "still listed after 91 days"
    );

    rig.acquire
        .held
        .discard(&admin(), entry.id, None)
        .await
        .expect("discard");
    assert!(!odd.exists(), "discard deletes it from the import folder");
    assert!(
        !rig.import.join("Odds").exists(),
        "the folder it leaves empty goes"
    );
    assert!(rig.import.is_dir(), "the import folder itself stays");
}

/// An album MusicBrainz cannot place goes in as a local-only album, filed
/// by its tags, and leaves the folder. It belongs to no one: nothing waits
/// in the held list.
#[tokio::test]
async fn an_album_nothing_identifies_goes_in_local_only() {
    let rig = Rig::new().await;
    let odd = rig.import.join("Odds/09 Glory Box.flac");
    tagged(&odd, "flac_full_01.flac", "Nothing Alike", "Glory Box", 9);

    rig.pass_after_quiet().await;

    assert!(
        rig.music
            .join("Portishead/Nothing Alike (1997)/0109 Glory Box.flac")
            .is_file()
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 1);
    assert!(!odd.exists(), "it left the import folder");
    let owners: Vec<Option<String>> = rig.acquire.db.db().column(
        "SELECT j.user_id FROM drop_import_items i JOIN drop_import_jobs j ON j.id = i.job_id",
        [],
    );
    assert_eq!(owners, vec![None], "the work belongs to no one");
    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    assert!(listed.is_empty(), "nothing waits: {listed:?}");
}

/// A folder that is not one album goes in as the albums its files' tags
/// name, each identified on its own, whether MusicBrainz knows one of them
/// or none: no song is filed under another's album. The files that name none
/// wait together, and its cover stays, since nothing says whose it is.
#[tokio::test]
async fn a_folder_of_several_albums_goes_in_album_by_album() {
    let rig = Rig::new().await;
    let mixed = rig.import.join("Mixed");
    for (name, fixture, album, title, track) in [
        ("a.flac", "flac_full_01.flac", "Dummy", "Mysterons", 1),
        ("b.flac", "flac_full_02.flac", "Dummy", "Sour Times", 2),
        (
            "c.flac",
            "flac_full_01.flac",
            "Nothing Alike",
            "Glory Box",
            9,
        ),
        ("d.flac", "flac_full_02.flac", "", "Roads", 0),
    ] {
        tagged(&mixed.join(name), fixture, album, title, track);
    }
    for (name, fixture, album, title) in [
        ("e.flac", "flac_full_01.flac", "Something Else", "Strangers"),
        ("f.flac", "flac_full_02.flac", "Another One", "Numb"),
    ] {
        tagged(
            &rig.import.join("Unknown").join(name),
            fixture,
            album,
            title,
            1,
        );
    }
    std::fs::write(mixed.join("cover.jpg"), b"a front cover").expect("cover");

    rig.pass_after_quiet().await;

    for placed in [
        "Portishead/Dummy/0101 Mysterons.flac",
        "Portishead/Dummy/0102 Sour Times.flac",
        "Portishead/Nothing Alike (1997)/0109 Glory Box.flac",
        "Portishead/Something Else (1997)/0101 Strangers.flac",
        "Portishead/Another One (1997)/0101 Numb.flac",
    ] {
        assert!(rig.music.join(placed).is_file(), "{placed}");
    }
    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    let waiting: Vec<&str> = listed
        .iter()
        .flat_map(|entry| &entry.files)
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(waiting, ["Mixed/d.flac"]);
    let mut left: Vec<String> = std::fs::read_dir(&mixed)
        .expect("the folder")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    left.sort();
    assert_eq!(left, ["cover.jpg", "d.flac"]);
}

/// A song with no album tag goes in on the album its sound and its tags
/// prove together: the one the library already has first, else its artist's
/// own. One whose title is another song's, whose length is another
/// version's, or that only a compilation carries, is held with the others,
/// and none is while MusicBrainz does not answer for one of them.
#[tokio::test]
async fn a_loose_song_goes_on_the_album_its_sound_proves() {
    let recording = |n: u32| format!("7d0b7a1e-0000-4000-8000-0000000004{n:02}");
    let mbid = |n: u32| format!("7d0b7a1e-0000-4000-8000-0000000005{n:02}");
    let mut third = release();
    third.id = mbid(1);
    third.release_group_id = mbid(2);
    third.title = "Third".to_owned();
    third.tracks.truncate(1);
    third.media[0].track_count = 1;
    third.tracks[0].id = mbid(3);
    third.tracks[0].recording_id = recording(5);
    third.tracks[0].title = "Strangers".to_owned();

    let on = |release: &str, group: &str, secondary: &[&str], date: &str| ReleaseCandidate {
        id: release.to_owned(),
        status: Some("Official".to_owned()),
        date: Some(date.to_owned()),
        release_group_mbid: group.to_owned(),
        primary_type: Some("Album".to_owned()),
        secondary_types: secondary.iter().map(|kind| (*kind).to_owned()).collect(),
    };
    let listing = |id: &str, group: &str, title: &str, songs: &[(&str, u32, Option<f64>)]| {
        let release = AlbumRelease {
            id: id.to_owned(),
            title: title.to_owned(),
            release_group_mbid: group.to_owned(),
            artist: "Portishead".to_owned(),
            various_artists: false,
            year: None,
            barcode: None,
            tracks: songs
                .iter()
                .zip(1..)
                .map(|((title, n, seconds), position)| AlbumTrack {
                    disc: 1,
                    position,
                    title: (*title).to_owned(),
                    duration_seconds: *seconds,
                    recording_mbid: recording(*n),
                    release_track_mbid: String::new(),
                    isrcs: Vec::new(),
                })
                .collect(),
        };
        (id.to_owned(), release)
    };
    let (early, early_group, hits, hits_group) = (mbid(4), mbid(5), mbid(6), mbid(7));
    let albums = Arc::new(FixedAlbums {
        recordings: HashMap::from([
            (
                recording(1),
                vec![
                    on(&early, &early_group, &[], "1990"),
                    on(RELEASE, GROUP, &[], "1994"),
                ],
            ),
            (
                recording(5),
                vec![
                    on(&hits, &hits_group, &["Compilation"], "1990"),
                    on(&third.id, &third.release_group_id, &[], "2008"),
                ],
            ),
            (
                recording(6),
                vec![on(&hits, &hits_group, &["Compilation"], "1990")],
            ),
            (recording(7), vec![on(&early, &early_group, &[], "1990")]),
            (recording(8), vec![on(&early, &early_group, &[], "1990")]),
        ]),
        releases: HashMap::from([
            listing(RELEASE, GROUP, "Dummy", &[("Sour Times", 1, Some(0.3))]),
            listing(
                &third.id,
                &third.release_group_id,
                "Third",
                &[("Strangers", 5, None)],
            ),
            listing(
                &hits,
                &hits_group,
                "Hits",
                &[("Strangers", 5, None), ("Numb", 6, None)],
            ),
            listing(
                &early,
                &early_group,
                "Early",
                &[
                    ("Sour Times", 1, Some(0.3)),
                    ("Roads", 7, None),
                    ("Biscuit", 8, Some(200.0)),
                ],
            ),
        ]),
        unanswered: Some(recording(5)).into(),
        ..FixedAlbums::default()
    });
    let heard = HashMap::from([
        ("sour.flac", recording(1)),
        ("strangers.flac", recording(5)),
        ("numb.flac", recording(6)),
        ("other title.flac", recording(7)),
        ("other length.flac", recording(8)),
    ]);
    let rig = Rig::hearing(vec![release(), third], heard, albums.clone()).await;
    tagged(
        &rig.import.join("Dummy/01.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    rig.pass_after_quiet().await;
    assert!(
        rig.music
            .join("Portishead/Dummy/0101 Mysterons.flac")
            .is_file()
    );

    for (name, title) in [
        ("sour.flac", "Sour Times"),
        ("strangers.flac", "Strangers"),
        ("numb.flac", "Numb"),
        ("other title.flac", "Glory Box"),
        ("other length.flac", "Biscuit"),
        ("unheard.flac", "Mourning Air"),
    ] {
        let path = rig.import.join("Loose").join(name);
        tagged(&path, "flac_full_02.flac", "", title, 0);
    }
    rig.pass_after_quiet().await;
    let listed = rig.acquire.held.list(&admin(), None, None, false).await;
    assert!(
        listed.expect("held list").is_empty(),
        "an outage holds none"
    );
    *albums.unanswered.lock().expect("outage") = None;
    rig.pass().await;

    for placed in [
        "Portishead/Dummy/0102 Sour Times.flac",
        "Portishead/Third/0101 Strangers.flac",
    ] {
        assert!(rig.music.join(placed).is_file(), "{placed}");
    }
    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    assert_eq!(listed.len(), 1, "one entry holds the rest: {listed:?}");
    let mut waiting: Vec<&str> = listed[0]
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    waiting.sort_unstable();
    assert_eq!(
        waiting,
        [
            "Loose/numb.flac",
            "Loose/other length.flac",
            "Loose/other title.flac",
            "Loose/unheard.flac",
        ]
    );
}

/// An album folder whose files keep changing is not taken until they have
/// been still for three minutes.
#[tokio::test]
async fn a_folder_still_changing_waits() {
    let rig = Rig::new().await;
    let album = rig.import.join("Portishead - Dummy");
    tagged(
        &album.join("01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    rig.pass().await;
    rig.clock.advance(120_000);
    tagged(
        &album.join("02 Sour Times.flac"),
        "flac_full_02.flac",
        "Dummy",
        "Sour Times",
        2,
    );
    rig.pass().await;
    rig.clock.advance(120_000);
    rig.pass().await;
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        0,
        "the folder changed two minutes ago"
    );
    assert!(album.join("01 Mysterons.flac").is_file());

    rig.clock.advance(70_000);
    rig.pass().await;
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        2,
        "still for three minutes: taken whole"
    );
    assert!(!album.join("01 Mysterons.flac").exists());
}

/// A linked album folder is never read or removed, and its target stays
/// whole. A folder set inside a library folder imports nothing and its
/// status says why.
#[tokio::test]
async fn links_and_overlaps_are_refused() {
    let rig = Rig::new().await;
    let outside = ScratchDir::new("import-folder-outside");
    let target = outside.join("Portishead - Dummy/01 Mysterons.flac");
    tagged(&target, "flac_full_01.flac", "Dummy", "Mysterons", 1);
    std::os::unix::fs::symlink(
        outside.join("Portishead - Dummy"),
        rig.import.join("Linked"),
    )
    .expect("link");

    rig.pass_after_quiet().await;
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        0,
        "a link is never followed"
    );
    assert!(target.is_file(), "its target stays");

    let inside = rig.music.join("incoming");
    tagged(
        &inside.join("Portishead - Dummy/01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    rig.set_folder(&inside);
    rig.pass_after_quiet().await;
    let status = rig.acquire.import_folder.status().await;
    assert_eq!(status.state, ImportFolderState::Overlaps);
    assert_eq!(
        status.overlap.map(|(kind, _)| kind),
        Some(ImportFolderOverlap::Library)
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 0, "nothing is imported");
    assert!(
        inside
            .join("Portishead - Dummy/01 Mysterons.flac")
            .is_file()
    );
}

/// An enabled download plugin's folder inside the import folder imports
/// nothing: the loop would take the plugin's downloads as the person's
/// albums, and the plugin's landings could remove the person's files.
#[tokio::test]
async fn a_download_plugins_folder_inside_is_refused() {
    use droppedneedle_kernel::runtime_config::sections::PluginConfig;

    let rig = Rig::new().await;
    let plugin = rig.plugins.join("fetcher");
    std::fs::create_dir_all(&plugin).expect("plugin folder");
    std::fs::write(
        plugin.join("plugin.toml"),
        "[plugin]\n\
         name = \"fetcher\"\n\
         version = \"1.0.0\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Fetcher\"\n\
         capabilities = [\"download_client\"]\n\
         [[capability]]\n\
         id = \"download_client\"\n\
         source = \"fetcher\"\n\
         display_name = \"Fetcher\"\n\
         [[settings]]\n\
         key = \"downloads_dir\"\n\
         label = \"Downloads directory\"\n",
    )
    .expect("manifest");
    let downloads = rig.import.join("fetcher-downloads");
    std::fs::create_dir_all(&downloads).expect("plugin downloads");
    rig.config
        .save_plugin_blocking(
            "fetcher",
            PluginConfig {
                enabled: true,
                settings: std::collections::HashMap::from([(
                    "downloads_dir".to_owned(),
                    downloads.to_string_lossy().into_owned(),
                )]),
            },
            &std::collections::HashSet::new(),
        )
        .expect("plugin saves");

    let status = rig.acquire.import_folder.status().await;
    assert_eq!(status.state, ImportFolderState::Overlaps);
    assert_eq!(
        status.overlap.map(|(kind, _)| kind),
        Some(ImportFolderOverlap::Downloads)
    );
}

/// An album whose publish committed before a restart cut it off, one of
/// whose files changed since: the unchanged file leaves the folder (its
/// bytes are the library's), the changed one stays, and the library keeps
/// one copy of each track.
#[tokio::test]
async fn a_cut_off_album_leaves_only_what_the_library_holds() {
    let rig = Rig::new().await;
    let album = rig.folder().join("Portishead - Dummy");
    tagged(
        &album.join("01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    tagged(
        &album.join("02 Sour Times.flac"),
        "flac_full_02.flac",
        "Dummy",
        "Sour Times",
        2,
    );
    std::fs::write(album.join("cover.jpg"), b"a front cover").expect("cover");
    rig.cut_off(
        "Portishead - Dummy",
        &["01 Mysterons.flac", "02 Sour Times.flac"],
    )
    .await;
    {
        use std::io::Write as _;
        let mut changed = std::fs::OpenOptions::new()
            .append(true)
            .open(album.join("02 Sour Times.flac"))
            .expect("open");
        changed.write_all(&[0u8; 16]).expect("bytes change");
    }

    rig.pass().await;

    assert!(
        !album.join("01 Mysterons.flac").exists(),
        "its bytes are in the library"
    );
    assert!(
        album.join("02 Sour Times.flac").is_file(),
        "changed bytes stay"
    );
    assert!(
        !album.join("cover.jpg").exists(),
        "the cover it placed leaves too"
    );
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        2,
        "one library copy of each track"
    );
}

/// An album all of whose files a publish placed before a restart settles
/// as imported, and its files and cover leave the folder.
#[tokio::test]
async fn a_cut_off_album_already_in_settles_as_imported() {
    let rig = Rig::new().await;
    let album = rig.folder().join("Portishead - Dummy");
    tagged(
        &album.join("01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    tagged(
        &album.join("02 Sour Times.flac"),
        "flac_full_02.flac",
        "Dummy",
        "Sour Times",
        2,
    );
    std::fs::write(album.join("cover.jpg"), b"a front cover").expect("cover");
    let item = rig
        .cut_off(
            "Portishead - Dummy",
            &["01 Mysterons.flac", "02 Sour Times.flac"],
        )
        .await;

    rig.pass().await;

    assert_eq!(rig.item_status(item), "imported");
    assert!(!album.exists(), "its files, cover and folder are gone");
    assert!(rig.music.join("Portishead/Dummy/cover.jpg").is_file());
    assert_eq!(rig.drop_tracks("drop_folder"), 2);
}

/// An album done arriving is not taken while a library scan runs, and is
/// once it ends.
#[tokio::test]
async fn a_ready_album_waits_out_a_scan() {
    let rig = Rig::new().await;
    let album = rig.import.join("Portishead - Dummy");
    tagged(
        &album.join("01 Mysterons.flac"),
        "flac_full_01.flac",
        "Dummy",
        "Mysterons",
        1,
    );
    let scan = |state: &'static str| {
        rig.acquire.db.write("test.scan", move |tx| {
            tx.execute(
                "INSERT INTO library_scan_runs (id, kind, trigger, state, phase, \
                 aggregate_scope, queued_at, updated_at) \
                 VALUES ('run-1', 'incremental', 'manual', ?1, 'indexing', '[]', 1, 1) \
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state",
                [state],
            )?;
            Ok(())
        })
    };
    scan("indexing").await.expect("a scan runs");
    rig.pass_after_quiet().await;
    assert_eq!(
        rig.acquire.import_folder.status().await.state,
        ImportFolderState::WaitingForScan
    );
    assert!(
        album.join("01 Mysterons.flac").is_file(),
        "nothing taken while it runs"
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 0);

    scan("completed").await.expect("the scan ends");
    rig.pass().await;
    assert_eq!(rig.drop_tracks("drop_folder"), 1, "taken once it ended");
    assert!(!album.join("01 Mysterons.flac").exists());
}

/// A leftover whose file changed since it was listed is not the file a
/// person was shown: Discard refuses it and leaves it, and the next pass
/// takes the old row off the list and looks at the file again.
#[tokio::test]
async fn a_leftover_that_changed_is_looked_at_again() {
    let rig = Rig::new().await;
    // A file with no album tag in a folder that names no album: nothing
    // places it.
    let odd = rig.import.join("Odds/09 Glory Box.flac");
    tagged(&odd, "flac_full_01.flac", "", "Glory Box", 9);
    rig.pass_after_quiet().await;
    let listed = |entries: Vec<droppedneedle_acquire::held::store::Entry>| {
        entries
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
    };
    let first = listed(
        rig.acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("list"),
    )
    .expect("the leftover is listed");
    {
        use std::io::Write as _;
        let mut changed = std::fs::OpenOptions::new()
            .append(true)
            .open(&odd)
            .expect("open");
        changed.write_all(&[0u8; 16]).expect("bytes change");
    }

    assert!(
        rig.acquire
            .held
            .discard(&admin(), first.id, None)
            .await
            .is_err(),
        "a changed file is not deleted as the one listed"
    );
    assert!(odd.is_file());

    rig.pass_after_quiet().await;
    let again = listed(
        rig.acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("list"),
    )
    .expect("looked at again and listed");
    assert_ne!(again.id, first.id, "the old row went");
    assert!(odd.is_file());

    // One held before folders were split into albums and songs gets one look
    // by those rules, and no more.
    rig.acquire
        .db
        .write("test.older_hold", |tx| {
            Ok(tx.execute("UPDATE acquire_held_entries SET retry_tries = 1", [])?)
        })
        .await
        .expect("an older hold");
    let mut looks = vec![again.id];
    for _ in 0..2 {
        rig.pass().await;
        let entries = rig.acquire.held.list(&admin(), None, None, false).await;
        looks.push(listed(entries.expect("list")).expect("still listed").id);
    }
    assert!(looks[0] != looks[1] && looks[1] == looks[2], "{looks:?}");
}

/// Switching the import folder leaves the old one's leftover as it is: a
/// file at the same path in the new folder is new work of its own, the old
/// leftover stays listed, Match on it says its folder is no longer set, and
/// Discard only takes it off the list.
#[tokio::test]
async fn a_new_folder_neither_blocks_nor_drops_the_old_ones_leftovers() {
    let rig = Rig::new().await;
    let odd = leftover(&rig.import);
    rig.pass_after_quiet().await;
    let leftovers = || async {
        rig.acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("list")
            .into_iter()
            .filter(|entry| entry.origin == EntryOrigin::ImportFolder)
            .collect::<Vec<_>>()
    };
    let old = leftovers().await;
    assert_eq!(old.len(), 1, "the old folder's leftover");

    // The same files, same size and time, at the same paths in a new folder.
    let other = ScratchDir::new("import-folder-b");
    let copy = other.join("Odds/09 Glory Box.flac");
    std::fs::create_dir_all(copy.parent().expect("folder")).expect("folder");
    for name in ["09 Glory Box.flac", "10 Roads.flac"] {
        let (from, to) = (
            rig.import.join("Odds").join(name),
            other.join("Odds").join(name),
        );
        std::fs::copy(&from, &to).expect("copy");
        let modified = std::fs::metadata(&from)
            .and_then(|meta| meta.modified())
            .expect("time");
        std::fs::File::options()
            .write(true)
            .open(&to)
            .and_then(|file| file.set_modified(modified))
            .expect("same time");
    }
    rig.set_folder(&other);
    rig.pass_after_quiet().await;

    let now = leftovers().await;
    assert_eq!(now.len(), 2, "the new folder's file is new work: {now:?}");
    assert!(
        now.iter().any(|entry| entry.id == old[0].id),
        "the old leftover stays"
    );

    let matched = rig
        .acquire
        .held
        .match_album(&admin(), old[0].id, GROUP, None, "u-admin")
        .await;
    assert!(
        matched
            .as_ref()
            .is_err_and(|error| error.to_string().contains("no longer set")),
        "{matched:?}"
    );
    rig.acquire
        .held
        .discard(&admin(), old[0].id, None)
        .await
        .expect("taken off the list");
    assert!(odd.is_file(), "nothing in the old folder is touched");
    assert!(copy.is_file());
    let left = leftovers().await;
    assert_eq!(left.len(), 1);
    assert_ne!(left[0].id, old[0].id);
}

/// Play reads a leftover beneath its real folder and follows no link on
/// the way: an album folder swapped for a link once the file is checked
/// streams nothing from where the link points.
#[tokio::test]
async fn play_never_streams_through_a_folder_swapped_for_a_link() {
    let rig = Rig::new().await;
    let odd = leftover(&rig.import);
    rig.pass_after_quiet().await;
    let entry = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list")
        .into_iter()
        .find(|entry| entry.origin == EntryOrigin::ImportFolder)
        .expect("the leftover is listed");
    let file_id = entry
        .files
        .iter()
        .find(|file| file.path == "Odds/09 Glory Box.flac")
        .expect("held")
        .id
        .to_string();
    let play = || {
        audio_handler(
            State(rig.acquire.held.clone()),
            User(test_principal(
                "u-admin",
                Role::Admin,
                "sess-admin",
                SessionKind::Standard,
            )),
            AxumPath(file_id.clone()),
            HeaderMap::new(),
        )
    };
    let heard = play().await.expect("it plays").into_body();
    assert_eq!(
        axum::body::to_bytes(heard, usize::MAX)
            .await
            .expect("the whole file"),
        std::fs::read(&odd).expect("leftover")
    );

    let answer = play().await.expect("the file is checked");
    assert_eq!(answer.status(), StatusCode::OK);

    let elsewhere = ScratchDir::new("import-elsewhere");
    let size = std::fs::metadata(&odd).expect("leftover").len();
    std::fs::create_dir_all(elsewhere.join("Odds")).expect("folder");
    std::fs::write(
        elsewhere.join("Odds/09 Glory Box.flac"),
        vec![b'x'; usize::try_from(size).expect("size")],
    )
    .expect("a file of the same size");
    std::fs::rename(rig.import.join("Odds"), elsewhere.join("moved")).expect("moved out");
    std::os::unix::fs::symlink(elsewhere.join("Odds"), rig.import.join("Odds"))
        .expect("swapped for a link");

    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    assert!(body.is_err(), "the swapped folder is refused at the read");
}

/// A leftover a person moves out of the import folder (into another
/// folder, or away) leaves the held list by itself: the next pass finds
/// its files absent and resolves them, with nothing pressed.
#[tokio::test]
async fn a_leftover_moved_out_of_the_folder_leaves_the_list() {
    let rig = Rig::new().await;
    let odd = leftover(&rig.import);
    rig.pass_after_quiet().await;
    let held = |rig: &Rig| {
        let held = rig.acquire.held.clone();
        async move {
            held.list(&admin(), None, None, false)
                .await
                .expect("held list")
                .into_iter()
                .filter(|entry| entry.origin == EntryOrigin::ImportFolder)
                .count()
        }
    };
    assert_eq!(held(&rig).await, 1, "the leftover is listed");

    let away = ScratchDir::new("moved-away");
    std::fs::rename(rig.import.join("Odds"), away.join("Odds")).expect("moved away");
    assert!(!odd.exists());

    rig.pass_after_quiet().await;
    rig.acquire.held.tend().await;
    assert_eq!(held(&rig).await, 0, "files no longer there are not listed");
}

/// Deleting one of two held files drops only that file; swapping the album
/// folder for a symlink to an empty folder outside fails closed; an entry
/// being acted on (`placing`) is skipped; and switching the import folder
/// leaves the old folder's leftover listed even after its files are deleted.
#[tokio::test]
async fn vanished_check_keeps_siblings_links_claims_and_old_folders() {
    let rig = Rig::new().await;
    let odd = leftover(&rig.import);
    rig.pass_after_quiet().await;
    let leftovers = || async {
        rig.acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list")
            .into_iter()
            .filter(|entry| entry.origin == EntryOrigin::ImportFolder)
            .collect::<Vec<_>>()
    };

    // 1. Partial vanish: deleting 1 of 2 files removes only that file.
    std::fs::remove_file(&odd).expect("remove first file");
    rig.acquire.held.tend().await;
    let after_partial = leftovers().await;
    assert_eq!(after_partial.len(), 1, "entry stays open with sibling");
    let entry_id = after_partial[0].id;
    let paths: Vec<&str> = after_partial[0]
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, vec!["Odds/10 Roads.flac"]);

    // 2. Symlinked subfolder: swapping `Odds/` for a link to an empty
    // outside folder fails closed and keeps the entry listed.
    let moved = ScratchDir::new("moved-odds");
    let empty_outside = ScratchDir::new("empty-outside");
    std::fs::rename(rig.import.join("Odds"), moved.join("Odds")).expect("move odds");
    std::os::unix::fs::symlink(&empty_outside, rig.import.join("Odds")).expect("link odds");
    rig.acquire.held.tend().await;
    let after_link = leftovers().await;
    assert_eq!(
        after_link.len(),
        1,
        "symlinked subfolder must fail closed and keep entry listed"
    );
    assert_eq!(after_link[0].files.len(), 1);

    // Remove the symlink so `Odds/` is genuinely gone on disk.
    std::fs::remove_file(rig.import.join("Odds")).expect("remove symlink");
    assert!(!rig.import.join("Odds").exists());

    // 3. Claimed entry (`placing`): skipped even when its file is gone.
    rig.acquire
        .db
        .write("test.claim_entry", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'placing' WHERE id = ?1",
                [entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("claim entry");
    rig.acquire.held.tend().await;
    let after_claim = leftovers().await;
    assert_eq!(after_claim.len(), 1, "placing entry stays listed");
    assert_eq!(after_claim[0].state, EntryState::Placing);
    assert_eq!(after_claim[0].files.len(), 1);

    // 4. Old import folder: once switched away, deleting the old folder's
    // files leaves its leftover listed after `tend()`.
    rig.acquire
        .db
        .write("test.release_entry", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'held' WHERE id = ?1",
                [entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("release entry");
    let other = ScratchDir::new("import-folder-other");
    rig.set_folder(&other);
    rig.acquire.held.tend().await;
    let after_switch = leftovers().await;
    assert_eq!(after_switch.len(), 1, "old folder's leftover stays listed");
    assert_eq!(after_switch[0].id, entry_id);
    assert_eq!(after_switch[0].files.len(), 1);
}
