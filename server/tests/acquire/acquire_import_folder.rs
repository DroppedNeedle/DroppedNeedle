//! The import folder: an album copied in goes into the library with its
//! cover and leaves the folder, as a local-only album when nothing
//! identifies it; one whose files name two albums stays there, listed for
//! admins only and never pruned; a folder still changing waits; a link is
//! never followed and a folder overlapping the library imports nothing.
//! Real landing port, publisher and catalog over one scratch database on a
//! manual clock; MusicBrainz is a scripted release source.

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
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::{Role, User};
use droppedneedle_kernel::runtime_config::sections::ImportFolder;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_library::import::SidecarSource;
use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::save_tags;

use crate::common::ScratchDir;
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

/// A fixture copy at `path`, tagged as one track of `album` (none when
/// empty), without MusicBrainz ids.
fn tagged(path: &Path, fixture: &str, album: &str, title: &str, track: u32) {
    tagged_full(
        path,
        fixture,
        album,
        "Portishead",
        Some("Portishead"),
        false,
        title,
        track,
    );
}

/// A fixture copy at `path` with explicit artist, optional album artist, and
/// compilation flag, without MusicBrainz ids.
#[allow(clippy::too_many_arguments)]
fn tagged_full(
    path: &Path,
    fixture: &str,
    album: &str,
    artist: &str,
    album_artist: Option<&str>,
    compilation: bool,
    title: &str,
    track: u32,
) {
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
        TagEdit::new(TagField::Artist, vec![artist.to_owned()]),
        TagEdit::new(
            TagField::AlbumArtist,
            album_artist
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .into_iter()
                .collect(),
        ),
        TagEdit::new(
            TagField::Compilation,
            compilation.then(|| "1".to_owned()).into_iter().collect(),
        ),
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
        Self::with_sources(Arc::new(FixedReleases::one(release()))).await
    }

    async fn with_sources(
        sources: Arc<dyn droppedneedle_library::identify::sources::ReleaseSource>,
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
        let (library, _) = library_at(&platform);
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
        let port = Arc::new(LibraryLanding::new(&library, every_priority(sources)));
        let acquire = crate::common::bundles::acquire_landing_at(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            port.clone(),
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

/// Over 60 files across two albums split and import cleanly; over 60 files
/// under one album still hold as `TooManyFiles`.
#[tokio::test]
async fn over_limit_folder_splits_multi_album_and_holds_single_album() {
    let rig = Rig::new().await;
    let mixed = rig.import.join("BigMixed");
    for idx in 1..=31u32 {
        tagged(
            &mixed.join(format!("a_{idx:02}.flac")),
            "flac_full_01.flac",
            "Alpha Set",
            &format!("Alpha {idx}"),
            idx,
        );
        tagged(
            &mixed.join(format!("b_{idx:02}.flac")),
            "flac_full_02.flac",
            "Beta Set",
            &format!("Beta {idx}"),
            idx,
        );
    }
    let single = rig.import.join("BigSingle");
    for idx in 1..=61u32 {
        tagged(
            &single.join(format!("s_{idx:02}.flac")),
            "flac_full_01.flac",
            "One Huge Album",
            &format!("Track {idx}"),
            idx,
        );
    }

    rig.pass_after_quiet().await;

    assert!(
        !mixed.exists(),
        "62-file multi-album folder splits, imports, and clears"
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 62);
    assert!(
        rig.music
            .join("Portishead/Alpha Set (1997)/0101 Alpha 1.flac")
            .is_file()
    );
    assert!(
        rig.music
            .join("Portishead/Beta Set (1997)/0131 Beta 31.flac")
            .is_file()
    );
    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    assert_eq!(listed.len(), 1, "only the single 61-track album waits");
    assert_eq!(listed[0].files.len(), 61);
    assert!(
        listed[0]
            .files
            .iter()
            .all(|file| file.reason == droppedneedle_acquire::reason::Reason::TooManyFiles)
    );
}

/// Same-title albums with distinct explicit `ALBUMARTIST` tags split and
/// import separately, while an unmatched compilation lacking `ALBUMARTIST`
/// and `TCMP=1` stays held intact instead of shattering into 1-track albums.
#[tokio::test]
async fn same_title_distinct_album_artists_split_and_unmatched_compilation_stays_held() {
    let rig = Rig::new().await;
    let same = rig.import.join("SameTitle");
    tagged_full(
        &same.join("a.flac"),
        "flac_full_01.flac",
        "Greatest Hits",
        "Artist A",
        Some("Artist A"),
        false,
        "First Song",
        1,
    );
    tagged_full(
        &same.join("b.flac"),
        "flac_full_02.flac",
        "Greatest Hits",
        "Artist B",
        Some("Artist B"),
        false,
        "Second Song",
        1,
    );
    let comp = rig.import.join("UnmatchedComp");
    tagged_full(
        &comp.join("c.flac"),
        "flac_full_01.flac",
        "Summer Mix",
        "Singer One",
        None,
        false,
        "Track One",
        1,
    );
    tagged_full(
        &comp.join("d.flac"),
        "flac_full_02.flac",
        "Summer Mix",
        "Singer Two",
        None,
        false,
        "Track Two",
        2,
    );

    rig.pass_after_quiet().await;

    assert!(
        rig.music
            .join("Artist A/Greatest Hits (1997)/0101 First Song.flac")
            .is_file()
    );
    assert!(
        rig.music
            .join("Artist B/Greatest Hits (1997)/0101 Second Song.flac")
            .is_file()
    );
    assert!(!same.exists(), "same-title albums split and left");

    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    assert_eq!(
        listed.len(),
        1,
        "unmatched compilation stays held as one entry"
    );
    let mut held_paths: Vec<&str> = listed[0].files.iter().map(|f| f.path.as_str()).collect();
    held_paths.sort();
    assert_eq!(held_paths, ["UnmatchedComp/c.flac", "UnmatchedComp/d.flac"]);
    assert_eq!(
        rig.drop_tracks("drop_folder"),
        2,
        "compilation tracks were never shattered into separate local-only albums"
    );
}

/// An untagged leftover inside an `Artist - Misc` mixed folder stays held on
/// initial run AND on Held Retry instead of inheriting `"Misc"` from the
/// parent folder name as a fake local-only album.
#[tokio::test]
async fn untagged_leftover_in_artist_dash_folder_stays_held_even_on_retry() {
    let rig = Rig::new().await;
    let mixed = rig.import.join("Portishead - Misc");
    tagged(
        &mixed.join("a.flac"),
        "flac_full_01.flac",
        "Nothing Alike",
        "Glory Box",
        1,
    );
    tagged(&mixed.join("b.flac"), "flac_full_02.flac", "", "Roads", 2);

    rig.pass_after_quiet().await;

    assert!(
        rig.music
            .join("Portishead/Nothing Alike (1997)/0101 Glory Box.flac")
            .is_file()
    );
    assert!(
        !rig.music.join("Portishead/Misc").exists()
            && !rig.music.join("Portishead/Misc (1997)").exists(),
        "untagged rest must not inherit parent folder name on initial pass"
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 1);
    let listed = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list");
    assert_eq!(listed.len(), 1, "untagged leftover waits for review");
    let entry_id = listed[0].id;
    assert_eq!(listed[0].files.len(), 1);
    assert_eq!(listed[0].files[0].path, "Portishead - Misc/b.flac");

    // Re-arm the entry's one-look retry and run Held Retry (`retry_entry`).
    rig.acquire
        .db
        .write("test.rearm_retry", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET retry_tries = 0, retry_at = NULL WHERE id = ?1",
                [entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("rearm retry");
    rig.acquire.held.tend().await;

    let tries: i64 = rig.acquire.db.db().one(
        "SELECT retry_tries FROM acquire_held_entries WHERE id = ?1",
        rusqlite::params![entry_id],
    );
    assert!(tries >= 1, "Held Retry actually ran on the entry");
    assert!(
        !rig.music.join("Portishead/Misc").exists()
            && !rig.music.join("Portishead/Misc (1997)").exists(),
        "untagged rest must not inherit parent folder name on Held Retry"
    );
    assert_eq!(rig.drop_tracks("drop_folder"), 1);
    let still_held = rig
        .acquire
        .held
        .list(&admin(), None, None, false)
        .await
        .expect("held list after retry");
    assert_eq!(still_held.len(), 1);
    assert_eq!(still_held[0].files[0].path, "Portishead - Misc/b.flac");
    assert!(mixed.join("b.flac").is_file());
}

/// Crash recovery (`settle_placed`) and Held Match / Held Import on a split
/// folder leave shared sidecars (`cover.jpg`, `rip.cue`) untouched in the
/// import folder and never copy them into the library.
#[tokio::test]
async fn crash_recovery_and_held_actions_keep_split_folder_sidecars() {
    // 1. Crash recovery (`settle_placed`) on a split folder keeps cover.jpg and rip.cue.
    {
        let rig = Rig::new().await;
        let split_dir = rig.import.join("SplitCrash");
        tagged(
            &split_dir.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        tagged(
            &split_dir.join("02 Sour Times.flac"),
            "flac_full_02.flac",
            "Dummy",
            "Sour Times",
            2,
        );
        tagged(
            &split_dir.join("03 Glory Box.flac"),
            "flac_full_01.flac",
            "Other Album",
            "Glory Box",
            3,
        );
        std::fs::write(split_dir.join("cover.jpg"), b"shared cover").expect("cover");
        std::fs::write(split_dir.join("rip.cue"), b"shared cue").expect("cue");

        let dir = rig.folder().to_string_lossy().into_owned();
        let part1 = serde_json::to_string(&[
            "SplitCrash/01 Mysterons.flac",
            "SplitCrash/02 Sour Times.flac",
        ])
        .expect("part1");
        let part2 = serde_json::to_string(&["SplitCrash/03 Glory Box.flac"]).expect("part2");
        let item1 = rig
            .acquire
            .db
            .write("test.split_crash_seed", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-split-crash', NULL, 'processing', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-crash', 'SplitCrash', \
                     'processing', 2, ?1, 1)",
                    [part1],
                )?;
                let item1 = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-crash', 'SplitCrash', \
                     'processing', 1, ?1, 1)",
                    [part2],
                )?;
                Ok(item1)
            })
            .await
            .expect("seed split crash");

        let real_split = rig.folder().join("SplitCrash");
        rig.port
            .import(ImportRequest {
                task_id: format!("drop-{item1}"),
                origin: ImportOrigin::Folder,
                staging: None,
                read_beneath: Some(vec![rig.folder()]),
                release: release(),
                join: None,
                files: vec![
                    ImportFile {
                        path: real_split.join("01 Mysterons.flac"),
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    },
                    ImportFile {
                        path: real_split.join("02 Sour Times.flac"),
                        track: 1,
                        replaces: Vec::new(),
                        set_aside: false,
                    },
                ],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                // Include cover.jpg in the pre-crash publish record so a buggy
                // `settle_placed` that collects sidecars on a shared folder
                // would delete `cover.jpg` during `remove_imported`.
                sidecars: vec![SidecarSource {
                    path: real_split.join("cover.jpg"),
                    rel: "cover.jpg".to_owned(),
                }],
                require_tag_write: false,
            })
            .await
            .expect("pre-crash publish");

        rig.pass().await;

        assert_eq!(rig.item_status(item1), "imported");
        assert!(!split_dir.join("01 Mysterons.flac").exists());
        assert!(!split_dir.join("02 Sour Times.flac").exists());
        assert!(!split_dir.join("03 Glory Box.flac").exists());
        assert!(
            split_dir.join("cover.jpg").is_file(),
            "crash recovery on split folder must keep shared cover.jpg"
        );
        assert!(
            split_dir.join("rip.cue").is_file(),
            "crash recovery on split folder must keep shared rip.cue"
        );
    }

    // 2. Held Match and Held Import on a split folder keep cover.jpg untouched.
    {
        use droppedneedle_library::identify::sources::{
            Edition, EditionPage, EditionQuery, ReleaseHit, ReleaseSource, SourceError,
        };
        struct MatchableRelease(Release);
        impl ReleaseSource for MatchableRelease {
            fn search<'a>(
                &'a self,
                _title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn release<'a>(
                &'a self,
                mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>>
            {
                let found = self.0.answers_to(mbid).then(|| self.0.clone());
                Box::pin(async move { Ok(found) })
            }
            fn canonical_recording<'a>(
                &'a self,
                _mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>>
            {
                Box::pin(async { Ok(None) })
            }
            fn search_editions<'a>(
                &'a self,
                query: &'a EditionQuery,
            ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
                let matches = query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| group.eq_ignore_ascii_case(&self.0.release_group_id));
                let items = if matches {
                    vec![Edition {
                        release_mbid: self.0.id.clone(),
                        release_group_mbid: self.0.release_group_id.clone(),
                        title: self.0.title.clone(),
                        disc_count: 1,
                        track_count: self.0.tracks.len() as u32,
                        score: 100,
                        ..Edition::default()
                    }]
                } else {
                    Vec::new()
                };
                let total = items.len() as u64;
                Box::pin(async move {
                    Ok(EditionPage {
                        items,
                        total,
                        offset: u64::from(query.offset),
                    })
                })
            }
        }
        let rig = Rig::with_sources(Arc::new(MatchableRelease(release()))).await;
        let held_dir = rig.import.join("SplitHeld");
        tagged(
            &held_dir.join("a.flac"),
            "flac_full_01.flac",
            "Nothing Alike",
            "Glory Box",
            1,
        );
        tagged(
            &held_dir.join("b.flac"),
            "flac_full_02.flac",
            "",
            "Mysterons",
            1,
        );
        std::fs::write(held_dir.join("cover.jpg"), b"shared cover").expect("cover");
        std::fs::write(held_dir.join("rip.cue"), b"shared cue").expect("cue");

        rig.pass_after_quiet().await;

        let entry = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list")
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
            .expect("untagged split part waits");

        let matched = rig
            .acquire
            .held
            .match_album(&admin(), entry.id, GROUP, None, "u-admin")
            .await
            .expect("held match on split part");
        assert_eq!(matched.imported, 1);

        rig.pass().await;

        assert!(!held_dir.join("b.flac").exists());
        assert!(
            held_dir.join("cover.jpg").is_file(),
            "held match on split folder must keep cover.jpg"
        );
        assert!(
            held_dir.join("rip.cue").is_file(),
            "held match on split folder must keep rip.cue"
        );
        assert!(
            !rig.music.join("Portishead/Dummy/cover.jpg").exists(),
            "shared cover must not be copied to matched album"
        );

        // Now drop a second split folder holding `Dummy` (target occupied ->
        // held paired) plus another album and a cover, remove the blocker, and
        // run Held Import (`recheck_exec.rs`).
        drop(rig);
        let rig2 = Rig::new().await;
        let occupied = rig2.music.join("Portishead/Dummy/0101 Mysterons.flac");
        std::fs::create_dir_all(occupied.parent().expect("album dir")).expect("create album dir");
        std::fs::write(&occupied, b"placeholder file blocking target").expect("occupy target");

        let split_imp = rig2.import.join("SplitImport");
        tagged(
            &split_imp.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        tagged(
            &split_imp.join("02 Other.flac"),
            "flac_full_02.flac",
            "Another Unmatched",
            "Roads",
            1,
        );
        std::fs::write(split_imp.join("cover.jpg"), b"shared cover 2").expect("cover 2");
        rig2.pass_after_quiet().await;

        let entry2 = rig2
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list 2")
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
            .expect("blocked track in split folder waits paired");
        std::fs::remove_file(&occupied).expect("clear occupied target");
        let acted = rig2
            .acquire
            .held
            .import(&admin(), entry2.id, None, "u-admin")
            .await
            .expect("held import on split folder");
        assert_eq!(acted.imported, 1);

        rig2.pass().await;

        assert!(
            split_imp.join("cover.jpg").is_file(),
            "held import on split folder must keep cover.jpg"
        );
        assert!(
            !rig2.music.join("Portishead/Dummy/cover.jpg").exists(),
            "held import on split folder must not copy shared cover.jpg"
        );
    }
}

/// Partial crash recovery (`settle_folder` with non-empty `already`) on a
/// split folder leaves shared `cover.jpg` and `rip.cue` untouched.
#[tokio::test]
async fn settle_folder_with_already_placed_keeps_split_folder_sidecars() {
    {
        let rig = Rig::new().await;
        let split_dir = rig.import.join("SplitPartialCrash");
        tagged(
            &split_dir.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        tagged(
            &split_dir.join("02 Sour Times.flac"),
            "flac_full_02.flac",
            "Dummy",
            "Sour Times",
            2,
        );
        tagged(
            &split_dir.join("03 Glory Box.flac"),
            "flac_full_01.flac",
            "Other Album",
            "Glory Box",
            3,
        );
        std::fs::write(split_dir.join("cover.jpg"), b"partial crash cover").expect("cover");
        std::fs::write(split_dir.join("rip.cue"), b"partial crash cue").expect("cue");

        let dir = rig.folder().to_string_lossy().into_owned();
        let part1 = serde_json::to_string(&[
            "SplitPartialCrash/01 Mysterons.flac",
            "SplitPartialCrash/02 Sour Times.flac",
        ])
        .expect("part1");
        let part2 = serde_json::to_string(&["SplitPartialCrash/03 Glory Box.flac"]).expect("part2");
        let item1 = rig
            .acquire
            .db
            .write("test.split_partial_crash_seed", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-split-partial', NULL, 'processing', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-partial', 'SplitPartialCrash', \
                     'processing', 2, ?1, 1)",
                    [part1],
                )?;
                let item1 = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-partial', 'SplitPartialCrash', \
                     'processing', 1, ?1, 1)",
                    [part2],
                )?;
                Ok(item1)
            })
            .await
            .expect("seed split partial crash");

        // Pre-crash publish placed only track 1 + cover.jpg + rip.cue; track 2
        // remains unplaced so `run_folder_item` routes through `settle_folder`
        // with non-empty `already`.
        let real_split = rig.folder().join("SplitPartialCrash");
        rig.port
            .import(ImportRequest {
                task_id: format!("drop-{item1}"),
                origin: ImportOrigin::Folder,
                staging: None,
                read_beneath: Some(vec![rig.folder()]),
                release: release(),
                join: None,
                files: vec![ImportFile {
                    path: real_split.join("01 Mysterons.flac"),
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                sidecars: vec![
                    SidecarSource {
                        path: real_split.join("cover.jpg"),
                        rel: "cover.jpg".to_owned(),
                    },
                    SidecarSource {
                        path: real_split.join("rip.cue"),
                        rel: "rip.cue".to_owned(),
                    },
                ],
                require_tag_write: false,
            })
            .await
            .expect("pre-crash partial publish");

        rig.pass().await;

        assert_eq!(rig.item_status(item1), "imported");
        assert!(!split_dir.join("01 Mysterons.flac").exists());
        assert!(!split_dir.join("02 Sour Times.flac").exists());
        assert!(!split_dir.join("03 Glory Box.flac").exists());
        assert!(
            split_dir.join("cover.jpg").is_file(),
            "settle_folder with non-empty already on split folder must keep cover.jpg"
        );
        assert!(
            split_dir.join("rip.cue").is_file(),
            "settle_folder with non-empty already on split folder must keep rip.cue"
        );
    }
}

/// Successful `retry_entry` on a tagged split part held for a library reason
/// imports audio without copying or deleting shared `cover.jpg` / `rip.cue`.
#[tokio::test]
async fn retry_entry_on_split_folder_keeps_shared_sidecars() {
    {
        let rig = Rig::new().await;
        let split_dir = rig.import.join("SplitRetry");
        let audio_path = split_dir.join("01 Glory Box.flac");
        tagged(
            &audio_path,
            "flac_full_01.flac",
            "Nothing Alike",
            "Glory Box",
            1,
        );
        std::fs::write(split_dir.join("cover.jpg"), b"retry cover").expect("cover");
        std::fs::write(split_dir.join("rip.cue"), b"retry cue").expect("cue");
        let meta = std::fs::metadata(&audio_path).expect("audio meta");
        let (file_size, file_modified_at) = droppedneedle_acquire::held::listed_identity(&meta);

        let dir = rig.folder().to_string_lossy().into_owned();
        rig.acquire
            .db
            .write("test.split_retry_seed", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-split-retry', NULL, 'completed', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at, reason_code) VALUES ('job-split-retry', \
                     'SplitRetry', 'needs_review', 1, '[]', 1, 'library_unavailable')",
                    [],
                )?;
                let item1 = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-retry', 'SplitRetry', \
                     'imported', 1, '[]', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, drop_item_id, \
                     state, created_at, retry_tries, retry_at) VALUES (NULL, 'import_folder', \
                     ?1, ?2, 'held', 1, 0, NULL)",
                    rusqlite::params![format!("upload:{item1}"), item1],
                )?;
                let entry_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, state, reason, file_size, file_modified_at, created_at) VALUES \
                     (?1, 'import', 'SplitRetry/01 Glory Box.flac', '01 Glory Box.flac', \
                     'import_folder', 'held', 'library_unavailable', ?2, ?3, 1)",
                    rusqlite::params![entry_id, file_size, file_modified_at],
                )?;
                Ok(())
            })
            .await
            .expect("seed split retry");

        rig.acquire.held.tend().await;
        rig.pass().await;

        let dest = rig.music.join("Portishead/Nothing Alike (1997)");
        assert!(
            dest.join("0101 Glory Box.flac").is_file(),
            "retry_entry must import the held tagged split part"
        );
        assert!(!audio_path.exists(), "imported audio leaves import folder");
        assert!(
            split_dir.join("cover.jpg").is_file(),
            "retry_entry on split folder must keep cover.jpg"
        );
        assert!(
            split_dir.join("rip.cue").is_file(),
            "retry_entry on split folder must keep rip.cue"
        );
        assert!(
            !dest.join("cover.jpg").exists(),
            "retry_entry on split folder must not copy cover.jpg into library"
        );
        assert!(
            !dest.join("rip.cue").exists(),
            "retry_entry on split folder must not copy rip.cue into library"
        );
    }
}

/// Cut-off held recovery (`tend.rs::finish_cut_off`) on a split folder
/// resolves committed audio while leaving shared `cover.jpg` / `rip.cue` untouched.
#[tokio::test]
async fn finish_cut_off_on_split_folder_keeps_shared_sidecars() {
    {
        let rig = Rig::new().await;
        let split_dir = rig.import.join("SplitCutOff");
        let audio_path = split_dir.join("01 Mysterons.flac");
        tagged(&audio_path, "flac_full_01.flac", "Dummy", "Mysterons", 1);
        std::fs::write(split_dir.join("cover.jpg"), b"cutoff cover").expect("cover");
        std::fs::write(split_dir.join("rip.cue"), b"cutoff cue").expect("cue");

        let dir = rig.folder().to_string_lossy().into_owned();
        let rel = release();
        let track0 = rel.tracks[0].clone();
        let item1 = rig
            .acquire
            .db
            .write("test.split_cutoff_seed", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-split-cutoff', NULL, 'completed', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at, reason_code) VALUES ('job-split-cutoff', \
                     'SplitCutOff', 'needs_review', 1, '[]', 1, 'target_occupied')",
                    [],
                )?;
                let item1 = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-split-cutoff', 'SplitCutOff', \
                     'imported', 1, '[]', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
                     release_group_mbid, drop_item_id, state, created_at) VALUES (NULL, \
                     'import_folder', ?1, ?2, ?3, 'placing', 1)",
                    rusqlite::params![format!("upload:{item1}"), GROUP, item1],
                )?;
                let entry_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                     source, state, reason, release_mbid, release_track_mbid, recording_mbid, \
                     created_at) VALUES (?1, 'import', 'SplitCutOff/01 Mysterons.flac', \
                     '01 Mysterons.flac', 'import_folder', 'held', 'target_occupied', \
                     ?2, ?3, ?4, 1)",
                    rusqlite::params![entry_id, RELEASE, track0.id, track0.recording_id],
                )?;
                Ok(item1)
            })
            .await
            .expect("seed split cut-off");

        let real_split = rig.folder().join("SplitCutOff");
        rig.port
            .import(ImportRequest {
                task_id: format!("drop-{item1}"),
                origin: ImportOrigin::Folder,
                staging: None,
                read_beneath: Some(vec![rig.folder()]),
                release: rel,
                join: None,
                files: vec![ImportFile {
                    path: real_split.join("01 Mysterons.flac"),
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                sidecars: vec![
                    SidecarSource {
                        path: real_split.join("cover.jpg"),
                        rel: "cover.jpg".to_owned(),
                    },
                    SidecarSource {
                        path: real_split.join("rip.cue"),
                        rel: "rip.cue".to_owned(),
                    },
                ],
                require_tag_write: false,
            })
            .await
            .expect("pre-crash held publish");

        rig.acquire.held.recover().await;
        rig.acquire.held.tend().await;

        assert!(
            !audio_path.exists(),
            "finish_cut_off consumes committed audio"
        );
        assert!(
            split_dir.join("cover.jpg").is_file(),
            "finish_cut_off on split folder must keep cover.jpg"
        );
        assert!(
            split_dir.join("rip.cue").is_file(),
            "finish_cut_off on split folder must keep rip.cue"
        );
        let raw_paths: String = rig.acquire.db.db().one(
            "SELECT staging_paths FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item1],
        );
        let pending: Vec<String> = serde_json::from_str(&raw_paths).expect("json");
        assert!(
            !pending
                .iter()
                .any(|p| p.ends_with("cover.jpg") || p.ends_with("rip.cue")),
            "finish_cut_off must not queue shared sidecars for removal: {pending:?}"
        );
    }
}

/// Invalidating the pass-local `shared_folders` cache on `FolderRun::PassOver`
/// and `FolderRun::Busy` reloads `SHARED_FOLDERS_OF_JOB` so partial multi-turn
/// split commits visible after retry or pass-over still keep shared sidecars.
#[tokio::test]
async fn shared_folders_cache_invalidates_on_pass_over_and_busy() {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use droppedneedle_acquire::landing::ports::{
        ImportFailure, ImportReceipt, JournalReadError, LandingLibrary, LocalOnlyAlbum, OwnedCopy,
        OwnedTracks, VersionRow,
    };
    use droppedneedle_kernel::db::DbError;
    use droppedneedle_library::identify::sources::{HeardFiles, ReleaseHit, SourceError};
    use droppedneedle_providers::RequestPriority;
    use futures_util::future::BoxFuture;

    #[derive(Clone, Copy)]
    enum Mode {
        PassOver,
        BusyOnce,
    }

    struct SplitMidPassLanding {
        inner: Arc<LibraryLanding>,
        db: AcquireDb,
        trigger_staging: String,
        job_id: String,
        folder_name: String,
        sibling_path: String,
        mode: Mode,
        fired: AtomicBool,
    }

    impl LandingLibrary for SplitMidPassLanding {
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
            self.inner.chosen_edition(group)
        }
        fn owned<'a>(
            &'a self,
            group: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, OwnedTracks> {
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
            track: &'a str,
            recording: &'a str,
        ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
            self.inner
                .owned_copies(group, album, release, track, recording)
        }
        fn version_row<'a>(
            &'a self,
            track_id: &'a str,
            planned: &'a droppedneedle_acquire::downloads::PlannedAlbum,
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
        fn library_dirs(&self) -> Vec<PathBuf> {
            self.inner.library_dirs()
        }
        fn import(
            &self,
            request: ImportRequest,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.inner.import(request)
        }
        fn import_local(
            &self,
            request: ImportRequest,
            local: LocalOnlyAlbum,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.inner.import_local(request, local)
        }
        fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            self.inner.publish_settled(task_id)
        }
        fn placed_sources<'a>(
            &'a self,
            staging: &'a str,
        ) -> BoxFuture<'a, Result<Option<HashSet<String>>, JournalReadError>> {
            if staging == self.trigger_staging && !self.fired.swap(true, Ordering::SeqCst) {
                let db = self.db.clone();
                let job_id = self.job_id.clone();
                let folder_name = self.folder_name.clone();
                let sibling_path = self.sibling_path.clone();
                let mode = self.mode;
                return Box::pin(async move {
                    let paths = serde_json::to_string(&[sibling_path]).expect("sibling json");
                    db.write("test.inject_partial_split_sibling", move |tx| {
                        tx.execute(
                            "INSERT INTO drop_import_items (job_id, folder_name, status, \
                             files_total, staging_paths, updated_at) VALUES (?1, ?2, \
                             'processing', 1, ?3, 1)",
                            rusqlite::params![job_id, folder_name, paths],
                        )?;
                        Ok(())
                    })
                    .await
                    .expect("insert sibling row");
                    match mode {
                        Mode::PassOver => Ok(None),
                        Mode::BusyOnce => Err(JournalReadError::Busy("simulated busy".to_owned())),
                    }
                });
            }
            self.inner.placed_sources(staging)
        }
    }

    for (mode, label) in [(Mode::PassOver, "PassOver"), (Mode::BusyOnce, "Busy")] {
        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-admin", "Ada", "admin").await.expect("admin");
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
        let (library, _) = library_at(&platform);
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
        let import = ScratchDir::new(&format!("import-cache-{label}"));
        config
            .save_blocking(ImportFolder {
                path: import.to_string_lossy().into_owned(),
            })
            .expect("save import folder");

        let mixed = import.join("PartialSplit");
        tagged(
            &mixed.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        tagged(
            &mixed.join("02 Other.flac"),
            "flac_full_02.flac",
            "Other Local",
            "Roads",
            1,
        );
        std::fs::write(mixed.join("cover.jpg"), b"shared cover").expect("cover");

        let real_import = import.canonicalize().expect("real import");
        let staging_dir = real_import.to_string_lossy().into_owned();
        let item1 = db
            .write("test.seed_partial_split_item", move |tx| {
                tx.execute(
                    "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name, \
                     staging_dir, source) VALUES ('job-partial', NULL, 'processing', 1, \
                     'Import folder', ?1, 'import_folder')",
                    [staging_dir],
                )?;
                tx.execute(
                    "INSERT INTO drop_import_items (job_id, folder_name, status, files_total, \
                     staging_paths, updated_at) VALUES ('job-partial', 'PartialSplit', \
                     'processing', 1, '[\"PartialSplit/01 Mysterons.flac\"]', 1)",
                    [],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .expect("seed item1");

        let inner = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases::one(release()))),
        ));
        let wrapped = Arc::new(SplitMidPassLanding {
            inner,
            db: db.clone(),
            trigger_staging: format!("drop-{item1}"),
            job_id: "job-partial".to_owned(),
            folder_name: "PartialSplit".to_owned(),
            sibling_path: "PartialSplit/02 Other.flac".to_owned(),
            mode,
            fired: AtomicBool::new(false),
        });
        let auth = AuthRig::on(&platform);
        let acquire = crate::common::bundles::acquire_landing_at(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            wrapped,
        );

        droppedneedle_acquire::test_support::import_folder_pass_with_busy_gaps(
            &acquire.import_folder,
            &[Duration::ZERO],
        )
        .await
        .expect("pass finishes");

        assert!(
            mixed.join("cover.jpg").is_file(),
            "{label}: reloading shared_folders must keep shared cover.jpg in import folder"
        );
        assert!(
            !music.join("Portishead/Dummy/cover.jpg").exists(),
            "{label}: reloading shared_folders must not copy cover.jpg to matched album"
        );
        assert!(
            !music
                .join("Portishead/Other Local (1997)/cover.jpg")
                .exists(),
            "{label}: reloading shared_folders must not copy cover.jpg to sibling album"
        );
    }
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

/// A leftover is listed with the song its tags name. One whose file changed
/// since it was listed is not the file a person was shown: Discard refuses
/// it and leaves it, and the next pass takes the old row off the list and
/// looks at the file again.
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
    let file = &first.files[0];
    assert_eq!(
        (
            file.evidence_title.as_deref(),
            file.evidence_artist.as_deref()
        ),
        (Some("Glory Box"), Some("Portishead")),
        "the list says which song it is"
    );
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

    let original_bytes = std::fs::read(&odd).expect("leftover");
    let answer = play().await.expect("the file is opened once");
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

    // The response opened before the swap keeps streaming the original inode
    // (never the swapped target's bytes).
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .expect("already-opened fd streams original bytes");
    assert_eq!(
        body, original_bytes,
        "in-flight stream never reads symlink target"
    );

    // A new play request after the swap fails immediately with 404 NotFound.
    {
        use axum::response::IntoResponse as _;
        let err = play()
            .await
            .expect_err("post-swap audio_handler must refuse the symlinked folder immediately");
        assert_eq!(
            err.into_response().status(),
            StatusCode::NOT_FOUND,
            "post-swap audio_handler must return 404 NotFound"
        );
    }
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

/// Settling an import-folder entry preserves pending `staging_paths` removals,
/// child-album disc subfolders keep their own sidecars, global library faults
/// wait with zero leftovers, and passed-over albums report `Retrying` instead
/// of `Watching`.
#[tokio::test]
async fn settle_preserves_pending_removals_and_global_fault_waits() {
    use droppedneedle_acquire::import_folder::ImportFolders;
    use droppedneedle_acquire::import_folder::walk;
    use droppedneedle_acquire::landing::ports::{
        ImportFailure, ImportReceipt, ImportRequest, JournalReadError, LandingLibrary,
        LocalOnlyAlbum, OwnedCopy, OwnedTracks, VersionRow,
    };
    use droppedneedle_kernel::db::DbError;
    use droppedneedle_library::identify::sources::{HeardFiles, ReleaseHit, SourceError};
    use droppedneedle_providers::RequestPriority;
    use futures_util::future::BoxFuture;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    // 1. `walk::sidecars` excludes child-album disc subfolders while keeping
    //    pure sidecar folders (`Scans/booklet.jpg`).
    {
        let scratch = ScratchDir::new("walk-sidecars-child-disc");
        let root: &Path = &scratch;
        std::fs::create_dir_all(root.join("Parent/MultiDisc/CD1")).expect("multidisc");
        std::fs::create_dir_all(root.join("Parent/Scans")).expect("scans");
        std::fs::write(root.join("Parent/loose.flac"), b"audio").expect("loose");
        std::fs::write(root.join("Parent/parent_cover.jpg"), b"parent").expect("parent cover");
        std::fs::write(root.join("Parent/Scans/booklet.jpg"), b"booklet").expect("booklet");
        std::fs::write(root.join("Parent/MultiDisc/cover.jpg"), b"child cover")
            .expect("child cover");
        std::fs::write(root.join("Parent/MultiDisc/CD1/01.flac"), b"child audio")
            .expect("child audio");
        std::fs::write(root.join("Parent/MultiDisc/CD1/rip.log"), b"child log").expect("child log");

        let sidecars = walk::sidecars(root, "Parent");
        let rels: Vec<&str> = sidecars.iter().map(|(_, rel)| rel.as_str()).collect();
        assert_eq!(
            rels,
            vec!["Scans/booklet.jpg", "parent_cover.jpg"],
            "child multi-disc album sidecars must not be stolen by parent loose tracks: {rels:?}"
        );
    }

    // 2. `SETTLE_ITEM` must not wipe pending `staging_paths` when a leftover
    //    entry resolves before `remove_imported` finishes.
    {
        let rig = Rig::new().await;
        let _odd = leftover(&rig.import);
        rig.pass_after_quiet().await;
        let entry = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list")
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
            .expect("leftover listed");
        let item_id = entry.drop_item_id.expect("drop item id");
        rig.acquire
            .db
            .write("test.seed_pending_removal", move |tx| {
                tx.execute(
                    "UPDATE drop_import_items SET staging_paths = '[\"Odds/already_in.flac\"]' \
                     WHERE id = ?1",
                    [item_id],
                )?;
                Ok(())
            })
            .await
            .expect("seed pending removal");

        rig.acquire
            .held
            .discard(&admin(), entry.id, None)
            .await
            .expect("discard resolves entry");

        let staging_paths: String = rig.acquire.db.db().one(
            "SELECT staging_paths FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item_id],
        );
        assert_eq!(
            staging_paths, "[\"Odds/already_in.flac\"]",
            "SETTLE_ITEM must preserve pending import-folder removals"
        );
    }

    // 3. Global `LocalFault` (disk full) returns Err(TickError) with 0 leftovers,
    //    `Busy` retries 3x briefly and returns Ok(()) with `Retrying`, and
    //    `PassOver` reports `Retrying` instead of `Watching`.
    enum ImportFault {
        None,
        DiskFull,
        Busy,
    }
    struct FaultyLibrary {
        inner: Arc<LibraryLanding>,
        import_fault: ImportFault,
        unsettled_placed: bool,
        import_calls: AtomicUsize,
    }
    impl LandingLibrary for FaultyLibrary {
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
            self.inner.chosen_edition(group)
        }
        fn owned<'a>(
            &'a self,
            group: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, OwnedTracks> {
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
            track: &'a str,
            recording: &'a str,
        ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
            self.inner
                .owned_copies(group, album, release, track, recording)
        }
        fn version_row<'a>(
            &'a self,
            track_id: &'a str,
            planned: &'a droppedneedle_acquire::downloads::PlannedAlbum,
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
        fn library_dirs(&self) -> Vec<PathBuf> {
            self.inner.library_dirs()
        }
        fn import(
            &self,
            request: ImportRequest,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.import_calls.fetch_add(1, Ordering::SeqCst);
            match self.import_fault {
                ImportFault::DiskFull => Box::pin(async {
                    Err(ImportFailure::LocalFault(
                        "no space left on device".to_owned(),
                    ))
                }),
                ImportFault::Busy => {
                    Box::pin(async { Err(ImportFailure::Busy("database is locked".to_owned())) })
                }
                ImportFault::None => self.inner.import(request),
            }
        }
        fn import_local(
            &self,
            request: ImportRequest,
            local: LocalOnlyAlbum,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.import_calls.fetch_add(1, Ordering::SeqCst);
            match self.import_fault {
                ImportFault::DiskFull => Box::pin(async {
                    Err(ImportFailure::LocalFault(
                        "no space left on device".to_owned(),
                    ))
                }),
                ImportFault::Busy => {
                    Box::pin(async { Err(ImportFailure::Busy("database is locked".to_owned())) })
                }
                ImportFault::None => self.inner.import_local(request, local),
            }
        }
        fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            self.inner.publish_settled(task_id)
        }
        fn placed_sources<'a>(
            &'a self,
            staging: &'a str,
        ) -> BoxFuture<'a, Result<Option<HashSet<String>>, JournalReadError>> {
            if self.unsettled_placed {
                Box::pin(async { Ok(None) })
            } else {
                self.inner.placed_sources(staging)
            }
        }
    }

    // 3a. Global LocalFault waits with 0 leftovers.
    {
        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-admin", "Ada", "admin").await.expect("admin");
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
        let (library, _) = library_at(&platform);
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
        let inner = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases::one(release()))),
        ));
        let faulty = Arc::new(FaultyLibrary {
            inner,
            import_fault: ImportFault::DiskFull,
            unsettled_placed: false,
            import_calls: AtomicUsize::new(0),
        });
        let acquire = crate::common::bundles::acquire_landing_at(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            faulty,
        );
        let import = ScratchDir::new("import-folder-disk-full");
        config
            .save_blocking(ImportFolder {
                path: import.to_string_lossy().into_owned(),
            })
            .expect("save import folder");
        tagged(
            &import.join("Portishead - Dummy/01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        let _ = acquire.import_folder.pass().await;
        clock.advance(QUIET);
        let outcome = acquire.import_folder.pass().await;
        assert!(
            outcome.is_err(),
            "global disk-full LocalFault must end the pass as an error to back off"
        );
        let status = acquire.import_folder.status().await;
        assert_eq!(status.state, ImportFolderState::Retrying);
        assert_eq!(status.waiting, 1, "album stays queued");
        let leftovers = acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert!(
            leftovers.is_empty(),
            "global disk-full fault must create zero held leftovers: {leftovers:?}"
        );
    }

    // 3b. PassOver sets Retrying instead of Watching while waiting > 0.
    {
        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-admin", "Ada", "admin").await.expect("admin");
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
        let (library, _) = library_at(&platform);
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
        let inner = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases::one(release()))),
        ));
        let unsettled = Arc::new(FaultyLibrary {
            inner,
            import_fault: ImportFault::None,
            unsettled_placed: true,
            import_calls: AtomicUsize::new(0),
        });
        let acquire = crate::common::bundles::acquire_landing_at(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            unsettled,
        );
        let import = ScratchDir::new("import-folder-passover");
        config
            .save_blocking(ImportFolder {
                path: import.to_string_lossy().into_owned(),
            })
            .expect("save import folder");
        tagged(
            &import.join("Portishead - Dummy/01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        let _ = acquire.import_folder.pass().await;
        clock.advance(QUIET);
        let outcome = acquire.import_folder.pass().await;
        assert!(outcome.is_ok(), "PassOver ends pass cleanly: {outcome:?}");
        let status = acquire.import_folder.status().await;
        assert_eq!(status.waiting, 1, "passed-over album still waits");
        assert_eq!(
            status.state,
            ImportFolderState::Retrying,
            "passed-over album must report Retrying, not Watching"
        );
    }

    // 3c. Transient DB busy retries 3x briefly inside one pass (4 total tries)
    //     then returns Ok(()) with `Retrying` instead of 30-min outage backoff.
    {
        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-admin", "Ada", "admin").await.expect("admin");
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
        let (library, _) = library_at(&platform);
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
        let inner = Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases::one(release()))),
        ));
        let busy_lib = Arc::new(FaultyLibrary {
            inner,
            import_fault: ImportFault::Busy,
            unsettled_placed: false,
            import_calls: AtomicUsize::new(0),
        });
        let acquire = crate::common::bundles::acquire_landing_at(
            &auth.platform,
            auth.deps.clone(),
            &library,
            &crate::common::bundles::collections_at(&auth.platform).stores,
            busy_lib.clone(),
        );
        let site = Arc::new(droppedneedle_acquire::import_folder::site::ImportSite::new(
            config.live(),
            busy_lib.clone(),
            Arc::new(|| Some(Vec::new())),
            config.live(),
            Vec::new(),
        ));
        let folders = ImportFolders::new(site, acquire.drops.clone(), busy_lib.clone());
        let import = ScratchDir::new("import-folder-db-busy");
        config
            .save_blocking(ImportFolder {
                path: import.to_string_lossy().into_owned(),
            })
            .expect("save import folder");
        tagged(
            &import.join("Portishead - Dummy/01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        let _ = droppedneedle_acquire::test_support::import_folder_pass_with_busy_gaps(
            &folders,
            &[Duration::ZERO; 3],
        )
        .await;
        clock.advance(QUIET);
        let outcome = droppedneedle_acquire::test_support::import_folder_pass_with_busy_gaps(
            &folders,
            &[Duration::ZERO; 3],
        )
        .await;
        assert!(
            outcome.is_ok(),
            "transient DB busy must return Ok(()) after bounded retries instead of Err backoff: {outcome:?}"
        );
        assert_eq!(
            busy_lib.import_calls.load(Ordering::SeqCst),
            4,
            "initial try + 3 short bounded retries"
        );
        let status = folders.status().await;
        assert_eq!(status.state, ImportFolderState::Retrying);
        assert_eq!(status.waiting, 1);
    }

    // 4. Held-list Import of an import-folder leftover carries sidecars and
    //    preserves prior pending removals (append-not-overwrite).
    {
        let rig = Rig::new().await;
        let album = rig.import.join("Portishead - Dummy");
        tagged(
            &album.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "Dummy",
            "Mysterons",
            1,
        );
        std::fs::write(album.join("cover.jpg"), b"held-import-cover").expect("cover");
        // Occupy the destination so the first automatic pass holds the file paired.
        let taken = rig.music.join("Portishead/Dummy/0101 Mysterons.flac");
        std::fs::create_dir_all(taken.parent().expect("parent")).expect("dir");
        std::fs::write(&taken, b"stray occupant").expect("occupant");
        rig.pass_after_quiet().await;

        let entry = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list")
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
            .expect("paired leftover listed");
        let item_id = entry.drop_item_id.expect("drop item");
        // Seed an earlier pending removal to prove held.import appends rather than clobbers.
        rig.acquire
            .db
            .write("test.seed_prior_removal", move |tx| {
                tx.execute(
                    "UPDATE drop_import_items \
                     SET staging_paths = '[\"Portishead - Dummy/prior_track.flac\"]' \
                     WHERE id = ?1",
                    [item_id],
                )?;
                Ok(())
            })
            .await
            .expect("seed prior removal");

        // Free the destination and import from the held list.
        std::fs::remove_file(&taken).expect("free dest");
        let acted = rig
            .acquire
            .held
            .import(&admin(), entry.id, None, "u-admin")
            .await
            .expect("held import succeeds");
        assert_eq!(acted.imported, 1, "{acted:?}");
        assert_eq!(
            std::fs::read(rig.music.join("Portishead/Dummy/cover.jpg"))
                .expect("held-list import carries cover.jpg sidecar"),
            b"held-import-cover"
        );
        assert!(
            !album.join("01 Mysterons.flac").exists(),
            "imported audio leaves import folder"
        );
        assert!(
            !album.join("cover.jpg").exists(),
            "imported cover leaves import folder"
        );
        let remaining: String = rig.acquire.db.db().one(
            "SELECT staging_paths FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item_id],
        );
        assert_eq!(
            remaining, "[\"Portishead - Dummy/prior_track.flac\"]",
            "held.import append + surgical prune_removals must preserve prior pending removals"
        );
    }

    // 5. Claimed import-folder Match through `drop_import.record` merges
    //    newly imported removals with prior pending `staging_paths` instead
    //    of overwriting them, and the next pass prunes only confirmed removals.
    {
        use droppedneedle_library::identify::sources::{
            Edition, EditionPage, EditionQuery, ReleaseHit, ReleaseSource, SourceError,
        };
        struct MatchableRelease(Release);
        impl ReleaseSource for MatchableRelease {
            fn search<'a>(
                &'a self,
                _title: &'a str,
                _artist: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn release<'a>(
                &'a self,
                mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, SourceError>>
            {
                let found = self.0.answers_to(mbid).then(|| self.0.clone());
                Box::pin(async move { Ok(found) })
            }
            fn canonical_recording<'a>(
                &'a self,
                _mbid: &'a str,
            ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, SourceError>>
            {
                Box::pin(async { Ok(None) })
            }
            fn search_editions<'a>(
                &'a self,
                query: &'a EditionQuery,
            ) -> futures_util::future::BoxFuture<'a, Result<EditionPage, SourceError>> {
                let matches = query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| group.eq_ignore_ascii_case(&self.0.release_group_id));
                let items = if matches {
                    vec![Edition {
                        release_mbid: self.0.id.clone(),
                        release_group_mbid: self.0.release_group_id.clone(),
                        title: self.0.title.clone(),
                        disc_count: 1,
                        track_count: self.0.tracks.len() as u32,
                        score: 100,
                        ..Edition::default()
                    }]
                } else {
                    Vec::new()
                };
                let total = items.len() as u64;
                Box::pin(async move {
                    Ok(EditionPage {
                        items,
                        total,
                        offset: u64::from(query.offset),
                    })
                })
            }
        }
        let rig = Rig::with_sources(Arc::new(MatchableRelease(release()))).await;
        let odd_dir = rig.import.join("Mystery Folder");
        tagged(
            &odd_dir.join("01 Mysterons.flac"),
            "flac_full_01.flac",
            "",
            "Mysterons",
            1,
        );
        // Empty album tags so local-only holds both for review.
        tagged(
            &odd_dir.join("02 Sour Times.flac"),
            "flac_full_02.flac",
            "",
            "Sour Times",
            2,
        );
        rig.pass_after_quiet().await;

        let entry = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list")
            .into_iter()
            .find(|entry| entry.origin == EntryOrigin::ImportFolder)
            .expect("unmatched leftover listed");
        let item_id = entry.drop_item_id.expect("drop item");
        // Seed a prior pending removal on disk with bytes matching a library
        // publish so we verify it survives `drop_import.record` and gets
        // removed on the next `remove_imported` pass rather than orphaned.
        std::fs::copy(
            odd_dir.join("01 Mysterons.flac"),
            odd_dir.join("prior_before_match.flac"),
        )
        .expect("prior pending file");
        rig.acquire
            .db
            .write("test.seed_prior_match_removal", move |tx| {
                tx.execute(
                    "UPDATE drop_import_items \
                     SET staging_paths = '[\"Mystery Folder/prior_before_match.flac\"]' \
                     WHERE id = ?1",
                    [item_id],
                )?;
                Ok(())
            })
            .await
            .expect("seed prior removal before match");

        let matched = rig
            .acquire
            .held
            .match_album(&admin(), entry.id, GROUP, None, "u-admin")
            .await
            .expect("claimed import-folder match succeeds");
        assert!(matched.imported >= 1, "match imports tracks: {matched:?}");

        let raw_after_match: String = rig.acquire.db.db().one(
            "SELECT staging_paths FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item_id],
        );
        let merged_paths: Vec<String> =
            serde_json::from_str(&raw_after_match).expect("valid staging_paths JSON");
        assert!(
            merged_paths
                .iter()
                .any(|p| p == "Mystery Folder/prior_before_match.flac"),
            "drop_import.record must preserve prior pending removals: {merged_paths:?}"
        );
        assert!(
            merged_paths
                .iter()
                .any(|p| p == "Mystery Folder/01 Mysterons.flac"),
            "drop_import.record must append newly matched import removals: {merged_paths:?}"
        );

        // Next import-folder pass removes both the newly matched track and the
        // preserved prior removal, then prunes all confirmed paths.
        rig.pass().await;
        assert!(
            !odd_dir.join("01 Mysterons.flac").exists(),
            "matched track removed from import folder once verified in library"
        );
        assert!(
            !odd_dir.join("prior_before_match.flac").exists(),
            "preserved prior removal is actually cleaned up on the next pass"
        );
        let raw_after_prune: String = rig.acquire.db.db().one(
            "SELECT staging_paths FROM drop_import_items WHERE id = ?1",
            rusqlite::params![item_id],
        );
        let after_prune: Vec<String> =
            serde_json::from_str(&raw_after_prune).expect("valid pruned JSON");
        assert!(
            after_prune.is_empty(),
            "all confirmed removals must be pruned: {after_prune:?}"
        );
    }
}

// -----------------------------------------------------------------------
// Loose import-folder songs proven by AcoustID and tags (PR #1208)
// -----------------------------------------------------------------------

mod loose_songs {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use droppedneedle_acquire::db::AcquireDb;
    use droppedneedle_acquire::edition::ChosenEdition;
    use droppedneedle_acquire::held::store::{
        EntryOrigin, EntryState, GroupKey, HeldRows, NewEntry, NewFile,
    };
    use droppedneedle_acquire::import_folder::ImportFolderState;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_acquire::landing::ports::{
        ImportFailure, ImportReceipt, ImportRequest, JournalReadError, LandingLibrary,
        LocalOnlyAlbum, OwnedAlbumHit, OwnedCopy, OwnedTracks, VersionRow,
    };
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::target::lookup::{
        AlbumLookup, AlbumRelease, CreditedName, LookupError, RecordingLookupFull,
        RecordingReleaseCandidate, ReleaseCandidate,
    };
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::db::DbError;
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_kernel::runtime_config::sections::ImportFolder;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_library::identify::sources::{
        AcoustIdKeyState, AcoustIdUnavailable, HeardFiles, HeardFilesDetailed, HeardFilesFull,
        ReleaseHit, ReleaseSource, SourceError, StopCheck,
    };
    use droppedneedle_library::loudness::{LoudnessError, MeasuredTrackSummary};
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::acoustid::{AcoustIdEvidence, BatchMatch, BatchMatchedRecording};
    use futures_util::future::BoxFuture;
    use sha2::{Digest as _, Sha256};

    use super::{QUIET, admin, tagged_full};
    use crate::common::ScratchDir;
    use crate::common::auth::AuthRig;
    use crate::common::library::{LookupOnlyReleases, every_priority, library_at};
    use crate::common::probe::Probe as _;

    const ARTIST_ID: &str = "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11";
    const RG_DUMMY: &str = "11111111-1111-4111-8111-111111111101";
    const REL_DUMMY: &str = "11111111-1111-4111-8111-111111111102";
    const REC_MYSTERONS: &str = "11111111-1111-4111-8111-111111111201";
    const REC_SOUR_TIMES: &str = "11111111-1111-4111-8111-111111111202";
    const RG_THIRD: &str = "22222222-2222-4222-8222-222222222101";
    const REL_THIRD: &str = "22222222-2222-4222-8222-222222222102";
    const REC_SILENCE: &str = "22222222-2222-4222-8222-222222222201";
    const RG_COMP: &str = "33333333-3333-4333-8333-333333333101";
    const REL_COMP: &str = "33333333-3333-4333-8333-333333333102";
    const REC_COMP_ONLY: &str = "33333333-3333-4333-8333-333333333201";
    const REC_NO_LEN: &str = "44444444-4444-4444-8444-444444444201";
    const RG_NO_LEN: &str = "44444444-4444-4444-8444-444444444101";
    const REL_NO_LEN: &str = "44444444-4444-4444-8444-444444444102";
    const REC_TIE: &str = "55555555-5555-4555-8555-555555555201";
    const RG_TIE_A: &str = "55555555-5555-4555-8555-555555555101";
    const REL_TIE_A: &str = "55555555-5555-4555-8555-555555555102";
    const RG_TIE_B: &str = "55555555-5555-4555-8555-555555555103";
    const REL_TIE_B: &str = "55555555-5555-4555-8555-555555555104";

    fn credited(name: &str) -> Vec<CreditedName> {
        vec![CreditedName {
            artist_id: ARTIST_ID.to_owned(),
            name: name.to_owned(),
            join: String::new(),
        }]
    }

    fn make_release(
        id: &str,
        group: &str,
        artist: &str,
        title: &str,
        secondary_types: &[&str],
        tracks: &[(&str, &str, Option<u64>)],
    ) -> Release {
        Release {
            id: id.to_owned(),
            release_group_id: group.to_owned(),
            title: title.to_owned(),
            artists: vec![CreditedArtist {
                id: ARTIST_ID.to_owned(),
                name: artist.to_owned(),
                sort_name: Some(artist.to_owned()),
                join: String::new(),
                disambiguation: None,
            }],
            status: Some("Official".to_owned()),
            secondary_types: secondary_types.iter().map(|s| (*s).to_owned()).collect(),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: tracks.len() as u32,
            }],
            tracks: tracks
                .iter()
                .enumerate()
                .map(|(idx, (rec_id, track_title, length_ms))| ReleaseTrack {
                    id: format!("{id}-t{}", idx + 1),
                    recording_id: (*rec_id).to_owned(),
                    title: (*track_title).to_owned(),
                    artists: Vec::new(),
                    disc: 1,
                    position: (idx + 1) as u32,
                    absolute_position: (idx + 1) as u32,
                    length_ms: *length_ms,
                    isrcs: Vec::new(),
                    genres: Vec::new(),
                })
                .collect(),
            ..Release::default()
        }
    }

    fn batch_match_for(
        rec_id: &str,
        title: &str,
        artist: &str,
        duration: Option<f64>,
        release_ids: &[&str],
    ) -> BatchMatch {
        BatchMatch {
            recording_ids: vec![rec_id.to_owned()],
            release_ids: release_ids.iter().map(|s| (*s).to_owned()).collect(),
            top_evidence: Some(AcoustIdEvidence {
                recording_id: rec_id.to_owned(),
                title: Some(title.to_owned()),
                artist: Some(artist.to_owned()),
                score: 0.94,
            }),
            recordings: vec![BatchMatchedRecording {
                id: rec_id.to_owned(),
                score: 0.94,
                title: Some(title.to_owned()),
                artists: vec![artist.to_owned()],
                duration,
                release_ids: release_ids.iter().map(|s| (*s).to_owned()).collect(),
            }],
        }
    }

    /// Scripted `AlbumLookup` tracking `recording_releases_full` call count.
    struct ScriptedAlbums {
        recordings: Mutex<HashMap<String, RecordingLookupFull>>,
        calls: AtomicUsize,
        fail_next: AtomicBool,
        flip_scanning_on_call: Mutex<Option<Arc<AtomicBool>>>,
        cancel_on_call: Mutex<Option<CancellationToken>>,
    }

    impl ScriptedAlbums {
        fn new() -> Self {
            Self {
                recordings: Mutex::new(HashMap::new()),
                calls: AtomicUsize::new(0),
                fail_next: AtomicBool::new(false),
                flip_scanning_on_call: Mutex::new(None),
                cancel_on_call: Mutex::new(None),
            }
        }

        fn put(&self, rec: RecordingLookupFull) {
            self.recordings
                .lock()
                .expect("lock")
                .insert(rec.id.to_ascii_lowercase(), rec);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl AlbumLookup for ScriptedAlbums {
        fn recording_releases<'a>(
            &'a self,
            _recording_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Vec<ReleaseCandidate>>, LookupError>> {
            Box::pin(async { Ok(None) })
        }

        fn recording_releases_full<'a>(
            &'a self,
            recording_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<RecordingLookupFull>, LookupError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Box::pin(async { Err(LookupError("scripted MB outage".to_owned())) });
            }
            if let Some(flag) = self.flip_scanning_on_call.lock().expect("lock").as_ref() {
                flag.store(true, Ordering::SeqCst);
            }
            if let Some(tok) = self.cancel_on_call.lock().expect("lock").as_ref() {
                tok.cancel();
            }
            let found = self
                .recordings
                .lock()
                .expect("lock")
                .get(&recording_mbid.to_ascii_lowercase())
                .cloned();
            Box::pin(async move { Ok(found) })
        }

        fn release<'a>(
            &'a self,
            _release_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<AlbumRelease>, LookupError>> {
            Box::pin(async { Ok(None) })
        }

        fn first_release_date<'a>(
            &'a self,
            _release_group_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, LookupError>> {
            Box::pin(async { Ok(None) })
        }
    }

    /// Delegating wrapper around the real `LibraryLanding` that scripts
    /// AcoustID responses/state, optional scan/cancel hooks, and
    /// `placed_sources` recovery state while counting exact calls.
    struct ScriptedLooseLanding {
        inner: Arc<LibraryLanding>,
        key_state: Mutex<AcoustIdKeyState>,
        acoustid_by_name: Mutex<HashMap<String, BatchMatch>>,
        acoustid_outage: AtomicBool,
        scanning: Arc<AtomicBool>,
        flip_scanning_on_fp: AtomicBool,
        mid_fp_flip_scanning_after_one: AtomicBool,
        fp_files_processed: AtomicUsize,
        cancel_on_fp: Mutex<Option<CancellationToken>>,
        flip_scanning_on_last_release: AtomicBool,
        cancel_on_last_release: Mutex<Option<CancellationToken>>,
        release_trigger_at: AtomicUsize,
        pass_over_staging: Mutex<HashSet<String>>,
        fp_full_calls: AtomicUsize,
        fp_legacy_calls: AtomicUsize,
        release_calls: AtomicUsize,
    }

    impl ScriptedLooseLanding {
        fn new(inner: Arc<LibraryLanding>) -> Self {
            Self {
                inner,
                key_state: Mutex::new(AcoustIdKeyState::Ready),
                acoustid_by_name: Mutex::new(HashMap::new()),
                acoustid_outage: AtomicBool::new(false),
                scanning: Arc::new(AtomicBool::new(false)),
                flip_scanning_on_fp: AtomicBool::new(false),
                mid_fp_flip_scanning_after_one: AtomicBool::new(false),
                fp_files_processed: AtomicUsize::new(0),
                cancel_on_fp: Mutex::new(None),
                flip_scanning_on_last_release: AtomicBool::new(false),
                cancel_on_last_release: Mutex::new(None),
                release_trigger_at: AtomicUsize::new(0),
                pass_over_staging: Mutex::new(HashSet::new()),
                fp_full_calls: AtomicUsize::new(0),
                fp_legacy_calls: AtomicUsize::new(0),
                release_calls: AtomicUsize::new(0),
            }
        }

        fn set_key_state(&self, state: AcoustIdKeyState) {
            *self.key_state.lock().expect("lock") = state;
        }

        fn map_file(&self, filename: &str, matched: BatchMatch) {
            self.acoustid_by_name
                .lock()
                .expect("lock")
                .insert(filename.to_owned(), matched);
        }
    }

    impl LandingLibrary for ScriptedLooseLanding {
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
            let count = self.release_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let trigger_at = self.release_trigger_at.load(Ordering::SeqCst);
            if trigger_at > 0 && count == trigger_at {
                if self.flip_scanning_on_last_release.load(Ordering::SeqCst) {
                    self.scanning.store(true, Ordering::SeqCst);
                }
                if let Some(tok) = self.cancel_on_last_release.lock().expect("lock").as_ref() {
                    tok.cancel();
                }
            }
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
            release_group_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
            self.inner.chosen_edition(release_group_mbid)
        }

        fn chosen_edition_with_basis<'a>(
            &'a self,
            release_group_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<ChosenEdition>, DbError>> {
            self.inner.chosen_edition_with_basis(release_group_mbid)
        }

        fn owned<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, OwnedTracks> {
            self.inner.owned(release_group_mbid, album)
        }

        fn held_tier<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, Option<String>> {
            self.inner.held_tier(release_group_mbid, album)
        }

        fn has_corrupt_owned<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
        ) -> BoxFuture<'a, bool> {
            self.inner.has_corrupt_owned(release_group_mbid, album)
        }

        fn owned_copies<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
            release_mbid: &'a str,
            release_track_mbid: &'a str,
            recording_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
            self.inner.owned_copies(
                release_group_mbid,
                album,
                release_mbid,
                release_track_mbid,
                recording_mbid,
            )
        }

        fn version_row<'a>(
            &'a self,
            track_id: &'a str,
            planned: &'a droppedneedle_acquire::downloads::plan::PlannedAlbum,
            release: &'a Release,
        ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>> {
            self.inner.version_row(track_id, planned, release)
        }

        fn fingerprints(
            &self,
            files: Vec<(String, PathBuf)>,
            priority: RequestPriority,
        ) -> BoxFuture<'_, HeardFiles> {
            self.fp_legacy_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.fingerprints(files, priority)
        }

        fn fingerprints_detailed(
            &self,
            files: Vec<(String, PathBuf)>,
            priority: RequestPriority,
        ) -> BoxFuture<'_, HeardFilesDetailed> {
            self.fp_legacy_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.fingerprints_detailed(files, priority)
        }

        fn group_releases<'a>(
            &'a self,
            release_group_mbid: &'a str,
            priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            self.inner.group_releases(release_group_mbid, priority)
        }

        fn fingerprint_releases(
            &self,
            files: Vec<(String, PathBuf)>,
            priority: RequestPriority,
        ) -> BoxFuture<'_, HeardFiles> {
            self.inner.fingerprint_releases(files, priority)
        }

        fn acoustid_configured(&self) -> bool {
            self.acoustid_key_state() == AcoustIdKeyState::Ready
        }

        fn acoustid_key_state(&self) -> AcoustIdKeyState {
            *self.key_state.lock().expect("lock")
        }

        fn fingerprints_full(
            &self,
            files: Vec<(String, PathBuf)>,
            _priority: RequestPriority,
            cancel: CancellationToken,
            stop: StopCheck,
        ) -> BoxFuture<'_, HeardFilesFull> {
            self.fp_full_calls.fetch_add(1, Ordering::SeqCst);
            if self.flip_scanning_on_fp.load(Ordering::SeqCst) {
                self.scanning.store(true, Ordering::SeqCst);
            }
            if let Some(tok) = self.cancel_on_fp.lock().expect("lock").as_ref() {
                tok.cancel();
            }
            if self.acoustid_outage.load(Ordering::SeqCst) {
                return Box::pin(async { Err(AcoustIdUnavailable::Unreachable) });
            }
            let table = self.acoustid_by_name.lock().expect("lock").clone();
            let mid_flip = self.mid_fp_flip_scanning_after_one.load(Ordering::SeqCst);
            let mut out = HashMap::new();
            let mut stopped_early = false;
            for (idx, (key, path)) in files.into_iter().enumerate() {
                if cancel.is_cancelled() || stop.should_stop() {
                    stopped_early = true;
                    break;
                }
                self.fp_files_processed.fetch_add(1, Ordering::SeqCst);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if let Some(matched) = table.get(&name) {
                    out.insert(key, matched.clone());
                }
                if mid_flip && idx == 0 {
                    self.scanning.store(true, Ordering::SeqCst);
                }
            }
            if stopped_early || cancel.is_cancelled() || stop.should_stop() {
                return Box::pin(async { Ok(HashMap::new()) });
            }
            Box::pin(async move { Ok(out) })
        }

        fn owned_albums_for<'a>(
            &'a self,
            release_mbids: &'a [String],
            recording_mbids: &'a [String],
        ) -> BoxFuture<'a, Result<Vec<OwnedAlbumHit>, DbError>> {
            self.inner.owned_albums_for(release_mbids, recording_mbids)
        }

        fn stored_release<'a>(
            &'a self,
            release_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, DbError>> {
            self.inner.stored_release(release_mbid)
        }

        fn measure_owned_track<'a>(
            &'a self,
            track_id: &'a str,
            timeout: Duration,
        ) -> BoxFuture<'a, Result<Option<MeasuredTrackSummary>, LoudnessError>> {
            self.inner.measure_owned_track(track_id, timeout)
        }

        fn library_dirs(&self) -> Vec<PathBuf> {
            self.inner.library_dirs()
        }

        fn import_folder(&self) -> Option<PathBuf> {
            self.inner.import_folder()
        }

        fn library_off(&self) -> bool {
            self.inner.library_off()
        }

        fn import_writes_tags(&self) -> Option<bool> {
            self.inner.import_writes_tags()
        }

        fn scanning(&self) -> bool {
            self.scanning.load(Ordering::SeqCst) || self.inner.scanning()
        }

        fn import(
            &self,
            request: ImportRequest,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.inner.import(request)
        }

        fn import_local(
            &self,
            request: ImportRequest,
            local: LocalOnlyAlbum,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            self.inner.import_local(request, local)
        }

        fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            self.inner.publish_settled(task_id)
        }

        fn placed_sources<'a>(
            &'a self,
            staging: &'a str,
        ) -> BoxFuture<'a, Result<Option<HashSet<String>>, JournalReadError>> {
            if self
                .pass_over_staging
                .lock()
                .expect("lock")
                .contains(staging)
            {
                return Box::pin(async { Ok(None) });
            }
            self.inner.placed_sources(staging)
        }
    }

    struct LooseRig {
        acquire: droppedneedle_acquire::AcquireSetup,
        landing: Arc<ScriptedLooseLanding>,
        albums: Arc<ScriptedAlbums>,
        clock: Arc<ManualClock>,
        import: ScratchDir,
        _db: AcquireDb,
    }

    impl LooseRig {
        async fn new(releases: Vec<Release>) -> Self {
            let scratch = AcquireDb::scratch().expect("scratch db");
            let clock = Arc::new(ManualClock::at(1_800_000_000_000));
            let db = AcquireDb::new(scratch.db().clone(), clock.clone());
            db.add_user("u-admin", "Ada", "admin").await.expect("admin");
            let dir = scratch.path().parent().expect("scratch dir").to_path_buf();
            let config = Arc::new(
                ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[8u8; 32]).expect("key"))
                    .expect("config"),
            );
            let platform = crate::common::TestPlatform::on(db.db(), &dir)
                .clock(clock.clone())
                .settings(config.clone())
                .build()
                .await;
            let (library, _) = library_at(&platform);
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
            let sources: Arc<dyn ReleaseSource> = Arc::new(LookupOnlyReleases(releases));
            let real_port = Arc::new(LibraryLanding::new(&library, every_priority(sources)));
            let landing = Arc::new(ScriptedLooseLanding::new(real_port));
            let albums = Arc::new(ScriptedAlbums::new());
            let acquire = crate::common::bundles::acquire_landing_with_albums_at(
                &auth.platform,
                auth.deps.clone(),
                &library,
                &crate::common::bundles::collections_at(&auth.platform).stores,
                landing.clone(),
                albums.clone(),
            );
            let import = ScratchDir::new("loose-import-folder");
            config
                .save_blocking(ImportFolder {
                    path: import.to_string_lossy().into_owned(),
                })
                .expect("import folder saves");
            Self {
                acquire,
                landing,
                albums,
                clock,
                import,
                _db: scratch,
            }
        }

        async fn pass_after_quiet(&self) {
            let _ = self.acquire.import_folder.pass().await;
            self.clock.advance(QUIET);
            let _ = self.acquire.import_folder.pass().await;
        }

        async fn seed_release_snapshot(&self, release: &Release) {
            let payload = serde_json::to_string(release).expect("serialize release");
            let input_hash: String = Sha256::digest(b"matching-release-v2")
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let payload_sha: String = Sha256::digest(payload.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let entity_id = release.id.to_ascii_lowercase();
            let now = self.clock.now_ms();
            self.acquire
                .db
                .write("test.seed_snapshot", move |tx| {
                    tx.execute(
                        "INSERT OR IGNORE INTO library_management_metadata_snapshots \
                             (id, provider, entity_kind, entity_id, input_hash, \
                              canonical_payload_json, payload_sha256, fetched_at, expires_at) \
                             VALUES (?1, 'musicbrainz', 'release', ?2, ?3, ?4, ?5, ?6, ?7)",
                        rusqlite::params![
                            format!("snap-{entity_id}"),
                            entity_id,
                            input_hash,
                            payload,
                            payload_sha,
                            now,
                            now + 86_400_000,
                        ],
                    )?;
                    Ok(())
                })
                .await
                .expect("seed snapshot");
        }
    }

    fn dummy_release() -> Release {
        make_release(
            REL_DUMMY,
            RG_DUMMY,
            "Portishead",
            "Dummy",
            &[],
            &[
                (REC_MYSTERONS, "Mysterons", Some(300)),
                (REC_SOUR_TIMES, "Sour Times", Some(300)),
            ],
        )
    }

    fn third_release() -> Release {
        make_release(
            REL_THIRD,
            RG_THIRD,
            "Portishead",
            "Third",
            &[],
            &[(REC_SILENCE, "Silence", Some(300))],
        )
    }

    #[tokio::test]
    async fn loose_songs_proven_onto_owned_library_album_without_musicbrainz_calls() {
        let dummy = dummy_release();
        let third = third_release();
        let rig = LooseRig::new(vec![dummy.clone(), third.clone()]).await;

        // 1. Seed owned album `Dummy` containing track 1 (`Mysterons`) AND owned
        //    album `Third` containing track 1 (`Silence`), both with stored
        //    release snapshots in `library_management_metadata_snapshots`.
        let seed_dir = ScratchDir::new("loose-seed-owned");
        let seed_path = seed_dir.join("01 Mysterons.flac");
        tagged_full(
            &seed_path,
            "flac_full_01.flac",
            "Dummy",
            "Portishead",
            Some("Portishead"),
            false,
            "Mysterons",
            1,
        );
        rig.landing
            .import(ImportRequest {
                task_id: "seed-dummy".to_owned(),
                origin: droppedneedle_acquire::landing::ports::ImportOrigin::Drop,
                staging: None,
                read_beneath: None,
                release: dummy.clone(),
                files: vec![droppedneedle_acquire::landing::ports::ImportFile {
                    path: seed_path,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                join: None,
                actor: None,
                holders: Vec::new(),
                sidecars: Vec::new(),
                require_tag_write: false,
            })
            .await
            .expect("seed owned album dummy");
        rig.seed_release_snapshot(&dummy).await;

        let seed_third_path = seed_dir.join("01 Silence.flac");
        tagged_full(
            &seed_third_path,
            "flac_full_02.flac",
            "Third",
            "Portishead",
            Some("Portishead"),
            false,
            "Silence",
            1,
        );
        rig.landing
            .import(ImportRequest {
                task_id: "seed-third".to_owned(),
                origin: droppedneedle_acquire::landing::ports::ImportOrigin::Drop,
                staging: None,
                read_beneath: None,
                release: third.clone(),
                files: vec![droppedneedle_acquire::landing::ports::ImportFile {
                    path: seed_third_path,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                join: None,
                actor: None,
                holders: Vec::new(),
                sidecars: Vec::new(),
                require_tag_write: false,
            })
            .await
            .expect("seed owned album third");
        rig.seed_release_snapshot(&third).await;

        // Confirm `library_track_recordings` holds REC_SILENCE so the empty-release_ids
        // lookup below exercises `OWNED_ALBUMS_BY_RECORDINGS`.
        let rec_rows: i64 = rig.acquire.db.db().one(
            "SELECT COUNT(*) FROM library_track_recordings WHERE recording_mbid = ?1",
            [REC_SILENCE],
        );
        assert_eq!(rec_rows, 1, "Silence recording must be indexed");

        // 2. Drop three loose songs (no album tag):
        //    - `sour.flac` (missing track 2 on `Dummy`, matched via `release_ids`)
        //    - `mysterons.flac` (existing track 1 on `Dummy`, same quality -> held)
        //    - `silence.flac` (existing track 1 on `Third`, `release_ids: &[]` so ONLY
        //      `library_track_recordings(recording_mbid)` can find `Third` with 0 MB calls!)
        let loose_dir = rig.import.join("LooseOwned");
        let missing_file = loose_dir.join("sour.flac");
        let dup_file = loose_dir.join("mysterons.flac");
        let by_rec_file = loose_dir.join("silence.flac");
        tagged_full(
            &missing_file,
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Sour Times",
            0,
        );
        tagged_full(
            &dup_file,
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &by_rec_file,
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Silence",
            0,
        );
        rig.landing.map_file(
            "sour.flac",
            batch_match_for(
                REC_SOUR_TIMES,
                "Sour Times",
                "Portishead",
                Some(0.3),
                &[REL_DUMMY],
            ),
        );
        rig.landing.map_file(
            "mysterons.flac",
            batch_match_for(
                REC_MYSTERONS,
                "Mysterons",
                "Portishead",
                Some(0.3),
                &[REL_DUMMY],
            ),
        );
        rig.landing.map_file(
            "silence.flac",
            batch_match_for(REC_SILENCE, "Silence", "Portishead", Some(0.3), &[]),
        );

        rig.pass_after_quiet().await;

        // Missing track went into the library and left the import folder!
        assert!(
            !missing_file.exists(),
            "proven missing track of owned album must be imported and removed"
        );
        // Existing same-quality tracks stayed held as NoBetterThanYours!
        assert!(
            dup_file.exists(),
            "existing same-quality track on Dummy must stay in import folder"
        );
        assert!(
            by_rec_file.exists(),
            "existing same-quality track on Third (found via recording_mbid) must stay held"
        );
        let tracks_in_lib: i64 = rig.acquire.db.db().one(
            "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed'",
            [],
        );
        assert_eq!(
            tracks_in_lib, 3,
            "owned Dummy has both tracks and Third keeps Silence (zero duplicates)"
        );
        let held = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held.len(), 1);
        assert!(held[0].group_key.starts_with("import-loose:"));
        // Loose held bucket entry identity MUST stay empty (never named after Dummy/Third).
        assert_eq!(
            held[0].release_group_mbid, None,
            "ImportLoose held bucket must never inherit a proven release_group_mbid"
        );
        assert_eq!(
            held[0].album_title, None,
            "ImportLoose held bucket must never inherit a proven album_title"
        );
        assert_eq!(
            held[0].artist_name, None,
            "ImportLoose held bucket must never inherit a proven artist_name"
        );
        assert_eq!(held[0].files.len(), 2);
        let silence_held = held[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("silence.flac"))
            .expect("silence.flac held");
        assert_eq!(silence_held.reason, Reason::NoBetterThanYours);
        assert_eq!(
            silence_held.pairing.release_mbid.as_deref(),
            Some(REL_THIRD),
            "silence.flac with empty AcoustID release_ids must prove onto owned Third via library_track_recordings"
        );
        let mysterons_held = held[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("mysterons.flac"))
            .expect("mysterons.flac held");
        assert_eq!(mysterons_held.reason, Reason::NoBetterThanYours);

        // ZERO MusicBrainz calls (both snapshotted owned albums!) and ZERO double AcoustID!
        assert_eq!(
            rig.albums.calls(),
            0,
            "snapshotted owned library albums must make 0 MB recording calls"
        );
        assert_eq!(
            rig.landing.release_calls.load(Ordering::SeqCst),
            0,
            "snapshotted owned library albums must make 0 MB release calls"
        );
        assert_eq!(
            rig.landing.fp_full_calls.load(Ordering::SeqCst),
            1,
            "one chunk makes exactly 1 AcoustID batch call"
        );
        assert_eq!(
            rig.landing.fp_legacy_calls.load(Ordering::SeqCst),
            0,
            "intake::place must receive Some(heard_subset) and make 0 redundant AcoustID calls"
        );
    }

    #[tokio::test]
    async fn loose_songs_prefer_studio_over_earlier_compilation_and_settle_multi_release_chunk() {
        let dummy = dummy_release();
        let third = third_release();
        let comp = make_release(
            REL_COMP,
            RG_COMP,
            "Portishead",
            "Greatest Hits",
            &["Compilation"],
            &[(REC_MYSTERONS, "Mysterons", Some(300))],
        );
        let rig = LooseRig::new(vec![dummy, third, comp]).await;

        // Mysterons appears on an earlier 1990 Compilation AND 1994 studio Album -> studio wins!
        rig.albums.put(RecordingLookupFull {
            id: REC_MYSTERONS.to_owned(),
            title: Some("Mysterons".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![
                RecordingReleaseCandidate {
                    id: REL_COMP.to_owned(),
                    release_group_mbid: RG_COMP.to_owned(),
                    status: Some("Official".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: vec!["Compilation".to_owned()],
                    first_release_date: Some("1990-01-01".to_owned()),
                    date: Some("1990-01-01".to_owned()),
                    artist_credit: credited("Portishead"),
                },
                RecordingReleaseCandidate {
                    id: REL_DUMMY.to_owned(),
                    release_group_mbid: RG_DUMMY.to_owned(),
                    status: Some("Official".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: Vec::new(),
                    first_release_date: Some("1994-08-22".to_owned()),
                    date: Some("1994-08-22".to_owned()),
                    artist_credit: credited("Portishead"),
                },
            ],
        });
        // Silence appears on studio Album `Third` (2008).
        rig.albums.put(RecordingLookupFull {
            id: REC_SILENCE.to_owned(),
            title: Some("Silence".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_THIRD.to_owned(),
                release_group_mbid: RG_THIRD.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("2008-04-28".to_owned()),
                date: Some("2008-04-28".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });

        let loose_dir = rig.import.join("MixedLoose");
        let f1 = loose_dir.join("mysterons.flac");
        let f1_low = loose_dir.join("mysterons_low.mp3");
        let f2 = loose_dir.join("silence.flac");
        tagged_full(
            &f1,
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &f1_low,
            "mp3_full_01.mp3",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &f2,
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Silence",
            0,
        );
        rig.landing.map_file(
            "mysterons.flac",
            batch_match_for(REC_MYSTERONS, "Mysterons", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "mysterons_low.mp3",
            batch_match_for(REC_MYSTERONS, "Mysterons", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "silence.flac",
            batch_match_for(REC_SILENCE, "Silence", "Portishead", Some(0.3), &[]),
        );

        rig.pass_after_quiet().await;

        assert!(
            !f1.exists(),
            "Mysterons FLAC imported onto Dummy and removed"
        );
        assert!(
            f1_low.exists(),
            "same-track lower-quality MP3 duplicate stays in import folder"
        );
        assert!(!f2.exists(), "Silence imported onto Third and removed");

        let held = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].release_group_mbid, None);
        assert_eq!(held[0].album_title, None);
        assert_eq!(held[0].artist_name, None);
        assert_eq!(held[0].files.len(), 1);
        assert_eq!(held[0].files[0].reason, Reason::NoBetterThanYours);
        assert!(held[0].files[0].path.ends_with("mysterons_low.mp3"));

        let groups: Vec<String> = rig.acquire.db.db().column(
            "SELECT lower(release_group_mbid) FROM local_album_external_identities \
                 ORDER BY lower(release_group_mbid)",
            [],
        );
        assert_eq!(
            groups,
            vec![RG_DUMMY.to_owned(), RG_THIRD.to_owned()],
            "must file onto Dummy (over earlier compilation) AND Third as separate albums"
        );
        let settled_items: Vec<(String, i64)> = rig.acquire.db.db().rows(
            "SELECT status, files_imported FROM drop_import_items ORDER BY id",
            [],
        );
        assert_eq!(
            settled_items,
            vec![("needs_review".to_owned(), 1), ("imported".to_owned(), 1)],
            "multi-release chunk must spawn a child drop_import_items row per album (Dummy holds lower-quality MP3, Third settles imported)"
        );
        assert_eq!(
            rig.landing.fp_full_calls.load(Ordering::SeqCst),
            1,
            "all songs resolved in 1 AcoustID batch"
        );
        assert_eq!(
            rig.landing.fp_legacy_calls.load(Ordering::SeqCst),
            0,
            "0 redundant AcoustID calls during multi-release intake::place"
        );
    }

    #[tokio::test]
    async fn loose_songs_hold_compilation_live_wrong_length_vbr_missing_mb_len_ties_and_no_key() {
        let comp = make_release(
            REL_COMP,
            RG_COMP,
            "Portishead",
            "Compilation Only",
            &["Compilation"],
            &[(REC_COMP_ONLY, "Comp Song", Some(300))],
        );
        let wrong_len_rel = make_release(
            REL_DUMMY,
            RG_DUMMY,
            "Portishead",
            "Dummy",
            &[],
            &[(REC_MYSTERONS, "Mysterons", Some(250_000))],
        );
        let no_len_rel = make_release(
            REL_NO_LEN,
            RG_NO_LEN,
            "Portishead",
            "No Length Album",
            &[],
            &[(REC_NO_LEN, "No Len Song", None)],
        );
        let tie_a = make_release(
            REL_TIE_A,
            RG_TIE_A,
            "Portishead",
            "Tie Album A",
            &[],
            &[(REC_TIE, "Tie Song", Some(300))],
        );
        let tie_b = make_release(
            REL_TIE_B,
            RG_TIE_B,
            "Portishead",
            "Tie Album B",
            &[],
            &[(REC_TIE, "Tie Song", Some(300))],
        );
        let rig = LooseRig::new(vec![comp, wrong_len_rel, no_len_rel, tie_a, tie_b]).await;

        rig.albums.put(RecordingLookupFull {
            id: REC_COMP_ONLY.to_owned(),
            title: Some("Comp Song".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_COMP.to_owned(),
                release_group_mbid: RG_COMP.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: vec!["Compilation".to_owned()],
                first_release_date: Some("1999-01-01".to_owned()),
                date: Some("1999-01-01".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });
        rig.albums.put(RecordingLookupFull {
            id: REC_MYSTERONS.to_owned(),
            title: Some("Mysterons".to_owned()),
            length_ms: Some(250_000),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_DUMMY.to_owned(),
                release_group_mbid: RG_DUMMY.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("1994-08-22".to_owned()),
                date: Some("1994-08-22".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });
        rig.albums.put(RecordingLookupFull {
            id: REC_NO_LEN.to_owned(),
            title: Some("No Len Song".to_owned()),
            length_ms: None,
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_NO_LEN.to_owned(),
                release_group_mbid: RG_NO_LEN.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("1996-01-01".to_owned()),
                date: Some("1996-01-01".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });
        rig.albums.put(RecordingLookupFull {
            id: REC_TIE.to_owned(),
            title: Some("Tie Song".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![
                RecordingReleaseCandidate {
                    id: REL_TIE_A.to_owned(),
                    release_group_mbid: RG_TIE_A.to_owned(),
                    status: Some("Official".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: Vec::new(),
                    first_release_date: Some("2000-01-01".to_owned()),
                    date: Some("2000-01-01".to_owned()),
                    artist_credit: credited("Portishead"),
                },
                RecordingReleaseCandidate {
                    id: REL_TIE_B.to_owned(),
                    release_group_mbid: RG_TIE_B.to_owned(),
                    status: Some("Official".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: Vec::new(),
                    first_release_date: Some("2000-01-01".to_owned()),
                    date: Some("2000-01-01".to_owned()),
                    artist_credit: credited("Portishead"),
                },
            ],
        });

        let dir = rig.import.join("StrictVetoes");
        tagged_full(
            &dir.join("comp.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Comp Song",
            0,
        );
        tagged_full(
            &dir.join("live.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons (Live)",
            0,
        );
        tagged_full(
            &dir.join("wrong_len.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &dir.join("vbr_no_xing.mp3"),
            "mp3_vbr_no_xing.mp3",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &dir.join("no_mb_len.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "No Len Song",
            0,
        );
        tagged_full(
            &dir.join("tie.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Tie Song",
            0,
        );
        rig.landing.map_file(
            "comp.flac",
            batch_match_for(REC_COMP_ONLY, "Comp Song", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "wrong_len.flac",
            batch_match_for(REC_MYSTERONS, "Mysterons", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "no_mb_len.flac",
            batch_match_for(REC_NO_LEN, "No Len Song", "Portishead", None, &[]),
        );
        rig.landing.map_file(
            "tie.flac",
            batch_match_for(REC_TIE, "Tie Song", "Portishead", Some(0.3), &[]),
        );

        rig.pass_after_quiet().await;

        let imported: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(imported, 0, "every veto case must hold with 0 imports");
        let held = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].files.len(), 6, "all 6 vetoed files must be held");

        // Now test unconfigured NoKey on a new loose folder: must hold with 0 decodes!
        let fp_before = rig.landing.fp_full_calls.load(Ordering::SeqCst);
        rig.landing.set_key_state(AcoustIdKeyState::NoKey);
        let nokey_dir = rig.import.join("NoKeyLoose");
        tagged_full(
            &nokey_dir.join("song.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        rig.pass_after_quiet().await;
        assert_eq!(
            rig.landing.fp_full_calls.load(Ordering::SeqCst),
            fp_before,
            "NoKey must hold without calling fingerprints_full"
        );
        let held_after = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held_after.len(), 2, "NoKey folder held cleanly");
    }

    #[tokio::test]
    async fn loose_songs_wait_on_resting_acoustid_outage_scan_and_cancel_without_partial_writes() {
        let dummy = dummy_release();
        let third = third_release();
        let rig = LooseRig::new(vec![dummy, third]).await;
        rig.albums.put(RecordingLookupFull {
            id: REC_MYSTERONS.to_owned(),
            title: Some("Mysterons".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_DUMMY.to_owned(),
                release_group_mbid: RG_DUMMY.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("1994-08-22".to_owned()),
                date: Some("1994-08-22".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });
        rig.albums.put(RecordingLookupFull {
            id: REC_SILENCE.to_owned(),
            title: Some("Silence".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_THIRD.to_owned(),
                release_group_mbid: RG_THIRD.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("2008-04-28".to_owned()),
                date: Some("2008-04-28".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });

        let dir = rig.import.join("WaitLoose");
        let song_a = dir.join("mysterons.flac");
        let song_b = dir.join("silence.flac");
        tagged_full(
            &song_a,
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &song_b,
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Silence",
            0,
        );
        rig.landing.map_file(
            "mysterons.flac",
            batch_match_for(REC_MYSTERONS, "Mysterons", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "silence.flac",
            batch_match_for(REC_SILENCE, "Silence", "Portishead", Some(0.3), &[]),
        );

        // 1. Resting AcoustID (`AcoustIdKeyState::Wait`): waits without holding or decoding.
        rig.landing.set_key_state(AcoustIdKeyState::Wait);
        let _ = rig.acquire.import_folder.pass().await;
        rig.clock.advance(QUIET);
        assert!(
            rig.acquire.import_folder.pass().await.is_err(),
            "Wait state must end pass as Retrying error"
        );
        assert_eq!(rig.landing.fp_full_calls.load(Ordering::SeqCst), 0);
        assert!(
            rig.acquire
                .held
                .list(&admin(), None, None, false)
                .await
                .expect("held")
                .is_empty(),
            "resting AcoustID must never hold files"
        );

        // 2. AcoustID outage (`Unreachable`): waits without holding or partial writes.
        rig.landing.set_key_state(AcoustIdKeyState::Ready);
        rig.landing.acoustid_outage.store(true, Ordering::SeqCst);
        assert!(rig.acquire.import_folder.pass().await.is_err());
        assert!(
            rig.acquire
                .held
                .list(&admin(), None, None, false)
                .await
                .expect("held")
                .is_empty()
        );

        // 3. `library.scanning()` turning true MID-FINGERPRINTING stops remaining
        //    prints (only file 1 processed out of 2) and yields Waits with 0 writes.
        rig.landing.acoustid_outage.store(false, Ordering::SeqCst);
        rig.landing.fp_files_processed.store(0, Ordering::SeqCst);
        rig.landing
            .mid_fp_flip_scanning_after_one
            .store(true, Ordering::SeqCst);
        assert!(rig.acquire.import_folder.pass().await.is_err());
        assert_eq!(
            rig.landing.fp_files_processed.load(Ordering::SeqCst),
            1,
            "scan turning true mid-fingerprinting must stop before file 2"
        );
        assert!(song_a.exists() && song_b.exists());
        let tracks: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(tracks, 0, "mid-fp scan yield must leave 0 partial writes");

        // 4. Scan start during the FINAL `library.release` await (2nd release of
        //    2-file chunk) aborts BEFORE `split_item` and `intake::place`!
        rig.landing
            .mid_fp_flip_scanning_after_one
            .store(false, Ordering::SeqCst);
        rig.landing.scanning.store(false, Ordering::SeqCst);
        rig.landing.release_calls.store(0, Ordering::SeqCst);
        rig.landing.release_trigger_at.store(2, Ordering::SeqCst);
        rig.landing
            .flip_scanning_on_last_release
            .store(true, Ordering::SeqCst);
        assert!(rig.acquire.import_folder.pass().await.is_err());
        let items_after_scan: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM drop_import_items", []);
        assert_eq!(
            items_after_scan, 1,
            "scan during final release await must abort before split_item spawns child rows"
        );
        let tracks: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(tracks, 0, "scan during final release await leaves 0 writes");

        // 5. Cancellation during the FINAL `library.release` await aborts BEFORE
        //    `split_item` and `intake::place` with 0 child items and 0 writes.
        rig.landing
            .flip_scanning_on_last_release
            .store(false, Ordering::SeqCst);
        rig.landing.scanning.store(false, Ordering::SeqCst);
        rig.landing.release_calls.store(0, Ordering::SeqCst);
        rig.landing.release_trigger_at.store(2, Ordering::SeqCst);
        let token = CancellationToken::new();
        *rig.landing.cancel_on_last_release.lock().expect("lock") = Some(token.clone());
        assert!(
            rig.acquire
                .import_folder
                .pass_with_token(&token)
                .await
                .is_ok()
        );
        let items_after_cancel: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM drop_import_items", []);
        assert_eq!(
            items_after_cancel, 1,
            "cancel during final release await must abort before split_item spawns child rows"
        );
        assert!(song_a.exists() && song_b.exists());
        let tracks: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(tracks, 0, "cancel during final await leaves 0 writes");

        // 6. Downstream MB outage waits cleanly, then recovery replays and imports both!
        *rig.landing.cancel_on_last_release.lock().expect("lock") = None;
        rig.landing.release_trigger_at.store(0, Ordering::SeqCst);
        rig.albums.fail_next.store(true, Ordering::SeqCst);
        assert!(
            rig.acquire.import_folder.pass().await.is_err(),
            "MB outage must yield Waits without partial writes"
        );
        let tracks: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(tracks, 0);

        assert!(rig.acquire.import_folder.pass().await.is_ok());
        assert!(!song_a.exists() && !song_b.exists());
        let tracks: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM local_tracks", []);
        assert_eq!(tracks, 2, "both songs imported cleanly on recovery");
    }

    #[tokio::test]
    async fn loose_songs_distinguish_not_chosen_edition_from_track_corroboration_failure() {
        // Owned chosen edition `REL_DUMMY` has `REC_MYSTERONS` (mismatched length
        // 250_000 ms vs file 300 ms) and does NOT contain `REC_BONUS` (which lives
        // on another release of the same group `RG_DUMMY`).
        const REC_BONUS: &str = "66666666-6666-4666-8666-666666666201";
        const REL_DUMMY_DELUXE: &str = "66666666-6666-4666-8666-666666666102";

        let owned_edition = make_release(
            REL_DUMMY,
            RG_DUMMY,
            "Portishead",
            "Dummy",
            &[],
            &[(REC_MYSTERONS, "Mysterons", Some(250_000))],
        );
        let deluxe_edition = make_release(
            REL_DUMMY_DELUXE,
            RG_DUMMY,
            "Portishead",
            "Dummy (Deluxe)",
            &[],
            &[
                (REC_MYSTERONS, "Mysterons", Some(300)),
                (REC_BONUS, "Bonus Track", Some(300)),
            ],
        );
        let rig = LooseRig::new(vec![owned_edition.clone(), deluxe_edition]).await;

        let seed_dir = ScratchDir::new("loose-seed-chosen-edition");
        let seed_path = seed_dir.join("01 Mysterons.flac");
        tagged_full(
            &seed_path,
            "flac_full_01.flac",
            "Dummy",
            "Portishead",
            Some("Portishead"),
            false,
            "Mysterons",
            1,
        );
        rig.landing
            .import(ImportRequest {
                task_id: "seed-chosen".to_owned(),
                origin: droppedneedle_acquire::landing::ports::ImportOrigin::Drop,
                staging: None,
                read_beneath: None,
                release: owned_edition.clone(),
                files: vec![droppedneedle_acquire::landing::ports::ImportFile {
                    path: seed_path,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                join: None,
                actor: None,
                holders: Vec::new(),
                sidecars: Vec::new(),
                require_tag_write: false,
            })
            .await
            .expect("seed owned chosen edition");
        rig.seed_release_snapshot(&owned_edition).await;

        // MB recording `REC_MYSTERONS` has matching 300ms (passes MB corroboration)
        // and lists `REL_DUMMY` + `REL_DUMMY_DELUXE` under `RG_DUMMY`. Because the
        // chosen edition `REL_DUMMY` DOES contain `REC_MYSTERONS` (and only fails
        // `corroborate_release_track` on track length), it must hold as
        // `NoAlbumMatch`, NOT `NotChosenEdition`.
        rig.albums.put(RecordingLookupFull {
            id: REC_MYSTERONS.to_owned(),
            title: Some("Mysterons".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_DUMMY_DELUXE.to_owned(),
                release_group_mbid: RG_DUMMY.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("1994-08-22".to_owned()),
                date: Some("1994-08-22".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });
        // MB recording `REC_BONUS` is only on `REL_DUMMY_DELUXE` (absent from
        // chosen edition `REL_DUMMY`), so it must hold as `NotChosenEdition`.
        rig.albums.put(RecordingLookupFull {
            id: REC_BONUS.to_owned(),
            title: Some("Bonus Track".to_owned()),
            length_ms: Some(300),
            disambiguation: None,
            video: Some(false),
            artist_credit: credited("Portishead"),
            releases: vec![RecordingReleaseCandidate {
                id: REL_DUMMY_DELUXE.to_owned(),
                release_group_mbid: RG_DUMMY.to_owned(),
                status: Some("Official".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("1994-08-22".to_owned()),
                date: Some("1994-08-22".to_owned()),
                artist_credit: credited("Portishead"),
            }],
        });

        let dir = rig.import.join("EditionCheck");
        tagged_full(
            &dir.join("mismatch.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        tagged_full(
            &dir.join("bonus.flac"),
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Bonus Track",
            0,
        );
        rig.landing.map_file(
            "mismatch.flac",
            batch_match_for(REC_MYSTERONS, "Mysterons", "Portishead", Some(0.3), &[]),
        );
        rig.landing.map_file(
            "bonus.flac",
            batch_match_for(REC_BONUS, "Bonus Track", "Portishead", Some(0.3), &[]),
        );

        rig.pass_after_quiet().await;

        let held = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held.len(), 1);
        let mismatch_reason = held[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("mismatch.flac"))
            .expect("mismatch.flac held")
            .reason;
        let bonus_reason = held[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("bonus.flac"))
            .expect("bonus.flac held")
            .reason;
        assert_eq!(
            mismatch_reason,
            Reason::NoAlbumMatch,
            "chosen edition containing the recording id that fails corroborate_release_track must hold as NoAlbumMatch"
        );
        assert_eq!(
            bonus_reason,
            Reason::NotChosenEdition,
            "recording absent from the library's chosen edition must hold as NotChosenEdition"
        );
    }

    #[tokio::test]
    async fn loose_streaming_preprobe_bypasses_2000_file_cap_and_cursor_handles_pass_over() {
        let rig = LooseRig::new(Vec::new()).await;

        // 1. Create a folder with 2,005 hardlinked album-less FLACs (> MAX_FILES = 2_000).
        let huge_dir = rig.import.join("HugeLoose");
        let template = huge_dir.join("song_0000.flac");
        tagged_full(
            &template,
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Mysterons",
            0,
        );
        for i in 1..2005 {
            let target = huge_dir.join(format!("song_{i:04}.flac"));
            std::fs::hard_link(&template, &target).expect("hardlink fixture");
        }
        // Set `AcoustIdKeyState::Wait` so the streaming pre-probe splits all
        // 2,005 files into 101 chunks and the first chunk immediately yields
        // `Waits` before any Chromaprint decoding runs.
        rig.landing.set_key_state(AcoustIdKeyState::Wait);
        let _ = rig.acquire.import_folder.pass().await;
        rig.clock.advance(QUIET);
        let _ = rig.acquire.import_folder.pass().await;

        let total_chunks: i64 = rig.acquire.db.db().one(
            "SELECT COUNT(*) FROM drop_import_items WHERE folder_name = 'HugeLoose'",
            [],
        );
        let total_files: i64 = rig.acquire.db.db().one(
            "SELECT SUM(files_total) FROM drop_import_items WHERE folder_name = 'HugeLoose'",
            [],
        );
        assert_eq!(
            total_chunks, 101,
            "2,005 loose files must split into 101 chunks (100x20 + 5)"
        );
        assert_eq!(
            total_files, 2005,
            "streaming pre-probe must never truncate at probe.rs::MAX_FILES (2,000)"
        );

        // 2. Cursor `next_folder_item` PassOver followed by Done in the same pass:
        let rig2 = LooseRig::new(Vec::new()).await;
        rig2.landing.set_key_state(AcoustIdKeyState::NoKey);
        let dir_a = rig2.import.join("FolderA");
        let dir_b = rig2.import.join("FolderB");
        tagged_full(
            &dir_a.join("a.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Song A",
            0,
        );
        tagged_full(
            &dir_b.join("b.flac"),
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Song B",
            0,
        );
        // Queue both via discover (first pass starts quiet, second pass would
        // run both; instead set scanning=true during discover so items queue
        // without running yet!).
        let _ = rig2.acquire.import_folder.pass().await;
        rig2.clock.advance(QUIET);
        rig2.landing.scanning.store(true, Ordering::SeqCst);
        let _ = rig2.acquire.import_folder.pass().await;
        rig2.landing.scanning.store(false, Ordering::SeqCst);

        let first_id: i64 = rig2
            .acquire
            .db
            .db()
            .one("SELECT MIN(id) FROM drop_import_items", []);
        rig2.landing
            .pass_over_staging
            .lock()
            .expect("lock")
            .insert(format!("drop-{first_id}"));

        // Single pass must PassOver `first_id` and settle the 2nd item `Done`!
        assert!(rig2.acquire.import_folder.pass().await.is_ok());
        let statuses: Vec<(i64, String)> = rig2
            .acquire
            .db
            .db()
            .rows("SELECT id, status FROM drop_import_items ORDER BY id", []);
        assert_eq!(statuses.len(), 2);
        assert_eq!(
            statuses[0].1, "processing",
            "passed-over item stays processing"
        );
        assert_eq!(
            statuses[1].1, "needs_review",
            "second item after PassOver settles in the same pass"
        );
        assert_eq!(
            rig2.acquire.import_folder.status().await.state,
            ImportFolderState::Retrying,
            "pass with any PassOver reports Retrying"
        );
    }

    #[tokio::test]
    async fn loose_held_bucketing_caps_at_100_skips_placing_dedups_by_path_keeps_sidecars_and_settles_non_owner()
     {
        let rig = LooseRig::new(Vec::new()).await;
        rig.landing.set_key_state(AcoustIdKeyState::NoKey);

        // Drop 25 loose unmatched files including subfolder duplicate basenames
        // (`CD1/01.flac`, `CD2/01.flac`) and a folder `cover.jpg` sidecar.
        let loose = rig.import.join("BucketedLoose");
        std::fs::create_dir_all(loose.join("CD1")).expect("cd1");
        std::fs::create_dir_all(loose.join("CD2")).expect("cd2");
        std::fs::write(loose.join("cover.jpg"), b"fake-jpeg").expect("cover");
        tagged_full(
            &loose.join("CD1/01.flac"),
            "flac_full_01.flac",
            "",
            "Portishead",
            None,
            false,
            "Track One",
            0,
        );
        tagged_full(
            &loose.join("CD2/01.flac"),
            "flac_full_02.flac",
            "",
            "Portishead",
            None,
            false,
            "Track One",
            0,
        );
        for i in 0..23 {
            tagged_full(
                &loose.join(format!("loose_{i:02}.flac")),
                "flac_full_01.flac",
                "",
                "Portishead",
                None,
                false,
                &format!("Song {i}"),
                0,
            );
        }

        rig.pass_after_quiet().await;

        // Both chunks (20 + 5) landed in ONE ImportLoose bucket holding all 25 files!
        let held = rig
            .acquire
            .held
            .list(&admin(), None, None, false)
            .await
            .expect("held list");
        assert_eq!(held.len(), 1, "25 files fit in 1 ImportLoose bucket");
        assert!(held[0].group_key.starts_with("import-loose:"));
        assert_eq!(
            held[0].files.len(),
            25,
            "path-based dedup preserves both CD1/01.flac and CD2/01.flac"
        );
        assert!(
            loose.join("cover.jpg").exists(),
            "folder sidecars stay untouched for loose folders"
        );

        // Non-owner chunk settled cleanly (`skipped`), leaving `needs_review` ONLY on owner!
        let item_statuses: Vec<String> = rig
            .acquire
            .db
            .db()
            .column("SELECT status FROM drop_import_items ORDER BY id", []);
        assert_eq!(
            item_statuses,
            vec!["needs_review".to_owned(), "skipped".to_owned()],
            "only the bucket-owning chunk stays needs_review; non-owner chunk settles skipped"
        );

        // Another pass does NOT re-queue any held files (no infinite re-queue loop!).
        let jobs_before: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM drop_import_jobs", []);
        rig.pass_after_quiet().await;
        let jobs_after: i64 = rig
            .acquire
            .db
            .db()
            .one("SELECT COUNT(*) FROM drop_import_jobs", []);
        assert_eq!(
            jobs_after, jobs_before,
            "path-deduped held files must never re-queue on later passes"
        );

        // Atomic bucket rollover at > 100 files and skipping `'placing'` entries:
        rig.acquire
            .db
            .write("test.bucket_rollover", |tx| {
                let rows = HeldRows::new(tx);
                let make_files = |prefix: &str, count: usize| -> Vec<NewFile> {
                    (0..count)
                        .map(|i| {
                            NewFile::import_folder(
                                &format!("Roll/{prefix}_{i:03}.flac"),
                                Reason::NoAlbumMatch,
                            )
                        })
                        .collect()
                };
                let entry_for = || NewEntry {
                    user_id: None,
                    origin: EntryOrigin::ImportFolder,
                    key: GroupKey::ImportLoose {
                        job_id: "job-roll".to_owned(),
                        folder: "Roll".to_owned(),
                        bucket: 0,
                    },
                    release_group_mbid: None,
                    recording_mbid: None,
                    drop_item_id: None,
                    artist_name: None,
                    album_title: None,
                };
                let b0 = rows.hold_detailed(&entry_for(), &make_files("a", 95), 1_000)?;
                assert!(!b0.joined_other_owner);
                // 95 + 10 = 105 > 100 -> must roll over to bucket 1!
                let b1 = rows.hold_detailed(&entry_for(), &make_files("b", 10), 2_000)?;
                assert_ne!(b1.entry_id, b0.entry_id, "must roll over past 100 files");
                assert!(!b1.joined_other_owner);
                // Mark bucket 1 as `'placing'`: next batch of 6 files exceeds
                // bucket 0's remaining capacity (95 + 6 = 101 > 100), skips
                // `'placing'` bucket 1, and opens bucket 2!
                assert!(rows.claim(b1.entry_id)?);
                let b2 = rows.hold_detailed(&entry_for(), &make_files("c", 6), 3_000)?;
                assert_ne!(b2.entry_id, b0.entry_id);
                assert_ne!(b2.entry_id, b1.entry_id, "must skip placing bucket");
                let e1 = rows.entry(b1.entry_id)?.expect("b1 exists");
                assert_eq!(e1.state, EntryState::Placing);
                assert_eq!(e1.files.len(), 10, "placing entry was not mutated");
                let e2 = rows.entry(b2.entry_id)?.expect("b2 exists");
                assert_eq!(e2.group_key, "import-loose:job-roll:Roll:2");
                Ok(())
            })
            .await
            .expect("bucket rollover");
    }

    #[tokio::test]
    async fn loose_artist_dash_album_folder_under_60_preserves_local_only() {
        let rig = LooseRig::new(Vec::new()).await;
        rig.landing.set_key_state(AcoustIdKeyState::NoKey);

        let album_dir = rig.import.join("Local Band - Unlisted Record");
        tagged_full(
            &album_dir.join("01 First.flac"),
            "flac_full_01.flac",
            "",
            "Local Band",
            None,
            false,
            "First",
            1,
        );
        tagged_full(
            &album_dir.join("02 Second.flac"),
            "flac_full_02.flac",
            "",
            "Local Band",
            None,
            false,
            "Second",
            2,
        );

        rig.pass_after_quiet().await;

        assert!(
            !album_dir.join("01 First.flac").exists(),
            "<= 60-file Artist - Album folder must still place as local_only"
        );
        assert!(
            !album_dir.join("02 Second.flac").exists(),
            "second track placed as local_only"
        );
        let title: String = rig
            .acquire
            .db
            .db()
            .one("SELECT title FROM local_albums LIMIT 1", []);
        assert_eq!(title, "Unlisted Record");
    }
}
