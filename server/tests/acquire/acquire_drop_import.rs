//! Drop import journey: a zip holding two album folders is unpacked; the
//! folder whose tags match a release is published into the library (as a
//! drop, under the naming template, its bonus track alongside) and
//! resolves the open request for that album; the folder whose files name
//! two albums waits in the held list with a reason, its job folder kept
//! while it does, and discarding it removes its files and then the job
//! folder. A folder nothing identifies goes in as a local-only album. A
//! second drop with a better copy of
//! a track replaces the library's file, which goes to the recycle bin. Real
//! landing port, publisher and catalog over one scratch database;
//! MusicBrainz is a scripted release source.

use crate::common::{Probe, track_file};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::queue_rows::Viewer as HeldViewer;
use droppedneedle_acquire::drop_import::Viewer;
use droppedneedle_acquire::drop_import::extract::LOOSE_UNIT_NAME;
use droppedneedle_acquire::drop_import::store::{DropItemStatus, DropJobStatus, JobRecord};
use droppedneedle_acquire::held::store::Entry;
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::landing::ports::LandingLibrary;
use droppedneedle_acquire::reason::Reason;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_library::identify::sources::{
    Edition, EditionPage, EditionQuery, ReleaseHit, ReleaseSource, SourceError,
};
use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::save_tags;
use droppedneedle_library::wiring::LibrarySetup;
use futures_util::future::BoxFuture;

use crate::common::auth::AuthRig;
use crate::common::library::TestSql as _;
use crate::common::library::{every_priority, library_at};

const GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000001";

/// The open entry of the held list holding a drop item's files, and where
/// those files are.
async fn entry_of(
    acquire: &droppedneedle_acquire::AcquireSetup,
    user_id: &str,
    item_id: i64,
) -> (Entry, Vec<PathBuf>) {
    let viewer = HeldViewer {
        user_id: user_id.to_owned(),
        admin: false,
    };
    let entry = acquire
        .held
        .list(&viewer, None, None, false)
        .await
        .expect("held list")
        .into_iter()
        .find(|entry| entry.drop_item_id == Some(item_id))
        .unwrap_or_else(|| panic!("item {item_id} waits in the held list"));
    let paths = entry
        .files
        .iter()
        .filter_map(|file| acquire.held.folders().locate(file.root, &file.path))
        .collect();
    (entry, paths)
}
const RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000002";

use crate::common::library::FixedReleases;

fn one_release(release: Release) -> FixedReleases {
    FixedReleases::one(release)
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/library")
        .join(name)
}

/// A fixture copy tagged as one track, without MusicBrainz ids.
fn tagged(dir: &Path, fixture_name: &str, album: &str, title: &str, track: u32) -> Vec<u8> {
    let ext = Path::new(fixture_name)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = dir.join(format!("{track:02}-{title}.{ext}"));
    std::fs::copy(fixture(fixture_name), &path).expect("copy fixture");
    let mut edits = vec![
        TagEdit::new(TagField::Title, vec![title.to_owned()]),
        TagEdit::new(TagField::Artist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::AlbumArtist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::Album, vec![album.to_owned()]),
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
    save_tags(&path, &edits).expect("tags save");
    std::fs::read(&path).expect("read tagged copy")
}

fn release(titles: &[&str], lengths: &[Option<u64>]) -> Release {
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
            .zip(lengths)
            .enumerate()
            .map(|(index, (title, length))| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("7d0b7a1e-0000-4000-8000-0000000001{index:02}"),
                recording_id: format!("7d0b7a1e-0000-4000-8000-0000000002{index:02}"),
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

fn length_ms(bytes: &[u8], scratch: &Path) -> Option<u64> {
    let path = scratch.join("probe.flac");
    std::fs::write(&path, bytes).expect("probe copy");
    let format = droppedneedle_library::tags::format_for_path(&path).expect("format");
    let (_, header) =
        droppedneedle_library::tags::read::read_scan_metadata(track_file(&path), format)
            .expect("header");
    header
        .duration_seconds
        .map(|seconds| (seconds * 1000.0) as u64)
}

/// The scratch database the acquire bundle is built on, the library bundle
/// over it, with the curator and asker users and a `music` root, and the
/// scratch folder, and an auth rig on the platform they share.
async fn bundles() -> (AcquireDb, LibrarySetup, PathBuf, AuthRig) {
    let db = AcquireDb::scratch().expect("scratch db");
    for (id, name) in [("u-curator", "Cora"), ("u-asker", "Asa")] {
        db.add_user(id, name, "user").await.expect("user");
    }
    let dir = db.path().parent().expect("scratch").to_path_buf();
    let config = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
            .expect("config"),
    );
    let platform = crate::common::TestPlatform::on(db.db(), &dir)
        .settings(config)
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
    (db, library, dir, auth)
}

/// The production acquire bundle on the rig's platform, finished downloads
/// landing through `landing`.
fn acquire_over(
    auth: &AuthRig,
    library: &LibrarySetup,
    landing: Arc<dyn LandingLibrary>,
) -> droppedneedle_acquire::AcquireSetup {
    crate::common::bundles::acquire_landing_at(
        &auth.platform,
        auth.deps.clone(),
        library,
        &crate::common::bundles::collections_at(&auth.platform).stores,
        landing,
    )
}

#[tokio::test]
async fn dropped_album_lands_and_the_unknown_folder_waits_for_review() {
    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    // The first drop has a low-quality MP3 of track 1 and a bonus track
    // the release does not list; the second brings track 1 in FLAC.
    let mysterons_mp3 = tagged(&work, "mp3_full_01.mp3", "Dummy", "Mysterons", 1);
    let sour_times = tagged(&work, "flac_full_02.flac", "Dummy", "Sour Times", 2);
    let hidden = tagged(&work, "flac_full_01.flac", "Dummy", "Hidden Track", 3);
    let stranger = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 9);
    let other = tagged(&work, "flac_full_02.flac", "Something Else", "Roads", 10);
    let mysterons = tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1);
    let impostor = tagged(&work, "flac_full_01.flac", "Dummy", "Glory Box", 1);
    let lengths = [None, length_ms(&sour_times, &work)];
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(
                &["Mysterons", "Sour Times"],
                &lengths,
            )))),
        )),
    );

    // Somebody else asked for the album.
    acquire
        .db
        .write("test.request", |tx| {
            tx.execute(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, status, user_id, request_kind) \
                 VALUES (?1, ?1, 'Portishead', 'Dummy', 1700000000000, 'pending', 'u-asker', \
                 'album')",
                [GROUP],
            )?;
            tx.execute(
                "INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, \
                 requested_at) VALUES ('u-asker', ?1, 1700000000000)",
                [GROUP],
            )?;
            tx.execute(
                "INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at) \
                 VALUES (?1, 'u-asker', 0, 1700000000000)",
                [GROUP],
            )?;
            Ok(())
        })
        .await
        .expect("request");

    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    // One zip, two folders.
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-1",
        &[
            ("Dummy/01 - Mysterons.mp3", &mysterons_mp3),
            ("Dummy/02 - Sour Times.flac", &sour_times),
            ("Dummy/03 - Hidden Track.flac", &hidden),
            ("Odds/09 Glory Box.flac", &stranger),
            ("Odds/10 Roads.flac", &other),
        ],
    )
    .await;

    let album = job
        .items
        .iter()
        .find(|item| item.folder_name == "Dummy")
        .expect("album item");
    assert_eq!(album.status, DropItemStatus::Imported, "{:?}", album.detail);
    assert_eq!(album.files_imported, 3, "{:?}", album.detail);
    assert_eq!(album.release_group_mbid.as_deref(), Some(GROUP));
    let shelf = music.join("Portishead/Dummy");
    assert!(shelf.join("0101 Mysterons.mp3").is_file());
    assert!(shelf.join("0102 Sour Times.flac").is_file());
    assert!(
        shelf.join("0103 Hidden Track.flac").is_file(),
        "the bonus track is kept alongside the album"
    );
    let drops: i64 = acquire.db.db().one(
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed' \
         AND ingest_source = 'drop' AND download_task_id IS NULL",
        [],
    );
    assert_eq!(drops, 3, "indexed as a drop, not a download");
    let request: String = acquire.db.db().one(
        "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
        rusqlite::params![GROUP],
    );
    assert_eq!(
        request, "imported",
        "the complete album resolves the request"
    );
    let holders: String = acquire.db.db().one(
        "SELECT group_concat(user_id || ' ' || state, ', ') FROM (SELECT m.user_id, m.state \
         FROM library_user_albums m WHERE m.local_album_id = (SELECT local_album_id \
         FROM local_tracks WHERE ingest_source = 'drop' LIMIT 1) ORDER BY m.user_id)",
        [],
    );
    assert_eq!(
        holders, "u-asker added, u-curator added",
        "the album joins the uploader's library and the asker's"
    );

    let odd = job
        .items
        .iter()
        .find(|item| item.folder_name == "Odds")
        .expect("review item");
    assert_eq!(odd.status, DropItemStatus::NeedsReview);
    assert_eq!(odd.reason_code, Some(Reason::NoAlbumMatch));
    assert!(odd.detail.is_some());
    let (entry, staged) = entry_of(&acquire, &curator.user_id, odd.id).await;
    assert_eq!(staged.len(), 2);
    assert!(staged.iter().all(|path| path.is_file()));
    assert!(entry.expires_at > Some(entry.created_at));
    // The job's folder stays while a file of it waits for a decision.
    let job_dir = PathBuf::from(&job.staging_dir);
    acquire.drops.sweep_stale().await.unwrap();
    assert!(job_dir.is_dir(), "a folder with a waiting upload was swept");
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };
    acquire
        .held
        .discard(&held_viewer, entry.id, None)
        .await
        .expect("discard");
    let now = job_now(&acquire.drops, &curator, &job.id).await;
    let odd = now
        .items
        .iter()
        .find(|item| item.id == odd.id)
        .expect("review item");
    assert_eq!(odd.status, DropItemStatus::Discarded);
    assert!(staged.iter().all(|path| !path.exists()));
    acquire.drops.sweep_stale().await.unwrap();
    assert!(!job_dir.exists(), "the job folder goes once nothing waits");

    // A better file tagged as another song never replaces the owned copy.
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-wrong",
        &[("Dummy/01 - Glory Box.flac", &impostor)],
    )
    .await;
    assert!(
        job.items
            .iter()
            .all(|item| item.status != DropItemStatus::Imported),
        "{:?}",
        job.items
    );
    assert!(
        shelf.join("0101 Mysterons.mp3").is_file(),
        "owned copy kept"
    );
    assert!(!shelf.join("0101 Mysterons.flac").exists());

    // A better copy replaces the library's; the old file goes to the bin.
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-2",
        &[("Dummy/01 - Mysterons.flac", &mysterons)],
    )
    .await;
    let upgrade = &job.items[0];
    assert_eq!(
        upgrade.status,
        DropItemStatus::Imported,
        "{:?}",
        upgrade.detail
    );
    assert!(
        upgrade
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("upgraded 1")),
        "{:?}",
        upgrade.detail
    );
    assert!(shelf.join("0101 Mysterons.flac").is_file());
    assert!(!shelf.join("0101 Mysterons.mp3").exists(), "recycled");
}

/// An upload whose discs hold files of the same name and whose tags name
/// two albums waits as one entry with every file: CD1/01.flac and
/// CD2/01.flac are two files, both kept on disk.
#[tokio::test]
async fn same_named_files_on_two_discs_both_wait() {
    let (_db, library, dir, auth) = bundles().await;
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let first = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 1);
    let second = tagged(&work, "flac_full_02.flac", "Something Else", "Roads", 1);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-discs",
        &[("Odds/CD1/01.flac", &first), ("Odds/CD2/01.flac", &second)],
    )
    .await;
    assert_eq!(job.items.len(), 1, "{:?}", job.items);
    assert_eq!(job.items[0].status, DropItemStatus::NeedsReview);
    let (entry, staged) = entry_of(&acquire, &curator.user_id, job.items[0].id).await;
    assert_eq!(entry.files.len(), 2, "{:?}", entry.files);
    assert!(staged.iter().all(|path| path.is_file()));
    acquire.drops.sweep_stale().await.unwrap();
    assert!(
        staged.iter().all(|path| path.is_file()),
        "a waiting file was swept"
    );
}

/// Files dropped without a folder whose tags name two albums wait. The held
/// entry keeps the album and artist most of their tags name, so its card
/// and Match search start from those rather than from the loose-files
/// unit's name.
#[tokio::test]
async fn an_unmatched_loose_upload_keeps_the_names_its_tags_give() {
    let (_db, library, dir, auth) = bundles().await;
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let glory = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 1);
    let roads = tagged(&work, "flac_full_02.flac", "Nothing Alike", "Roads", 2);
    let numb = tagged(&work, "flac_full_01.flac", "Something Else", "Numb", 3);
    let untitled_path = work.join("04-Untitled.flac");
    std::fs::copy(fixture("flac_full_02.flac"), &untitled_path).expect("copy fixture");
    save_tags(
        &untitled_path,
        &[
            TagEdit::new(TagField::Title, vec!["   ".to_owned()]),
            TagEdit::new(TagField::Artist, vec!["   ".to_owned()]),
            TagEdit::new(TagField::AlbumArtist, Vec::new()),
            TagEdit::new(TagField::Album, Vec::new()),
            TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("untagged save");
    let untitled = std::fs::read(&untitled_path).expect("read untitled copy");
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    // Bare files, not an archive or a folder: they form the loose-files unit.
    let incoming = acquire.drops.incoming_dir();
    std::fs::create_dir_all(&incoming).expect("incoming");
    let mut uploads = Vec::new();
    for (name, bytes) in [
        ("01 Glory Box.flac", &glory),
        ("02 Roads.flac", &roads),
        ("03 Numb.flac", &numb),
    ] {
        let upload = incoming.join(name);
        std::fs::write(&upload, bytes).expect("upload");
        uploads.push((name.to_owned(), upload));
    }
    let job = uploads_and_settle(&acquire, &curator, uploads).await;
    assert_eq!(job.status, DropJobStatus::Completed, "{:?}", job.error);
    let item = &job.items[0];
    assert_eq!(item.folder_name, LOOSE_UNIT_NAME);
    assert_eq!(
        item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        item.detail
    );
    assert_eq!(item.reason_code, Some(Reason::NoAlbumMatch));
    let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
    assert_eq!(entry.album_title.as_deref(), Some("Nothing Alike"));
    assert_eq!(entry.artist_name.as_deref(), Some("Portishead"));

    // Whole-item hold via MusicBrainz outage (wait_whole) preserves probed
    // tags, format, and duration, and trims whitespace-only tags to None.
    let acquire_down = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(DownReleases)),
        )),
    );
    let wait_job = drop_zip(
        &acquire_down,
        &curator,
        "wait-whole-outage",
        &[
            ("Odds/01 Glory Box.flac", &glory),
            ("Odds/04 Untitled.flac", &untitled),
        ],
    )
    .await;
    let wait_item = &wait_job.items[0];
    assert_eq!(
        wait_item.status,
        DropItemStatus::NeedsReview,
        "{wait_item:?}"
    );
    assert_eq!(wait_item.reason_code, Some(Reason::MusicbrainzUnavailable));
    let (wait_entry, _) = entry_of(&acquire_down, &curator.user_id, wait_item.id).await;
    assert_eq!(wait_entry.files.len(), 2, "{:?}", wait_entry.files);
    let glory_held = wait_entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Glory Box"))
        .expect("Glory Box held");
    assert_eq!(
        (
            glory_held.evidence_title.as_deref(),
            glory_held.evidence_artist.as_deref(),
            glory_held.evidence_score,
            glory_held.file_format.as_deref(),
        ),
        (Some("Glory Box"), Some("Portishead"), None, Some("flac")),
        "wait_whole preserves probed tags: {glory_held:?}"
    );
    assert!(
        glory_held.duration_seconds.is_some(),
        "wait_whole preserves probed duration: {glory_held:?}"
    );
    let untitled_held = wait_entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Untitled"))
        .expect("Untitled held");
    assert_eq!(
        (
            untitled_held.evidence_title.as_deref(),
            untitled_held.evidence_artist.as_deref(),
            untitled_held.evidence_score,
            untitled_held.file_format.as_deref(),
        ),
        (None, None, None, Some("flac")),
        "whitespace-only tags yield no evidence: {untitled_held:?}"
    );
    assert!(
        untitled_held.duration_seconds.is_some(),
        "wait_whole preserves probed duration on untagged file: {untitled_held:?}"
    );
}

/// An upload MusicBrainz cannot place goes into the library as a local-only
/// album: filed by its tags under the naming script, its bytes and tags as
/// they came, with no match and no flag, and offered to identification.
/// Nothing waits. The same upload again is held, told the library has it,
/// and the library keeps one album.
#[tokio::test]
async fn an_upload_nothing_identifies_goes_in_as_a_local_album() {
    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let glory = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 9);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-local",
        &[("Odds/09 Glory Box.flac", &glory)],
    )
    .await;
    let item = &job.items[0];
    assert_eq!(item.status, DropItemStatus::Imported, "{:?}", item.detail);
    assert_eq!(
        item.detail.as_deref(),
        Some("Imported 1 file as a local album, not matched yet.")
    );
    let placed = music.join("Portishead/Nothing Alike (1997)/0109 Glory Box.flac");
    assert_eq!(
        std::fs::read(&placed).expect("placed"),
        glory,
        "bytes and tags as they came"
    );
    let db = acquire.db.db();
    let drops: i64 = db.one(
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed' \
         AND ingest_source = 'drop'",
        [],
    );
    assert_eq!(drops, 1, "indexed as a drop");
    let identities: i64 = db.one("SELECT COUNT(*) FROM local_album_external_identities", []);
    let flags: i64 = db.one("SELECT COUNT(*) FROM library_album_match_state", []);
    assert_eq!((identities, flags), (0, 0), "no match and no flag");
    let jobs: Vec<String> = db.column("SELECT kind || ':' || state FROM library_identify_jobs", []);
    assert_eq!(jobs, vec!["automatic:queued".to_owned()]);
    let held = acquire
        .held
        .list(
            &HeldViewer {
                user_id: curator.user_id.clone(),
                admin: false,
            },
            None,
            None,
            false,
        )
        .await
        .expect("held list");
    assert!(held.is_empty(), "nothing waits: {held:?}");

    let again = drop_zip(
        &acquire,
        &curator,
        "upload-again",
        &[("Odds/09 Glory Box.flac", &glory)],
    )
    .await;
    let twin = &again.items[0];
    assert_eq!(twin.status, DropItemStatus::NeedsReview);
    assert_eq!(twin.reason_code, Some(Reason::NoAlbumMatch));
    assert!(
        twin.detail.as_deref().is_some_and(
            |detail| detail.contains("Your library already has Nothing Alike by Portishead.")
        ),
        "{:?}",
        twin.detail
    );
    let albums: i64 = db.one(
        "SELECT COUNT(*) FROM local_albums WHERE has_indexed_track = 1",
        [],
    );
    assert_eq!(albums, 1, "the library keeps one album");
}

/// An upload that matches one album but also holds a song tagged with
/// another goes in as both albums: the song is not filed beside the match as
/// an extra, while a bonus track of the album still is. Folder-level sidecars
/// stay out of split albums and are cleaned with staging once the job closes,
/// untagged leftovers inside an `Artist - Album` folder stay held even on
/// Held Retry, held Match/Retry/Import on split upload items never steal
/// shared sidecars, and unsplit zips with same-leaf subfolders keep their own
/// sidecars.
#[tokio::test]
async fn an_upload_of_two_albums_files_each_under_its_own() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    const THIRD_GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000031";
    const THIRD_RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000032";
    const ROSELAND_GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000041";
    const ROSELAND_RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000042";

    struct SearchAndEditions(Vec<Release>);
    impl ReleaseSource for SearchAndEditions {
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

        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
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
            let in_group = |release: &&Release| {
                query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| group.eq_ignore_ascii_case(&release.release_group_id))
            };
            let total = self.0.iter().filter(in_group).count() as u64;
            let items = self
                .0
                .iter()
                .filter(in_group)
                .skip(query.offset as usize)
                .take(query.limit as usize)
                .map(|release| Edition {
                    release_mbid: release.id.clone(),
                    release_group_mbid: release.release_group_id.clone(),
                    title: release.title.clone(),
                    disc_count: 1,
                    track_count: release.tracks.len() as u32,
                    score: 100,
                    ..Edition::default()
                })
                .collect();
            Box::pin(async move {
                Ok(EditionPage {
                    items,
                    total,
                    offset: u64::from(query.offset),
                })
            })
        }
    }

    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let song = |fixture, album, title, track| tagged(&work, fixture, album, title, track);
    let untagged = |fixture_name: &str, out_name: &str| {
        let path = work.join(out_name);
        std::fs::copy(fixture(fixture_name), &path).expect("copy fixture");
        save_tags(
            &path,
            &[
                TagEdit::new(TagField::Title, Vec::new()),
                TagEdit::new(TagField::Artist, Vec::new()),
                TagEdit::new(TagField::AlbumArtist, Vec::new()),
                TagEdit::new(TagField::Album, Vec::new()),
                TagEdit::new(TagField::TrackNumber, Vec::new()),
                TagEdit::new(TagField::DiscNumber, Vec::new()),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            ],
        )
        .expect("untagged save");
        std::fs::read(&path).expect("read untagged")
    };

    let dummy_release = release(&["Mysterons", "Sour Times"], &[None, None]);
    let mut third_release = release(&["Silence"], &[None]);
    third_release.id = THIRD_RELEASE.to_owned();
    third_release.release_group_id = THIRD_GROUP.to_owned();
    third_release.title = "Third".to_owned();
    third_release.tracks[0].id = "7d0b7a1e-0000-4000-8000-000000000301".to_owned();
    third_release.tracks[0].recording_id = "7d0b7a1e-0000-4000-8000-000000000401".to_owned();
    let mut roseland_release = release(&["All Mine", "Over"], &[None, None]);
    roseland_release.id = ROSELAND_RELEASE.to_owned();
    roseland_release.release_group_id = ROSELAND_GROUP.to_owned();
    roseland_release.title = "Roseland".to_owned();
    roseland_release.tracks[0].id = "7d0b7a1e-0000-4000-8000-000000000501".to_owned();
    roseland_release.tracks[0].recording_id = "7d0b7a1e-0000-4000-8000-000000000601".to_owned();
    roseland_release.tracks[1].id = "7d0b7a1e-0000-4000-8000-000000000502".to_owned();
    roseland_release.tracks[1].recording_id = "7d0b7a1e-0000-4000-8000-000000000602".to_owned();

    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(SearchAndEditions(vec![
                dummy_release,
                third_release,
                roseland_release,
            ]))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };
    let switch = |on: bool| {
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        library.core.refresh_registry();
    };

    // 1. Mixed upload with folder-level cover.jpg: both albums land separately,
    //    neither steals Bought/cover.jpg, and staging (with cover.jpg) is removed
    //    immediately when the job completes.
    let files = [
        song("flac_full_01.flac", "Dummy", "Mysterons", 1),
        song("flac_full_02.flac", "Dummy", "Sour Times", 2),
        song("flac_full_01.flac", "Dummy", "Hidden Track", 3),
        song("flac_full_02.flac", "Nothing Alike", "Glory Box", 9),
    ];
    let cover_bytes = b"shared-folder-cover".to_vec();
    let entries = [
        ("Bought/1.flac", &files[0]),
        ("Bought/2.flac", &files[1]),
        ("Bought/3.flac", &files[2]),
        ("Bought/4.flac", &files[3]),
        ("Bought/cover.jpg", &cover_bytes),
    ];
    let job = drop_zip(&acquire, &curator, "upload-two-albums", &entries).await;
    let went_in: Vec<_> = job.items.iter().map(|item| item.status).collect();
    assert_eq!(went_in, [DropItemStatus::Imported; 2], "{:?}", job.items);

    let shelf = music.join("Portishead");
    for placed in [
        "Dummy/0101 Mysterons.flac",
        "Dummy/0102 Sour Times.flac",
        "Dummy/0103 Hidden Track.flac",
        "Nothing Alike (1997)/0109 Glory Box.flac",
    ] {
        assert!(shelf.join(placed).is_file(), "{placed}");
    }
    assert!(
        !shelf.join("Dummy/cover.jpg").exists(),
        "split upload album 1 must not steal Bought/cover.jpg"
    );
    assert!(
        !shelf.join("Nothing Alike (1997)/cover.jpg").exists(),
        "split upload album 2 must not steal Bought/cover.jpg"
    );
    assert!(
        !Path::new(&job.staging_dir).exists(),
        "staging dir (including skipped Bought/cover.jpg) must be removed once the job finishes"
    );

    // 2. Mixed upload inside an `Artist - Album` folder naming a non-existent album
    //    (`Portishead - Unreleased Mix`) holding matched Dummy, a twin tagged album
    //    (held for review), an untagged leftover, and cover.jpg:
    //    - untagged leftover stays held (never filed local-only under parent folder)
    //      initially AND across Held Retry;
    //    - Held Match on the held tagged split item does not steal cover.jpg;
    //    - discarding the last held item removes staging (including cover.jpg) immediately.
    let mystery = untagged("flac_full_01.flac", "mystery-untagged.flac");
    let mixed_job = drop_zip(
        &acquire,
        &curator,
        "upload-artist-album-mixed",
        &[
            ("Portishead - Unreleased Mix/01 Mysterons.flac", &files[0]),
            ("Portishead - Unreleased Mix/02 Sour Times.flac", &files[1]),
            ("Portishead - Unreleased Mix/03 Glory Box.flac", &files[3]),
            ("Portishead - Unreleased Mix/04 Mystery.flac", &mystery),
            ("Portishead - Unreleased Mix/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    assert_eq!(mixed_job.items.len(), 3, "{:?}", mixed_job.items);
    let untagged_item = mixed_job
        .items
        .iter()
        .find(|item| item.folder_name == LOOSE_UNIT_NAME)
        .unwrap_or_else(|| {
            panic!(
                "untagged leftover must persist LOOSE_UNIT_NAME: {:?}",
                mixed_job.items
            )
        });
    assert_eq!(
        untagged_item.status,
        DropItemStatus::NeedsReview,
        "untagged leftover must wait for review: {untagged_item:?}"
    );
    assert_eq!(untagged_item.reason_code, Some(Reason::NoAlbumMatch));

    let twin_item = mixed_job
        .items
        .iter()
        .find(|item| item.status == DropItemStatus::NeedsReview && item.id != untagged_item.id)
        .unwrap_or_else(|| panic!("tagged twin part waits in Held: {:?}", mixed_job.items));
    assert_eq!(twin_item.folder_name, "Portishead - Unreleased Mix");

    let mixed_staging = PathBuf::from(&mixed_job.staging_dir);
    assert!(
        mixed_staging.is_dir(),
        "staging dir stays while split items wait in Held"
    );

    // Force a Held Retry (`retry_entry` via `tend`) on the untagged leftover:
    // it must stay held instead of inheriting `Portishead - Unreleased Mix` as local-only.
    let (untagged_entry, _) = entry_of(&acquire, &curator.user_id, untagged_item.id).await;
    let untagged_entry_id = untagged_entry.id;
    acquire
        .db
        .write("test.reset_untagged_look", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET retry_tries = 0, retry_at = NULL WHERE id = ?1",
                rusqlite::params![untagged_entry_id],
            )?;
            tx.execute(
                "UPDATE acquire_held_files SET reason_detail = NULL WHERE entry_id = ?1",
                rusqlite::params![untagged_entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("reset look");
    acquire.held.tend().await;
    let after_retry = job_now(&acquire.drops, &curator, &mixed_job.id).await;
    let untagged_after = after_retry
        .items
        .iter()
        .find(|item| item.id == untagged_item.id)
        .expect("untagged item");
    assert_eq!(
        untagged_after.status,
        DropItemStatus::NeedsReview,
        "Held Retry on untagged leftover must stay held, never file local-only: {untagged_after:?}"
    );
    assert_eq!(
        untagged_after.album_title, None,
        "untagged leftover must not inherit parent album name: {untagged_after:?}"
    );
    assert_eq!(
        untagged_after.artist_name, None,
        "untagged leftover must not inherit parent artist name: {untagged_after:?}"
    );
    assert!(
        !shelf.join("Unreleased Mix").exists()
            && !files_under(&shelf)
                .iter()
                .any(|path| path.to_string_lossy().contains("Unreleased Mix")),
        "Held Retry must not file untagged leftover under Portishead/Unreleased Mix: {:?}",
        files_under(&shelf)
    );

    // Held Match on the held tagged split item (`twin_item`, whose folder_name is
    // `Portishead - Unreleased Mix`, not `Loose tracks`) must NOT steal cover.jpg.
    let (twin_entry, _) = entry_of(&acquire, &curator.user_id, twin_item.id).await;
    let matched = acquire
        .held
        .match_album(
            &held_viewer,
            twin_entry.id,
            THIRD_GROUP,
            None,
            &curator.user_id,
        )
        .await
        .expect("match split upload item");
    assert_eq!(matched.imported, 1, "{matched:?}");
    let third_files = files_under(&shelf.join("Third"));
    assert!(
        third_files
            .iter()
            .any(|path| path.extension().and_then(|ext| ext.to_str()) == Some("flac")),
        "matched split upload item lands on Third: {third_files:?}"
    );
    assert!(
        !shelf.join("Third/cover.jpg").exists(),
        "Held Match on a split upload item must not steal Portishead - Unreleased Mix/cover.jpg"
    );
    assert!(
        mixed_staging.is_dir(),
        "staging dir still stays while untagged leftover waits in Held"
    );

    // Discarding the last held item removes staging (and leftover cover.jpg) immediately.
    acquire
        .held
        .discard(&held_viewer, untagged_entry_id, None)
        .await
        .expect("discard last held split item");
    assert!(
        !mixed_staging.exists(),
        "staging dir (with leftover cover.jpg) must be removed immediately after last held item is discarded"
    );

    // 3. Held Retry (`retry_entry`) AND paired Held Import (`place_group`) on split
    //    upload items must not steal cover.jpg, and staging cleans up when resolved.
    let all_mine = song("flac_full_01.flac", "Roseland", "All Mine", 1);
    let over = song("flac_full_02.flac", "Roseland", "Over", 2);
    let solo_local = song("flac_full_01.flac", "Private Sessions", "Wandering Star", 1);
    switch(false);
    let retry_job = drop_zip(
        &acquire,
        &curator,
        "upload-split-held-retry",
        &[
            ("Crate/01 All Mine.flac", &all_mine),
            ("Crate/02 Over.flac", &over),
            ("Crate/03 Wandering Star.flac", &solo_local),
            ("Crate/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    assert_eq!(retry_job.items.len(), 2, "{:?}", retry_job.items);
    let retry_local_item = retry_job
        .items
        .iter()
        .find(|item| item.album_title.as_deref() == Some("Private Sessions"))
        .unwrap_or_else(|| {
            panic!(
                "local split part held while library off: {:?}",
                retry_job.items
            )
        });
    let retry_roseland_item = retry_job
        .items
        .iter()
        .find(|item| item.id != retry_local_item.id)
        .expect("roseland split part");
    let (retry_local_entry, _) = entry_of(&acquire, &curator.user_id, retry_local_item.id).await;
    let (retry_roseland_entry, _) =
        entry_of(&acquire, &curator.user_id, retry_roseland_item.id).await;
    assert_eq!(retry_local_entry.files[0].reason, Reason::LibraryOff);
    assert_eq!(retry_roseland_entry.files[0].reason, Reason::LibraryOff);
    assert!(
        retry_roseland_entry
            .files
            .iter()
            .all(|file| file.is_paired()),
        "Roseland split part files must be paired so import routes through place_group"
    );

    switch(true);
    let retried_local = acquire
        .held
        .import(&held_viewer, retry_local_entry.id, None, &curator.user_id)
        .await
        .expect("manual Retry on split local-only item");
    assert_eq!(retried_local.imported, 1, "{retried_local:?}");
    assert!(
        shelf
            .join("Private Sessions (1997)/0101 Wandering Star.flac")
            .is_file()
    );
    assert!(
        !shelf.join("Private Sessions (1997)/cover.jpg").exists(),
        "Held Retry on split upload item must not steal Crate/cover.jpg"
    );

    // Paired Held Import (`recheck_exec.rs::place_group`) on the Roseland split part
    // imports both tracks without stealing Crate/cover.jpg, and resolving the last
    // held item removes staging (including leftover Crate/cover.jpg) immediately.
    let imported_roseland = acquire
        .held
        .import(
            &held_viewer,
            retry_roseland_entry.id,
            None,
            &curator.user_id,
        )
        .await
        .expect("paired Held Import on Roseland split part");
    assert_eq!(imported_roseland.imported, 2, "{imported_roseland:?}");
    assert!(shelf.join("Roseland/0101 All Mine.flac").is_file());
    assert!(shelf.join("Roseland/0102 Over.flac").is_file());
    assert!(
        !shelf.join("Roseland/cover.jpg").exists(),
        "Held Import on split upload item must not steal Crate/cover.jpg"
    );
    assert!(
        !Path::new(&retry_job.staging_dir).exists(),
        "staging dir (with leftover Crate/cover.jpg) must be removed once all held items settle"
    );

    // 4. Unsplit zip with two same-leaf subfolders (`ArtistA/Greatest Hits` and
    //    `ArtistB/Greatest Hits`) must NOT falsely collide on `folder_name` during
    //    Held Retry: each album keeps and imports its own cover.jpg.
    let gh_a = {
        let p = work.join("gh-a.flac");
        std::fs::copy(fixture("flac_full_01.flac"), &p).expect("copy");
        save_tags(
            &p,
            &[
                TagEdit::new(TagField::Title, vec!["Song A".to_owned()]),
                TagEdit::new(TagField::Artist, vec!["ArtistA".to_owned()]),
                TagEdit::new(TagField::AlbumArtist, vec!["ArtistA".to_owned()]),
                TagEdit::new(TagField::Album, vec!["Greatest Hits".to_owned()]),
                TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
                TagEdit::new(TagField::DiscNumber, vec!["1".to_owned()]),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            ],
        )
        .expect("tags");
        std::fs::read(&p).expect("read")
    };
    let gh_b = {
        let p = work.join("gh-b.flac");
        std::fs::copy(fixture("flac_full_02.flac"), &p).expect("copy");
        save_tags(
            &p,
            &[
                TagEdit::new(TagField::Title, vec!["Song B".to_owned()]),
                TagEdit::new(TagField::Artist, vec!["ArtistB".to_owned()]),
                TagEdit::new(TagField::AlbumArtist, vec!["ArtistB".to_owned()]),
                TagEdit::new(TagField::Album, vec!["Greatest Hits".to_owned()]),
                TagEdit::new(TagField::TrackNumber, vec!["1".to_owned()]),
                TagEdit::new(TagField::DiscNumber, vec!["1".to_owned()]),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            ],
        )
        .expect("tags");
        std::fs::read(&p).expect("read")
    };
    let cover_a = b"artist-a-cover".to_vec();
    let cover_b = b"artist-b-cover".to_vec();
    switch(false);
    let same_leaf_job = drop_zip(
        &acquire,
        &curator,
        "upload-same-leaf",
        &[
            ("ArtistA/Greatest Hits/01 Song A.flac", &gh_a),
            ("ArtistA/Greatest Hits/cover.jpg", &cover_a),
            ("ArtistB/Greatest Hits/01 Song B.flac", &gh_b),
            ("ArtistB/Greatest Hits/cover.jpg", &cover_b),
        ],
    )
    .await;
    assert_eq!(same_leaf_job.items.len(), 2, "{:?}", same_leaf_job.items);
    assert!(
        same_leaf_job
            .items
            .iter()
            .all(|item| item.folder_name == "Greatest Hits"),
        "both unsplit items share leaf folder_name: {:?}",
        same_leaf_job.items
    );
    switch(true);
    acquire.held.tend().await;
    assert_eq!(
        std::fs::read(music.join("ArtistA/Greatest Hits (1997)/cover.jpg"))
            .expect("ArtistA cover carried on Held Retry"),
        cover_a
    );
    assert_eq!(
        std::fs::read(music.join("ArtistB/Greatest Hits (1997)/cover.jpg"))
            .expect("ArtistB cover carried on Held Retry"),
        cover_b
    );
    assert!(
        !Path::new(&same_leaf_job.staging_dir).exists(),
        "same-leaf staging dir removed once both items settle"
    );
}

/// Mixed-upload split hardening:
/// - sample clips in a split upload are held as `Reason::Samples` (not marked
///   `Failed / Corrupt`), while unreadable files are dropped without creating a
///   spurious `Failed` item;
/// - in a 2-part split where part 1 settles `Imported` and part 2 stays held,
///   matching part 2 does not steal `cover.jpg` (proving settled upload
///   `staging_paths` retention);
/// - vanishing a held upload file (`on_disk` -> `held.vanished`) and finishing
///   a cut-off held upload (`finish_cut_off`) both clean closed staging dirs
///   (including leftover sidecars) immediately.
#[tokio::test]
async fn mixed_upload_samples_unreadable_and_vanished_cutoff_staging_cleanup() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    const EXTRA_GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000051";
    const EXTRA_RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000052";
    const VANISH_GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000061";
    const VANISH_RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000062";
    const CUTOFF_GROUP: &str = "7d0b7a1e-0000-4000-8000-000000000071";
    const CUTOFF_RELEASE: &str = "7d0b7a1e-0000-4000-8000-000000000072";

    struct MultiRelease(Vec<Release>);
    impl ReleaseSource for MultiRelease {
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

        fn release<'a>(
            &'a self,
            mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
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
            let in_group = |release: &&Release| {
                query
                    .release_group_mbid
                    .as_deref()
                    .is_some_and(|group| group.eq_ignore_ascii_case(&release.release_group_id))
            };
            let total = self.0.iter().filter(in_group).count() as u64;
            let items = self
                .0
                .iter()
                .filter(in_group)
                .skip(query.offset as usize)
                .take(query.limit as usize)
                .map(|release| Edition {
                    release_mbid: release.id.clone(),
                    release_group_mbid: release.release_group_id.clone(),
                    title: release.title.clone(),
                    disc_count: 1,
                    track_count: release.tracks.len() as u32,
                    score: 100,
                    ..Edition::default()
                })
                .collect();
            Box::pin(async move {
                Ok(EditionPage {
                    items,
                    total,
                    offset: u64::from(query.offset),
                })
            })
        }
    }

    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let song = |fixture, album, title, track| tagged(&work, fixture, album, title, track);

    let dummy_release = release(&["Mysterons", "Sour Times"], &[None, None]);
    let mut extra_release = release(&["Half Day Closing"], &[None]);
    extra_release.id = EXTRA_RELEASE.to_owned();
    extra_release.release_group_id = EXTRA_GROUP.to_owned();
    extra_release.title = "Extra Match".to_owned();
    extra_release.tracks[0].id = "7d0b7a1e-0000-4000-8000-000000000701".to_owned();
    extra_release.tracks[0].recording_id = "7d0b7a1e-0000-4000-8000-000000000801".to_owned();
    let mut vanish_release = release(&["Silence", "Hunter"], &[None, None]);
    vanish_release.id = VANISH_RELEASE.to_owned();
    vanish_release.release_group_id = VANISH_GROUP.to_owned();
    vanish_release.title = "Vanish Album".to_owned();
    vanish_release.tracks[0].id = "7d0b7a1e-0000-4000-8000-000000000901".to_owned();
    vanish_release.tracks[0].recording_id = "7d0b7a1e-0000-4000-8000-000000000951".to_owned();
    vanish_release.tracks[1].id = "7d0b7a1e-0000-4000-8000-000000000902".to_owned();
    vanish_release.tracks[1].recording_id = "7d0b7a1e-0000-4000-8000-000000000952".to_owned();
    let mut cutoff_release = release(&["All Mine"], &[None]);
    cutoff_release.id = CUTOFF_RELEASE.to_owned();
    cutoff_release.release_group_id = CUTOFF_GROUP.to_owned();
    cutoff_release.title = "CutOff Album".to_owned();
    cutoff_release.tracks[0].id = "7d0b7a1e-0000-4000-8000-000000000961".to_owned();
    cutoff_release.tracks[0].recording_id = "7d0b7a1e-0000-4000-8000-000000000971".to_owned();

    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(MultiRelease(vec![
                dummy_release,
                extra_release,
                vanish_release,
                cutoff_release,
            ]))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };
    let switch = |on: bool| {
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        library.core.refresh_registry();
    };

    let mysterons = song("flac_full_01.flac", "Dummy", "Mysterons", 1);
    let sour_times = song("flac_full_02.flac", "Dummy", "Sour Times", 2);
    let glory_box = song("flac_full_01.flac", "Nothing Alike", "Glory Box", 1);
    let roads = song("flac_full_02.flac", "Twin Side", "Roads", 1);
    let corrupt_bytes = b"not-a-valid-flac-file".to_vec();
    let cover_bytes = b"split-cover-bytes".to_vec();

    // 1. 2-part split where part 1 settles `Imported` (0 holds) and part 2 stays
    //    held (`Twin Side` already in library): matching part 2 must NOT steal
    //    `cover.jpg` because part 1 retained its `staging_paths`.
    let pre_job = drop_zip(
        &acquire,
        &curator,
        "seed-twin-side",
        &[("Twin Side/01 Roads.flac", &roads)],
    )
    .await;
    assert_eq!(pre_job.items[0].status, DropItemStatus::Imported);

    let two_part_job = drop_zip(
        &acquire,
        &curator,
        "two-part-settled-first",
        &[
            ("Bundle/01 Mysterons.flac", &mysterons),
            ("Bundle/02 Sour Times.flac", &sour_times),
            ("Bundle/03 Roads.flac", &roads),
            ("Bundle/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    assert_eq!(two_part_job.items.len(), 2, "{:?}", two_part_job.items);
    let imported_part = two_part_job
        .items
        .iter()
        .find(|item| item.status == DropItemStatus::Imported)
        .unwrap_or_else(|| panic!("part 1 must settle Imported: {:?}", two_part_job.items));
    let held_part = two_part_job
        .items
        .iter()
        .find(|item| item.status == DropItemStatus::NeedsReview)
        .unwrap_or_else(|| panic!("part 2 must stay NeedsReview: {:?}", two_part_job.items));
    assert_ne!(imported_part.id, held_part.id);
    assert!(
        !music.join("Portishead/Dummy/cover.jpg").exists(),
        "part 1 must not steal Bundle/cover.jpg"
    );
    let (held_part_entry, _) = entry_of(&acquire, &curator.user_id, held_part.id).await;
    let matched_part2 = acquire
        .held
        .match_album(
            &held_viewer,
            held_part_entry.id,
            EXTRA_GROUP,
            None,
            &curator.user_id,
        )
        .await
        .expect("match part 2");
    assert_eq!(matched_part2.imported, 1, "{matched_part2:?}");
    assert!(
        !music.join("Portishead/Extra Match/cover.jpg").exists(),
        "matching part 2 after part 1 settled Imported must not steal Bundle/cover.jpg"
    );
    assert!(
        !Path::new(&two_part_job.staging_dir).exists(),
        "two-part split staging dir removed immediately after part 2 settles"
    );

    // 2. Mixed upload with a sample clip AND an unreadable file:
    //    - tagged albums split and settle;
    //    - corrupt file is dropped (no Failed/Corrupt item);
    //    - sample clip is held with Reason::Samples (not Failed/Corrupt or deleted);
    //    - discarding the sample removes staging immediately.
    let sample_job = drop_zip(
        &acquire,
        &curator,
        "mixed-sample-and-corrupt",
        &[
            ("Mixed/01 Mysterons.flac", &mysterons),
            ("Mixed/02 Sour Times.flac", &sour_times),
            ("Mixed/03 Glory Box.flac", &glory_box),
            ("Mixed/04-sample.flac", &mysterons),
            ("Mixed/05-corrupt.flac", &corrupt_bytes),
            ("Mixed/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    assert_eq!(
        sample_job.items.len(),
        3,
        "expected 2 album items + 1 sample item (corrupt dropped): {:?}",
        sample_job.items
    );
    assert!(
        sample_job
            .items
            .iter()
            .all(|item| item.status != DropItemStatus::Failed),
        "unreadable file must not produce a Failed item: {:?}",
        sample_job.items
    );
    let sample_item = sample_job
        .items
        .iter()
        .find(|item| item.folder_name == LOOSE_UNIT_NAME)
        .unwrap_or_else(|| panic!("sample part missing: {:?}", sample_job.items));
    assert_eq!(
        sample_item.status,
        DropItemStatus::NeedsReview,
        "sample must be held for review: {sample_item:?}"
    );
    assert_eq!(sample_item.reason_code, Some(Reason::Samples));
    let (sample_entry, sample_paths) = entry_of(&acquire, &curator.user_id, sample_item.id).await;
    assert_eq!(sample_entry.files.len(), 1, "{:?}", sample_entry.files);
    assert_eq!(sample_entry.files[0].reason, Reason::Samples);
    assert!(
        sample_paths[0].is_file(),
        "sample file must stay on disk while held"
    );
    acquire
        .held
        .discard(&held_viewer, sample_entry.id, None)
        .await
        .expect("discard sample");
    assert!(
        !Path::new(&sample_job.staging_dir).exists(),
        "staging dir removed once sample is discarded"
    );

    // 2b. Mixed upload with ONLY an unreadable extra (no sample, no untagged audio):
    //     only the 2 tagged album items exist (no spurious 3rd Failed item), and
    //     staging cleans up immediately.
    let another_local = song("flac_full_02.flac", "Clean Local", "Numb", 1);
    let corrupt_only_job = drop_zip(
        &acquire,
        &curator,
        "mixed-corrupt-only",
        &[
            ("CorruptMix/01 Mysterons.flac", &mysterons),
            ("CorruptMix/02 Sour Times.flac", &sour_times),
            ("CorruptMix/03 Numb.flac", &another_local),
            ("CorruptMix/04-broken.flac", &corrupt_bytes),
        ],
    )
    .await;
    assert_eq!(
        corrupt_only_job.items.len(),
        2,
        "corrupt-only extra must not create a 3rd item: {:?}",
        corrupt_only_job.items
    );
    assert!(
        !Path::new(&corrupt_only_job.staging_dir).exists(),
        "staging dir removed when corrupt-only split upload closes"
    );

    // 3. `bulk.rs::on_disk` (`held.vanished`): when the last held upload file
    //    vanishes from disk, triggering Import resolves the entry and removes
    //    the closed staging dir (including leftover cover.jpg) immediately.
    let vanish_1 = song("flac_full_01.flac", "Vanish Album", "Silence", 1);
    let vanish_2 = song("flac_full_02.flac", "Vanish Album", "Hunter", 2);
    switch(false);
    let vanished_job = drop_zip(
        &acquire,
        &curator,
        "vanished-upload",
        &[
            ("Vanish/01 Silence.flac", &vanish_1),
            ("Vanish/02 Hunter.flac", &vanish_2),
            ("Vanish/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    switch(true);
    let vanished_item = &vanished_job.items[0];
    let (vanished_entry, vanished_paths) =
        entry_of(&acquire, &curator.user_id, vanished_item.id).await;
    assert!(vanished_entry.files.iter().all(|file| file.is_paired()));
    for path in &vanished_paths {
        std::fs::remove_file(path).expect("remove audio to simulate vanished held file");
    }
    let vanished_staging = PathBuf::from(&vanished_job.staging_dir);
    assert!(
        vanished_staging.is_dir(),
        "staging dir still holds cover.jpg before vanished check"
    );
    let first_id = vanished_entry.files[0].id;
    let second_id = vanished_entry.files[1].id;
    let _ = acquire
        .held
        .import(
            &held_viewer,
            vanished_entry.id,
            Some(vec![first_id]),
            &curator.user_id,
        )
        .await;
    assert!(
        vanished_staging.is_dir(),
        "staging dir stays while second held file is still open"
    );
    let _ = acquire
        .held
        .import(
            &held_viewer,
            vanished_entry.id,
            Some(vec![second_id]),
            &curator.user_id,
        )
        .await;
    assert!(
        !vanished_staging.exists(),
        "vanishing the last held file must tidy closed upload staging (including cover.jpg) immediately"
    );

    // 4. `tend.rs::finish_cut_off`: finishing a cut-off upload held action
    //    cleans the closed staging dir (including leftover cover.jpg) immediately.
    let cutoff_track = song("flac_full_01.flac", "CutOff Album", "All Mine", 1);
    switch(false);
    let cutoff_job = drop_zip(
        &acquire,
        &curator,
        "cutoff-upload",
        &[
            ("CutOff/01 All Mine.flac", &cutoff_track),
            ("CutOff/cover.jpg", &cover_bytes),
        ],
    )
    .await;
    switch(true);
    let cutoff_item = &cutoff_job.items[0];
    let (cutoff_entry, cutoff_paths) = entry_of(&acquire, &curator.user_id, cutoff_item.id).await;
    let cutoff_entry_id = cutoff_entry.id;
    // Remove the staged audio and mark the entry `placing` as if a restart cut off
    // a held action after the file left staging.
    for path in &cutoff_paths {
        std::fs::remove_file(path).expect("remove audio for cut-off recovery");
    }
    acquire
        .db
        .write("test.seed_cutoff_placing", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET state = 'placing' WHERE id = ?1",
                rusqlite::params![cutoff_entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("mark placing");
    let cutoff_staging = PathBuf::from(&cutoff_job.staging_dir);
    assert!(
        cutoff_staging.is_dir(),
        "staging dir still holds cover.jpg before finish_cut_off"
    );
    acquire.held.recover().await;
    acquire.held.tend().await;
    assert!(
        !cutoff_staging.exists(),
        "finish_cut_off resolving the last held entry must tidy closed upload staging (including cover.jpg) immediately"
    );
}

/// A release source that always reports MusicBrainz unavailable.
struct DownReleases;

impl ReleaseSource for DownReleases {
    fn search<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Err(SourceError("simulated outage".to_owned())) })
    }

    fn release<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        Box::pin(async { Err(SourceError("simulated outage".to_owned())) })
    }

    fn canonical_recording<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        Box::pin(async { Err(SourceError("simulated outage".to_owned())) })
    }
}

/// A release source that counts the calls reaching it.
struct Counted {
    inner: FixedReleases,
    calls: std::sync::atomic::AtomicUsize,
}

impl Counted {
    fn count(&self) {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ReleaseSource for Counted {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.count();
        self.inner.search(title, artist)
    }

    fn release<'a>(&'a self, mbid: &'a str) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.count();
        self.inner.release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.count();
        self.inner.canonical_recording(mbid)
    }
}

/// An upload held before local-only albums existed, because no album
/// could be told, gets one look by the held loop: once the album it
/// duplicated is gone, it goes in as a local-only album with no
/// MusicBrainz call, and one that stays held is not looked at again. A
/// twin the local-only rule held stays held after that album is gone, even
/// one held before such holds were marked, and a paired no-album-match
/// file in an entry retried for another reason is not placed.
#[tokio::test]
async fn an_old_unmatched_upload_gets_one_look_and_a_twin_none() {
    use std::sync::atomic::Ordering;

    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let glory = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 9);
    let source = Arc::new(Counted {
        inner: one_release(release(&["Mysterons"], &[None])),
        calls: 0.into(),
    });
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(source.clone()),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let files = [("Odds/09 Glory Box.flac", &glory)];
    let first = drop_zip(&acquire, &curator, "first", &files).await;
    assert_eq!(first.items[0].status, DropItemStatus::Imported);
    let mut twins = Vec::new();
    for name in ["twin", "old", "again", "paired"] {
        let job = drop_zip(&acquire, &curator, name, &files).await;
        assert_eq!(job.items[0].reason_code, Some(Reason::NoAlbumMatch));
        twins.push(job);
    }
    let [twin, old, again, paired] = twins.as_slice() else {
        unreachable!("four uploads");
    };
    let db = acquire.db.db();
    // The twin was held before such holds were marked; the old ones before
    // local-only albums, with no detail.
    db.run_sql(&format!(
        "UPDATE acquire_held_entries SET retry_tries = 0 WHERE drop_item_id IN ({}, {}, {}); \
         UPDATE acquire_held_files SET reason_detail = NULL WHERE entry_id IN \
         (SELECT id FROM acquire_held_entries WHERE drop_item_id IN ({}, {}))",
        twin.items[0].id, old.items[0].id, again.items[0].id, old.items[0].id, again.items[0].id
    ))
    .expect("old holds");
    let (entry, _) = entry_of(&acquire, &curator.user_id, paired.items[0].id).await;
    let file = entry.files[0].id;
    db.run_sql(&format!(
        "UPDATE acquire_held_files SET release_track_mbid = '7d0b7a1e-0000-4000-8000-000000000100', \
         recording_mbid = '7d0b7a1e-0000-4000-8000-000000000200' WHERE id = {file}; \
         UPDATE acquire_held_entries SET retry_tries = 0 WHERE id = {entry}; \
         INSERT INTO acquire_held_files (entry_id, root, path, original_name, release_track_mbid, \
         recording_mbid, source, reason, state, created_at) VALUES ({entry}, 'drop', \
         'gone/missing.flac', 'missing.flac', '7d0b7a1e-0000-4000-8000-000000000100', \
         '7d0b7a1e-0000-4000-8000-000000000200', 'upload', 'library_off', 'held', 0)",
        entry = entry.id
    ))
    .expect("a paired file beside one retried by itself");

    let placed = music.join("Portishead/Nothing Alike (1997)/0109 Glory Box.flac");
    let album: String = db.one(
        "SELECT id FROM local_albums WHERE has_indexed_track = 1",
        [],
    );
    droppedneedle_library::removal::Mutations::new(&library)
        .remove_album(&album, true, true, "u-curator")
        .expect("the album the twins duplicate is removed");
    assert!(!placed.exists(), "its file went to the recycle bin");
    let calls = source.calls.load(Ordering::SeqCst);
    acquire.held.tend().await;

    assert!(
        placed.is_file(),
        "the old hold went in: {:?}",
        files_under(&music)
    );
    let status = |job: &JobRecord| {
        let id = job.id.clone();
        let (drops, curator) = (&acquire.drops, &curator);
        async move { job_now(drops, curator, &id).await.items[0].status }
    };
    assert_eq!(status(old).await, DropItemStatus::Imported);
    assert_eq!(
        source.calls.load(Ordering::SeqCst),
        calls,
        "no MusicBrainz call"
    );
    assert_eq!(
        status(twin).await,
        DropItemStatus::NeedsReview,
        "the twin stays held"
    );
    assert_eq!(
        status(again).await,
        DropItemStatus::NeedsReview,
        "the old hold the new album duplicates stays held"
    );
    let (entry, _) = entry_of(&acquire, &curator.user_id, paired.items[0].id).await;
    let kept = entry
        .files
        .iter()
        .find(|held| held.id == file)
        .expect("the paired file stays held");
    assert_eq!(kept.reason, Reason::NoAlbumMatch);

    let looked = format!(
        "SELECT e.retry_tries || ':' || COALESCE(e.retry_at, '') || ':' || f.reason || ':' || \
         COALESCE(f.reason_detail, '') FROM acquire_held_entries e \
         JOIN acquire_held_files f ON f.entry_id = e.id WHERE e.drop_item_id = {}",
        again.items[0].id
    );
    let before: String = db.one(&looked, []);
    assert!(
        before.starts_with("1::no_album_match:Your library"),
        "{before}"
    );
    acquire.held.tend().await;
    let after: String = db.one(&looked, []);
    assert_eq!(after, before, "one look only");
}

/// A local-only upload the library puts off (it is switched off) is held,
/// and the held loop places it by itself once the library is back.
#[tokio::test]
async fn a_local_only_upload_put_off_is_placed_once_the_library_is_back() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let glory = tagged(&work, "flac_full_01.flac", "Nothing Alike", "Glory Box", 9);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let switch = |on: bool| {
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        library.core.refresh_registry();
    };
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    switch(false);
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-off",
        &[("Odds/09 Glory Box.flac", &glory)],
    )
    .await;
    assert_eq!(job.items[0].status, DropItemStatus::NeedsReview);
    assert_eq!(job.items[0].reason_code, Some(Reason::LibraryOff));
    assert!(files_under(&music).is_empty(), "nothing lands while off");

    switch(true);
    acquire.held.tend().await;
    assert!(
        music
            .join("Portishead/Nothing Alike (1997)/0109 Glory Box.flac")
            .is_file(),
        "the held loop placed it: {:?}",
        files_under(&music)
    );
    let now = job_now(&acquire.drops, &curator, &job.id).await;
    assert_eq!(
        now.items[0].status,
        DropItemStatus::Imported,
        "{:?}",
        now.items[0].detail
    );
}

/// A better copy whose library copy can't go to the recycle bin (the
/// folder's `.recycle` links back into the library) changes nothing in
/// the library, and the upload is kept as a review item that still exists
/// on disk: it is never thrown away.
#[tokio::test]
async fn an_upgrade_the_bin_cannot_take_keeps_the_upload() {
    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    std::fs::create_dir_all(music.join("Elsewhere")).expect("folder");
    std::os::unix::fs::symlink(music.join("Elsewhere"), music.join(".recycle")).expect("bin link");
    let mysterons_mp3 = tagged(&work, "mp3_full_01.mp3", "Dummy", "Mysterons", 1);
    let mysterons = tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    drop_zip(
        &acquire,
        &curator,
        "upload-mp3",
        &[("Dummy/01 - Mysterons.mp3", &mysterons_mp3)],
    )
    .await;
    let shelf = music.join("Portishead/Dummy");
    let old = std::fs::read(shelf.join("0101 Mysterons.mp3")).expect("library copy");

    let job = drop_zip(
        &acquire,
        &curator,
        "upload-flac",
        &[("Dummy/01 - Mysterons.flac", &mysterons)],
    )
    .await;
    assert_eq!(
        std::fs::read(shelf.join("0101 Mysterons.mp3")).expect("library copy"),
        old,
        "the library copy stays"
    );
    assert!(!shelf.join("0101 Mysterons.flac").exists());
    let kept = job
        .items
        .iter()
        .find(|item| item.reason_code == Some(Reason::UpgradeBlocked))
        .unwrap_or_else(|| panic!("a review item keeps the upload: {:?}", job.items));
    assert_eq!(
        kept.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        kept.detail
    );
    let (entry, staged) = entry_of(&acquire, &curator.user_id, kept.id).await;
    assert_eq!(entry.files[0].reason, Reason::UpgradeBlocked);
    assert_eq!(staged.len(), 1);
    for path in &staged {
        assert_eq!(
            std::fs::read(path).expect("the upload is on disk"),
            mysterons,
            "{}",
            path.display()
        );
    }
}

/// MusicBrainz knowing large release groups: the search finds nothing,
/// the release index lists a group by page.
struct LargeGroups(Vec<Release>);

impl ReleaseSource for LargeGroups {
    fn search<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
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
        let in_group = |release: &&Release| {
            query
                .release_group_mbid
                .as_deref()
                .is_some_and(|group| group.eq_ignore_ascii_case(&release.release_group_id))
        };
        let total = self.0.iter().filter(in_group).count() as u64;
        let items = self
            .0
            .iter()
            .filter(in_group)
            .skip(query.offset as usize)
            .take(query.limit as usize)
            .map(|release| Edition {
                release_mbid: release.id.clone(),
                release_group_mbid: release.release_group_id.clone(),
                title: release.title.clone(),
                disc_count: 1,
                track_count: release.tracks.len() as u32,
                score: 100,
                ..Edition::default()
            })
            .collect();
        Box::pin(async move {
            Ok(EditionPage {
                items,
                total,
                offset: u64::from(query.offset),
            })
        })
    }
}

/// Files matched by hand to an album of 150 editions land on the edition
/// they fit: the release their tags name, else the one with their track
/// count, wherever the release index lists it.
#[tokio::test]
async fn a_hand_match_finds_the_edition_in_a_large_group() {
    const TITLES: [&str; 5] = ["Wandering Star", "It's a Fire", "Numb", "Roads", "Pedestal"];
    let group = |case: u32| format!("8e1c8b2f-0000-4000-8000-00000000000{case}");
    let release_id = |case: u32, index: usize| format!("8e1c8b2f-000{case}-4000-8000-{index:012}");
    // Case 1: every edition has the files' three tracks, and the files
    // name edition 130. Case 2: only edition 130 has three tracks, and
    // the files name none.
    let editions = |case: u32| -> Vec<Release> {
        (0..150)
            .map(|index| {
                let count = if case == 2 && index != 130 { 5 } else { 3 };
                let mut edition = release(&TITLES[..count], &[None; 5][..count]);
                edition.id = release_id(case, index);
                edition.release_group_id = group(case);
                edition.title = format!("Dummy, part {case}");
                for (position, track) in edition.tracks.iter_mut().enumerate() {
                    track.id = format!("8e1c8b2f-000{case}-4000-9000-{index:06}{position:06}");
                    track.recording_id = format!("8e1c8b2f-000{case}-4000-a000-{position:012}");
                }
                edition
            })
            .collect()
    };
    let (_db, library, dir, auth) = bundles().await;
    let mut known = editions(1);
    known.extend(editions(2));
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(LargeGroups(known))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };

    for case in [1, 2] {
        let work = dir.join(format!("work-{case}"));
        std::fs::create_dir_all(&work).expect("work dir");
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for (index, title) in TITLES[..3].iter().enumerate() {
            let track = index as u32 + 1;
            // The third file's tags name another album, so nothing places
            // the upload by itself.
            let album = if track == 3 {
                "Rough Cuts"
            } else {
                "Rough Mixes"
            };
            let mut bytes = tagged(&work, "flac_full_01.flac", album, title, track);
            if case == 1 {
                let path = work.join(format!("{track:02}-{title}.flac"));
                let named = TagEdit::new(TagField::MusicBrainzReleaseId, vec![release_id(1, 130)]);
                save_tags(&path, &[named]).expect("release id saved");
                bytes = std::fs::read(&path).expect("read tagged copy");
            }
            files.push((format!("Rough Mixes {case}/{track:02} {title}.flac"), bytes));
        }
        let entries: Vec<(&str, &Vec<u8>)> = files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes))
            .collect();
        let job = drop_zip(&acquire, &curator, &format!("upload-{case}"), &entries).await;
        let item = &job.items[0];
        assert_eq!(
            item.status,
            DropItemStatus::NeedsReview,
            "case {case}: {:?}",
            item.detail
        );

        let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
        let held_viewer = HeldViewer {
            user_id: curator.user_id.clone(),
            admin: false,
        };
        let matched = acquire
            .held
            .match_album(&held_viewer, entry.id, &group(case), None, &curator.user_id)
            .await
            .expect("matched by hand");
        assert_eq!(matched.imported, 3, "case {case}: {matched:?}");
        let now = job_now(&acquire.drops, &curator, &job.id).await;
        assert_eq!(
            now.items[0].status,
            DropItemStatus::Imported,
            "case {case}: {:?}",
            now.items[0].detail
        );
        let releases: Vec<String> = acquire.db.db().column(
            "SELECT DISTINCT release_mbid FROM local_album_external_identities \
             WHERE release_group_mbid = ?1",
            rusqlite::params![group(case)],
        );
        assert_eq!(releases, vec![release_id(case, 130)], "case {case}");
    }
}

/// A curator's Match the library puts off (here its folder is gone)
/// leaves an upload's file as it was: still held for the reason a person
/// decides on, still paired to the album the app guessed, so the held
/// loop's automatic retry never places it there once the folder is back.
#[tokio::test]
async fn a_deferred_upload_match_leaves_its_files_as_they_were() {
    const GUESS_GROUP: &str = "9d0b7a1e-0000-4000-8000-000000000001";
    const GUESS: &str = "9d0b7a1e-0000-4000-8000-000000000002";
    let mut picked = release(&["Numb"], &[None]);
    picked.title = "Rough Mixes".to_owned();
    let mut guess = release(&["Numb"], &[None]);
    guess.id = GUESS.to_owned();
    guess.release_group_id = GUESS_GROUP.to_owned();
    guess.tracks[0].id = "9d0b7a1e-0000-4000-8000-000000000003".to_owned();
    let guessed_track = guess.tracks[0].clone();
    let (_db, library, dir, auth) = bundles().await;
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(LargeGroups(vec![picked, guess]))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let bytes = tagged(&work, "flac_full_01.flac", "Odds", "Numb", 1);
    let other = tagged(&work, "flac_full_02.flac", "Evens", "Roads", 2);
    let job = drop_zip(
        &acquire,
        &curator,
        "odds",
        &[
            ("Odds/01 Numb.flac", &bytes),
            ("Odds/02 Roads.flac", &other),
        ],
    )
    .await;
    let item = &job.items[0];
    assert_eq!(
        item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        item.detail
    );
    let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
    let file_id = entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Numb"))
        .expect("held")
        .id;
    // AcoustID heard another recording; the app's guess was another album.
    let (release, track, recording) = (
        GUESS.to_owned(),
        guessed_track.id.clone(),
        guessed_track.recording_id.clone(),
    );
    acquire
        .db
        .write("test.guess", move |tx| {
            tx.execute(
                "UPDATE acquire_held_files SET reason = 'fingerprint_mismatch', \
                 release_mbid = ?2, release_track_mbid = ?3, recording_mbid = ?4, \
                 disc_number = 1, track_number = 1 WHERE id = ?1",
                rusqlite::params![file_id, release, track, recording],
            )?;
            Ok(())
        })
        .await
        .expect("held as heard");

    let music = dir.join("music");
    std::fs::remove_dir(&music).expect("library folder gone");
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };
    let matched = acquire
        .held
        .match_album(&held_viewer, entry.id, GROUP, None, &curator.user_id)
        .await;
    assert!(matched.is_err(), "the person is told: {matched:?}");
    let held = || {
        acquire.db.db().row::<(String, String, Option<String>)>(
            "SELECT state, reason, release_mbid FROM acquire_held_files WHERE id = ?1",
            rusqlite::params![file_id],
        )
    };
    let as_it_was = (
        "held".to_owned(),
        "fingerprint_mismatch".to_owned(),
        Some(GUESS.to_owned()),
    );
    assert_eq!(held(), as_it_was);
    let now = job_now(&acquire.drops, &curator, &job.id).await;
    assert_eq!(now.items[0].status, DropItemStatus::NeedsReview);

    std::fs::create_dir_all(&music).expect("library folder back");
    acquire.held.tend().await;
    assert_eq!(held(), as_it_was, "nothing retried it");
    assert!(
        files_under(&music).is_empty(),
        "nothing reached the library"
    );
}

/// An automatic upload held at a gate, the library switched off or an
/// AcoustID outage, lands nothing while it lasts and is placed by the held
/// loop by itself once the gate clears, in its uploader's library.
#[tokio::test]
async fn a_held_upload_is_placed_once_its_gate_clears() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
    use droppedneedle_library::identify::sources::AcoustIdUnavailable;

    for (case, acoustid_down) in [("library-off", false), ("acoustid-down", true)] {
        let (_db, mut library, dir, auth) = bundles().await;
        let outage = crate::acquire_landing::Outage::new(AcoustIdUnavailable::Unreachable);
        if acoustid_down {
            library.imports.fingerprints = outage.clone();
        }
        let work = dir.join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        let bytes = tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1);
        let lengths = [length_ms(&bytes, &work)];
        let acquire = acquire_over(
            &auth,
            &library,
            Arc::new(LibraryLanding::new(
                &library,
                every_priority(Arc::new(one_release(release(&["Mysterons"], &lengths)))),
            )),
        );
        let switch = |on: bool| {
            library
                .settings
                .store()
                .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                    let mut settings = stored.into_inner();
                    settings.enabled = on;
                    Ok(settings)
                })
                .expect("library switch saved");
            library.core.refresh_registry();
        };
        let curator = Viewer {
            user_id: "u-curator".to_owned(),
            admin: false,
        };
        if !acoustid_down {
            switch(false);
        }
        let job = drop_zip(
            &acquire,
            &curator,
            case,
            &[("Dummy/01 - Mysterons.flac", &bytes)],
        )
        .await;
        assert_eq!(job.items[0].status, DropItemStatus::NeedsReview, "{case}");
        let music = dir.join("music");

        if acoustid_down {
            let reason = || async {
                acquire
                    .db
                    .db()
                    .one::<String>("SELECT reason FROM acquire_held_files", [])
            };
            let due_now = || async {
                acquire
                    .db
                    .write("test.due", |tx| {
                        tx.execute("UPDATE acquire_held_entries SET retry_at = NULL", [])?;
                        Ok(())
                    })
                    .await
                    .expect("due now");
            };
            assert_eq!(reason().await, "acoustid_unavailable", "{case}");

            acquire.held.tend().await;
            assert_eq!(
                reason().await,
                "acoustid_unavailable",
                "{case}: still waiting"
            );
            assert!(
                files_under(&music).is_empty(),
                "{case}: nothing lands while down"
            );

            outage.end();
            due_now().await;
        } else {
            assert!(
                files_under(&music).is_empty(),
                "{case}: nothing lands while off"
            );
            switch(true);
        }
        acquire.held.tend().await;
        assert_eq!(
            files_under(&music).len(),
            1,
            "{case}: the held loop placed it"
        );
        let holders: String = acquire.db.db().one(
            "SELECT group_concat(user_id || ' ' || state) FROM library_user_albums",
            [],
        );
        assert_eq!(
            holders, "u-curator added",
            "{case}: it lands in the uploader's library"
        );
    }
}

/// A bonus track of an upload a curator matched, which the library could
/// not take because its place was taken, loses the pairing the app had
/// guessed for it: the held loop's retry never places it on that album.
#[tokio::test]
async fn a_matched_uploads_bonus_track_is_not_retried_onto_the_old_guess() {
    const GUESS_GROUP: &str = "9d0b7a1e-0000-4000-8000-000000000011";
    const GUESS: &str = "9d0b7a1e-0000-4000-8000-000000000012";
    let picked = release(&["Mysterons", "Sour Times"], &[None, None]);
    let mut guess = release(&["Hidden Track"], &[None]);
    guess.id = GUESS.to_owned();
    guess.release_group_id = GUESS_GROUP.to_owned();
    guess.title = "Guess".to_owned();
    guess.tracks[0].id = "9d0b7a1e-0000-4000-8000-000000000013".to_owned();
    guess.tracks[0].recording_id = "9d0b7a1e-0000-4000-8000-000000000014".to_owned();
    let guessed = guess.tracks[0].clone();
    let (_db, library, dir, auth) = bundles().await;
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(LargeGroups(vec![picked, guess]))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let mysterons = tagged(&work, "flac_full_01.flac", "Odds", "Mysterons", 1);
    let sour_times = tagged(&work, "flac_full_02.flac", "Odds", "Sour Times", 2);
    let hidden = tagged(&work, "flac_full_01.flac", "Evens", "Hidden Track", 3);
    let job = drop_zip(
        &acquire,
        &curator,
        "odds",
        &[
            ("Odds/01 Mysterons.flac", &mysterons),
            ("Odds/02 Sour Times.flac", &sour_times),
            ("Odds/03 Hidden Track.flac", &hidden),
        ],
    )
    .await;
    let item = &job.items[0];
    assert_eq!(
        item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        item.detail
    );
    let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
    let file_id = entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Hidden Track"))
        .expect("bonus track held")
        .id;
    // The app had guessed the bonus track was another album's and recorded
    // AcoustID heard evidence from a prior fingerprint hold.
    let (track, recording) = (guessed.id.clone(), guessed.recording_id.clone());
    acquire
        .db
        .write("test.guess", move |tx| {
            tx.execute(
                "UPDATE acquire_held_files SET release_mbid = ?2, release_track_mbid = ?3, \
                 recording_mbid = ?4, disc_number = 1, track_number = 1, \
                 evidence_title = 'Stale Heard', evidence_artist = 'Stale Artist', \
                 evidence_score = 0.87 WHERE id = ?1",
                rusqlite::params![file_id, GUESS, track, recording],
            )?;
            Ok(())
        })
        .await
        .expect("guessed pairing");

    let music = dir.join("music");
    let taken = music.join("Portishead/Dummy/0103 Hidden Track.flac");
    std::fs::create_dir_all(taken.parent().expect("album folder")).expect("album folder");
    std::fs::write(&taken, b"someone else's file").expect("stray file");
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };
    let matched = acquire
        .held
        .match_album(&held_viewer, entry.id, GROUP, None, &curator.user_id)
        .await
        .expect("matched by hand");
    assert_eq!(matched.imported, 2, "{matched:?}");
    let evidence = || {
        acquire
            .db
            .db()
            .row::<(Option<String>, Option<String>, Option<f64>)>(
                "SELECT evidence_title, evidence_artist, evidence_score \
                 FROM acquire_held_files WHERE id = ?1",
                rusqlite::params![file_id],
            )
    };
    assert_eq!(
        evidence(),
        (
            Some("Hidden Track".to_owned()),
            Some("Portishead".to_owned()),
            None
        ),
        "non-fingerprint rehold replaces stale AcoustID evidence with probed tags"
    );
    let held = || {
        acquire.db.db().row::<(String, String, Option<String>)>(
            "SELECT state, reason, release_mbid FROM acquire_held_files WHERE id = ?1",
            rusqlite::params![file_id],
        )
    };
    assert_eq!(
        held(),
        ("held".to_owned(), "target_occupied".to_owned(), None),
        "the Match left it unpaired"
    );

    std::fs::remove_file(&taken).expect("place freed");
    acquire.held.tend().await;
    assert_eq!(
        held(),
        ("held".to_owned(), "target_occupied".to_owned(), None),
        "nothing retried it"
    );
    assert!(
        !files_under(&music)
            .iter()
            .any(|path| path.to_string_lossy().contains("Guess")),
        "nothing went onto the guessed album"
    );
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// Upload one zip of `entries` and wait for its job to settle.
async fn drop_zip(
    acquire: &droppedneedle_acquire::AcquireSetup,
    curator: &Viewer,
    name: &str,
    entries: &[(&str, &Vec<u8>)],
) -> JobRecord {
    let incoming = acquire.drops.incoming_dir();
    std::fs::create_dir_all(&incoming).expect("incoming");
    let upload = incoming.join(name);
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&upload).expect("zip file"));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (entry, bytes) in entries {
            zip.start_file(*entry, stored).expect("zip entry");
            zip.write_all(bytes).expect("zip bytes");
        }
        zip.finish().expect("zip finish");
    }
    let job = upload_and_settle(acquire, curator, "Purchase.zip", upload).await;
    assert_eq!(job.status, DropJobStatus::Completed, "{:?}", job.error);
    job
}

/// Start a drop job on `upload`, the file the person named `name`, and wait
/// for the `drop_import_updated` event that announces it settled: a job
/// that settles without one leaves the person's open tabs waiting on the
/// poll.
async fn upload_and_settle(
    acquire: &droppedneedle_acquire::AcquireSetup,
    curator: &Viewer,
    name: &str,
    upload: PathBuf,
) -> JobRecord {
    uploads_and_settle(acquire, curator, vec![(name.to_owned(), upload)]).await
}

/// [`upload_and_settle`] for several files in one upload.
async fn uploads_and_settle(
    acquire: &droppedneedle_acquire::AcquireSetup,
    curator: &Viewer,
    uploads: Vec<(String, PathBuf)>,
) -> JobRecord {
    let mut events = acquire.events.subscribe(&curator.user_id);
    let job = acquire
        .drops
        .create_job(&curator.user_id, "Cora", uploads)
        .await
        .expect("job starts");
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), events.next())
            .await
            .expect("the settled drop job was announced")
            .expect("the event hub stays open");
        if frame.name() != "drop_import_updated" {
            continue;
        }
        let now = job_now(&acquire.drops, curator, &job.id).await;
        if now.status != DropJobStatus::Processing {
            return now;
        }
    }
}

/// An archive whose third entry is damaged (its header understates its
/// size) is refused whole: the two good entries unpacked before it are
/// discarded with it, nothing stays in staging, nothing reaches the
/// library, and the job fails naming the bad entry.
#[tokio::test]
async fn a_damaged_entry_discards_the_whole_archive() {
    let (_db, library, dir, auth) = bundles().await;
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(
                &["Mysterons", "Sour Times", "Big"],
                &[None, None, None],
            )))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let good = [
        tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1),
        tagged(&work, "flac_full_01.flac", "Dummy", "Sour Times", 2),
    ];
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in [
        ("Dummy/01 - Mysterons.flac", &good[0]),
        ("Dummy/02 - Sour Times.flac", &good[1]),
    ] {
        writer.start_file(name, stored).expect("zip entry");
        writer.write_all(bytes).expect("zip bytes");
    }
    writer
        .start_file("Dummy/03 - Big.flac", stored)
        .expect("zip entry");
    writer.write_all(&vec![7u8; 3 << 20]).expect("zip bytes");
    let mut bytes = writer.finish().expect("zip finish").into_inner();
    // Claim 1 KiB unpacked in the third entry's local header (offset 22)
    // and its central directory entry (offset 24); the stored data stays
    // 3 MiB.
    let nth_header = |signature: [u8; 4]| {
        bytes
            .windows(4)
            .enumerate()
            .filter(|(_, window)| *window == signature)
            .map(|(at, _)| at)
            .nth(2)
            .expect("third entry header")
    };
    let local = nth_header([0x50, 0x4b, 0x03, 0x04]);
    let central = nth_header([0x50, 0x4b, 0x01, 0x02]);
    for at in [local + 22, central + 24] {
        bytes[at..at + 4].copy_from_slice(&1024u32.to_le_bytes());
    }
    let incoming = acquire.drops.incoming_dir();
    std::fs::create_dir_all(&incoming).expect("incoming");
    let upload = incoming.join("upload-liar");
    std::fs::write(&upload, &bytes).expect("upload");

    let job = upload_and_settle(&acquire, &curator, "Purchase.zip", upload).await;
    let indexed: i64 = acquire.db.db().one("SELECT COUNT(*) FROM local_tracks", []);
    assert_eq!(indexed, 0, "files of the damaged archive were imported");
    assert_eq!(job.status, DropJobStatus::Failed, "{:?}", job.items);
    assert!(
        job.error
            .as_deref()
            .is_some_and(|error| error.contains("Dummy/03 - Big.flac")),
        "{:?}",
        job.error
    );
    assert!(job.items.is_empty(), "{:?}", job.items);
    let mut left = Vec::new();
    let mut pending = vec![PathBuf::from(&job.staging_dir)];
    while let Some(dir) = pending.pop() {
        let Ok(children) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child in children {
            let path = child.expect("staging entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                left.push(path);
            }
        }
    }
    assert!(left.is_empty(), "staging still holds {left:?}");
}

/// An upload a restart cut off before it became items keeps its files when
/// the startup sweep cannot read the jobs: the sweep answers busy, the job
/// stays processing, and the next sweep turns its files into items.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_off_upload_survives_a_sweep_that_cannot_read_its_jobs() {
    let dir = crate::common::ScratchDir::new("drop-sweep-busy");
    let config = droppedneedle_kernel::config::AppConfig::with_root(0, &dir);
    // One reader and a short checkout limit, so the busy answer comes
    // without the real five-second wait.
    let mut db = droppedneedle_kernel::db::DbConfig::new(
        &config.library_db_path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_read_wait(Duration::from_millis(100));
    db.readers = 1;
    let runtime = droppedneedle_kernel::db::open_runtime(&db)
        .await
        .expect("runtime opens");
    let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
        .config(config.clone())
        .build()
        .await;
    let auth = AuthRig::on(&platform);
    let (library, _) = library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        auth.deps.clone(),
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    acquire
        .db
        .add_user("u-ada", "Ada", "user")
        .await
        .expect("user");
    let staging = config.imports_dir().join("drop").join("job-cut");
    let track = staging.join("Album").join("01 Track.flac");
    std::fs::create_dir_all(track.parent().expect("album folder")).expect("staging");
    std::fs::write(&track, b"audio").expect("track");
    let store = droppedneedle_acquire::drop_import::store::DropStore::new(acquire.db.clone());
    store
        .create_job(
            "job-cut",
            "u-ada",
            "Ada",
            "album.zip",
            &staging.to_string_lossy(),
        )
        .await
        .expect("job");

    // The only reader is out, as on a swapping host at boot: the sweep
    // answers busy so its caller runs it again.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let reader_db = runtime.db().clone();
    let holder = tokio::spawn(async move {
        reader_db
            .read("test.hold", move |_| {
                started_tx.send(()).ok();
                release_rx.recv().ok();
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
    });
    tokio::task::spawn_blocking(move || started_rx.recv())
        .await
        .expect("join")
        .expect("the reader checks out");
    let swept = acquire.drops.sweep_stale().await;
    assert!(
        matches!(
            swept,
            Err(droppedneedle_acquire::drop_import::store::StoreError::Busy { .. })
        ),
        "{swept:?}"
    );
    release_tx.send(()).expect("release");
    holder.await.expect("join").expect("hold");
    assert!(track.exists(), "the cut-off upload was swept");
    let job = store.get_job("job-cut").await.expect("read").expect("job");
    assert_eq!(job.status, DropJobStatus::Processing, "{:?}", job.error);
    assert!(job.items.is_empty(), "{:?}", job.items);

    acquire.drops.sweep_stale().await.unwrap();
    assert!(track.exists(), "the grouped upload was swept");
    let job = store.get_job("job-cut").await.expect("read").expect("job");
    assert_eq!(job.items.len(), 1, "{:?}", job.items);
    assert_eq!(
        job.items[0].staging_paths,
        vec![track.to_string_lossy().into_owned()]
    );
    drop(acquire);
    runtime.shutdown().await;
}

/// A cut-off upload whose items cannot all be written keeps none of them,
/// so the next start groups every folder: a job left with some items
/// would never be grouped again and its other files would be swept.
#[tokio::test]
async fn a_cut_off_upload_is_grouped_whole_or_not_at_all() {
    let (_db, library, dir, auth) = bundles().await;
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let staging = dir.join("cut-staging");
    for folder in ["Album A", "Album B"] {
        let track = staging.join(folder).join("01 Track.flac");
        std::fs::create_dir_all(track.parent().expect("album folder")).expect("staging");
        std::fs::write(&track, b"audio").expect("track");
    }
    let store = droppedneedle_acquire::drop_import::store::DropStore::new(acquire.db.clone());
    store
        .create_job(
            "job-cut",
            "u-curator",
            "Cora",
            "albums.zip",
            &staging.to_string_lossy(),
        )
        .await
        .expect("job");
    // The second item of the job is refused, as a write cut off partway.
    let refuse = |sql: &'static str| {
        acquire.db.write("test.refuse", move |tx| {
            tx.execute_batch(sql)?;
            Ok(())
        })
    };
    refuse(
        "CREATE TRIGGER test_refuse_second_item BEFORE INSERT ON drop_import_items \
         WHEN EXISTS (SELECT 1 FROM drop_import_items WHERE job_id = NEW.job_id) \
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .await
    .expect("trigger");
    acquire.drops.sweep_stale().await.unwrap();
    let job = store.get_job("job-cut").await.expect("read").expect("job");
    assert!(job.items.is_empty(), "{:?}", job.items);

    refuse("DROP TRIGGER test_refuse_second_item;")
        .await
        .expect("drop trigger");
    acquire.drops.sweep_stale().await.unwrap();
    let job = store.get_job("job-cut").await.expect("read").expect("job");
    let mut folders: Vec<&str> = job
        .items
        .iter()
        .map(|item| item.folder_name.as_str())
        .collect();
    folders.sort_unstable();
    assert_eq!(folders, ["Album A", "Album B"]);
}

/// A stop while an upload unpacks leaves no half archive behind: an
/// unpacking folder whose archive is still there is thrown away and the
/// archive unpacks again whole, and one whose archive is gone had finished
/// and takes its name. Each gives one item.
#[tokio::test]
async fn an_archive_cut_off_while_unpacking_unpacks_again_whole() {
    let (_db, library, dir, auth) = bundles().await;
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let staging = dir.join("cut-unpack");
    std::fs::create_dir_all(&staging).expect("staging");
    let mut zip = zip::ZipWriter::new(
        std::fs::File::create(staging.join("001_Dummy.zip")).expect("zip file"),
    );
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for entry in ["01 Mysterons.flac", "02 Sour Times.flac"] {
        zip.start_file(entry, stored).expect("zip entry");
        zip.write_all(b"audio").expect("zip bytes");
    }
    zip.finish().expect("zip finish");
    let partial = staging.join(".001_Dummy.zip.unpacking");
    std::fs::create_dir_all(&partial).expect("partial folder");
    std::fs::write(partial.join("01 Mysterons.flac"), b"aud").expect("partial file");
    let finished = staging.join(".002_Third.zip.unpacking");
    std::fs::create_dir_all(&finished).expect("finished folder");
    std::fs::write(finished.join("01 Roads.flac"), b"audio").expect("finished file");
    let store = droppedneedle_acquire::drop_import::store::DropStore::new(acquire.db.clone());
    store
        .create_job(
            "job-cut",
            "u-curator",
            "Cora",
            "albums.zip",
            &staging.to_string_lossy(),
        )
        .await
        .expect("job");

    acquire.drops.sweep_stale().await.unwrap();
    let job = store.get_job("job-cut").await.expect("read").expect("job");
    let mut units: Vec<(&str, usize)> = job
        .items
        .iter()
        .map(|item| (item.folder_name.as_str(), item.staging_paths.len()))
        .collect();
    units.sort_unstable();
    assert_eq!(units, [("Dummy", 2), ("Third", 1)]);
    let whole = std::fs::read(staging.join("Dummy").join("01 Mysterons.flac")).expect("file");
    assert_eq!(whole, b"audio", "the archive unpacked again whole");
    assert!(!partial.exists() && !finished.exists());
}

/// An upload whose declared length is over the 8 GB limit is refused with
/// 413 before any of it is written, so a person learns the cap at once
/// instead of after sending gigabytes.
#[tokio::test]
async fn an_upload_declared_over_the_limit_is_refused_before_writing() {
    let app = crate::common::TestApp::start("drop-too-large").await;
    let admin = app.login_admin().await;
    let boundary = "too-large-boundary";
    let form = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"big.zip\"\r\n\
         Content-Type: application/zip\r\n\r\nPK\r\n--{boundary}--\r\n"
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let declared = ((8u64 << 30) + 1).to_string();
    let (status, _, bytes) = app
        .raw_bytes(
            "POST",
            "/api/v3/import/uploads",
            &[
                ("authorization", admin.as_str()),
                ("content-type", content_type.as_str()),
                ("content-length", declared.as_str()),
            ],
            form.into_bytes(),
        )
        .await;
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is json");
    assert_eq!(status, axum::http::StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["error"]["code"], "PAYLOAD_TOO_LARGE");
    assert_eq!(body["error"]["message"], "Uploads are limited to 8 GB.");
    let incoming = app.state().acquire.drops.incoming_dir();
    let written = std::fs::read_dir(&incoming).map_or(0, |dir| dir.count());
    assert_eq!(written, 0, "nothing lands in {}", incoming.display());
}

/// One job as its owner's list shows it.
async fn job_now(
    drops: &droppedneedle_acquire::drop_import::DropImports,
    viewer: &Viewer,
    id: &str,
) -> JobRecord {
    drops
        .list_jobs(viewer, false)
        .await
        .expect("jobs read")
        .into_iter()
        .find(|job| job.id == id)
        .expect("job")
}

/// Scan every library folder to its end.
async fn scan_library(library: &LibrarySetup) {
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
    for _ in 0..100 {
        library.scans.supervisor_tick().await;
        if library.coordinator.current().is_empty() {
            break;
        }
    }
    assert!(library.coordinator.current().is_empty());
}

/// An upload of the tracks an album in the library is missing joins that
/// album and its folder, wherever the naming script would file them.
#[tokio::test]
async fn an_upload_of_the_missing_tracks_joins_the_album() {
    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let sour_times = tagged(&work, "flac_full_02.flac", "Dummy", "Sour Times", 2);
    let lengths = [None, length_ms(&sour_times, &work)];
    let dummy = release(&["Mysterons", "Sour Times"], &lengths);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(dummy.clone()))),
        )),
    );

    // The library holds "Mysterons", in a folder of its own, on the
    // edition a person chose.
    let owned = music.join("My Dummy/01 Mysterons.flac");
    std::fs::create_dir_all(owned.parent().expect("folder")).expect("copy folder");
    std::fs::write(
        &owned,
        tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1),
    )
    .expect("copy planted");
    scan_library(&library).await;
    let db = acquire.db.db();
    let album: String = db.one(
        "SELECT local_album_id FROM local_tracks WHERE relative_path = 'My Dummy/01 Mysterons.flac'",
        [],
    );
    let mysterons = &dummy.tracks[0];
    db.run_sql(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_by_user_id, selected_at) \
         VALUES ('{album}', 'musicbrainz', '{GROUP}', '{RELEASE}', 'manual', 'u-curator', 5); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, medium_position, \
         release_track_position, decision_source, selected_at) SELECT id, 'musicbrainz', \
         '{}', '{RELEASE}', '{}', 1, 1, 'manual', 5 FROM local_tracks \
         WHERE local_album_id = '{album}';",
        mysterons.recording_id, mysterons.id
    ))
    .expect("edition chosen");

    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-rest",
        &[("Dummy/02 - Sour Times.flac", &sour_times)],
    )
    .await;
    assert!(
        job.items
            .iter()
            .all(|item| item.status == DropItemStatus::Imported),
        "{:?}",
        job.items
    );
    let joined: (String, String) = db.row(
        "SELECT relative_path, local_album_id FROM local_tracks WHERE title = 'Sour Times'",
        [],
    );
    assert_eq!(
        joined,
        ("My Dummy/0102 Sour Times.flac".to_owned(), album),
        "the upload joins the album, beside its files"
    );
    let albums: i64 = db.one(
        "SELECT COUNT(*) FROM local_albums WHERE retired_into_album_id IS NULL",
        [],
    );
    assert_eq!(albums, 1, "no second album");
}

/// An upload whose tags the writer cannot keep (a compressed ID3 comment
/// frame) holds the album for review as `tags_unsupported` with the
/// writer's sanitized sentence (and no temp path) on both the drop item
/// and every held file.
#[tokio::test]
async fn an_upload_whose_tags_cannot_be_kept_says_so() {
    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    tagged(&work, "mp3_full_01.mp3", "Dummy", "Mysterons", 1);
    let compressed = work.join("01-Mysterons.mp3");
    crate::acquire_landing::compress_a_comment(&compressed);
    let mysterons = std::fs::read(&compressed).expect("read compressed copy");
    let sour_times = tagged(&work, "flac_full_02.flac", "Dummy", "Sour Times", 2);
    let lengths = [None, length_ms(&sour_times, &work)];
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(
                &["Mysterons", "Sour Times"],
                &lengths,
            )))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let job = drop_zip(
        &acquire,
        &curator,
        "upload-tags",
        &[
            ("Dummy/01 - Mysterons.mp3", &mysterons),
            ("Dummy/02 - Sour Times.flac", &sour_times),
        ],
    )
    .await;

    let item = &job.items[0];
    assert_eq!(
        item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        item.detail
    );
    assert_eq!(item.reason_code, Some(Reason::TagsUnsupported));
    let detail = item.detail.as_deref().unwrap_or_default();
    assert!(
        detail.starts_with(Reason::TagsUnsupported.message()) && detail.contains("cannot preserve"),
        "the sentence and the writer's words: {detail}"
    );
    assert!(
        !detail.contains(".droppedneedle"),
        "no temp path in item detail: {detail}"
    );
    assert!(files_under(&music).is_empty(), "nothing is placed");

    let (entry, _paths) = entry_of(&acquire, "u-curator", item.id).await;
    assert_eq!(entry.files.len(), 2, "{:?}", entry.files);
    for file in &entry.files {
        assert_eq!(file.reason, Reason::TagsUnsupported, "{file:?}");
        let file_detail = file.reason_detail.as_deref().unwrap_or_default();
        assert!(
            file_detail.contains("cannot preserve"),
            "held file keeps the writer's sentence: {file:?}"
        );
        assert!(
            !file_detail.contains(".droppedneedle"),
            "held file detail must not leak temp path: {file:?}"
        );
    }
}

/// Held copy removal and held audio playback refuse intermediate and leaf
/// symlinks under both the held and drop folders, leaving external files
/// untouched while streaming real held copies with byte ranges.
#[tokio::test]
async fn held_remove_and_audio_refuse_symlinks() {
    use axum::extract::{Path as AxumPath, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use droppedneedle_acquire::held::http::audio_handler;
    use droppedneedle_acquire::held::store::{
        EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
    };
    use droppedneedle_auth::session::store::SessionKind;
    use droppedneedle_auth::{Role, User};

    let (_db, library, dir, auth) = bundles().await;
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(one_release(release(&["Mysterons"], &[None])))),
        )),
    );
    let outside = dir.join("outside");
    let outside_sub = outside.join("sub");
    std::fs::create_dir_all(&outside_sub).expect("outside sub");
    let victim_inter = outside_sub.join("secret_inter.flac");
    let victim_leaf = outside.join("secret_leaf.flac");
    let victim_drop = outside_sub.join("secret_drop.flac");
    std::fs::write(&victim_inter, b"external-inter-bytes").expect("victim inter");
    std::fs::write(&victim_leaf, b"external-leaf-bytes").expect("victim leaf");
    std::fs::write(&victim_drop, b"external-drop-bytes").expect("victim drop");

    let held_root = acquire.held.folders().held.clone();
    let drop_root = acquire.held.folders().drop.clone();
    std::fs::create_dir_all(&held_root).expect("held dir");
    std::fs::create_dir_all(&drop_root).expect("drop dir");

    let real_bytes = b"genuine-held-audio-payload".to_vec();
    std::fs::write(held_root.join("real.flac"), &real_bytes).expect("real file");
    std::os::unix::fs::symlink(&outside_sub, held_root.join("linked_sub"))
        .expect("held inter symlink");
    std::os::unix::fs::symlink(&victim_leaf, held_root.join("leaf.flac"))
        .expect("held leaf symlink");
    std::os::unix::fs::symlink(&outside_sub, drop_root.join("linked_job"))
        .expect("drop inter symlink");

    let (held_entry_id, real_id, inter_id, leaf_id, drop_entry_id, drop_inter_id) = acquire
        .db
        .write("test.seed_symlink_holds", move |tx| {
            let rows = HeldRows::new(tx);
            let entry = NewEntry {
                user_id: Some("u-curator".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Task("t-symlink-held".to_owned()),
                release_group_mbid: Some(GROUP.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Portishead".to_owned()),
                album_title: Some("Dummy".to_owned()),
            };
            let files = vec![
                NewFile::new(HeldRoot::Held, "real.flac", Reason::TagMismatch, "soulseek"),
                NewFile::new(
                    HeldRoot::Held,
                    "linked_sub/secret_inter.flac",
                    Reason::TagMismatch,
                    "soulseek",
                ),
                NewFile::new(HeldRoot::Held, "leaf.flac", Reason::TagMismatch, "soulseek"),
            ];
            let (entry_id, ids) = rows.hold(&entry, &files, 1_000)?;
            let drop_entry = NewEntry {
                user_id: Some("u-curator".to_owned()),
                origin: EntryOrigin::Upload,
                key: GroupKey::Task("t-symlink-drop".to_owned()),
                release_group_mbid: None,
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Portishead".to_owned()),
                album_title: Some("Drop".to_owned()),
            };
            let drop_files = vec![NewFile::upload(
                "linked_job/secret_drop.flac",
                Reason::NoAlbumMatch,
            )];
            let (drop_entry_id, drop_ids) = rows.hold(&drop_entry, &drop_files, 1_000)?;
            Ok((
                entry_id,
                ids[0].expect("real id"),
                ids[1].expect("inter id"),
                ids[2].expect("leaf id"),
                drop_entry_id,
                drop_ids[0].expect("drop inter id"),
            ))
        })
        .await
        .expect("seed symlink holds");

    let play = |file_id: i64, headers: HeaderMap| {
        let held = acquire.held.clone();
        async move {
            audio_handler(
                State(held),
                User(crate::common::auth::test_principal(
                    "u-curator",
                    Role::Trusted,
                    "sess-curator",
                    SessionKind::Standard,
                )),
                AxumPath(file_id.to_string()),
                headers,
            )
            .await
        }
    };

    // Real held file plays 200 and 206 byte ranges cleanly.
    let full = play(real_id, HeaderMap::new()).await.expect("real plays");
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(full.into_body(), usize::MAX)
            .await
            .expect("full body"),
        real_bytes
    );
    let mut range_headers = HeaderMap::new();
    range_headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-6"));
    let partial = play(real_id, range_headers).await.expect("range plays");
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        axum::body::to_bytes(partial.into_body(), usize::MAX)
            .await
            .expect("range body"),
        &real_bytes[..7]
    );

    // Intermediate and leaf symlinks under held/ and drop/ are refused with 404 NotFound.
    for (label, id) in [
        ("held intermediate symlink", inter_id),
        ("held leaf symlink", leaf_id),
        ("drop intermediate symlink", drop_inter_id),
    ] {
        use axum::response::IntoResponse as _;
        let err = match play(id, HeaderMap::new()).await {
            Ok(resp) => panic!(
                "{label} must be refused by audio_handler, got {}",
                resp.status()
            ),
            Err(err) => err,
        };
        assert_eq!(
            err.into_response().status(),
            StatusCode::NOT_FOUND,
            "{label} must return 404 NotFound"
        );
    }

    // Discard refuses symlinks under held/ and drop/, leaving external files and rows intact.
    let viewer = HeldViewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let held_discard = acquire
        .held
        .discard(&viewer, held_entry_id, Some(vec![inter_id, leaf_id]))
        .await;
    assert!(
        held_discard.is_err(),
        "discarding symlinked held copies must fail: {held_discard:?}"
    );
    let drop_discard = acquire
        .held
        .discard(&viewer, drop_entry_id, Some(vec![drop_inter_id]))
        .await;
    assert!(
        drop_discard.is_err(),
        "discarding symlinked drop copies must fail: {drop_discard:?}"
    );

    assert_eq!(
        std::fs::read(&victim_inter).expect("inter victim untouched"),
        b"external-inter-bytes"
    );
    assert_eq!(
        std::fs::read(&victim_leaf).expect("leaf victim untouched"),
        b"external-leaf-bytes"
    );
    assert_eq!(
        std::fs::read(&victim_drop).expect("drop victim untouched"),
        b"external-drop-bytes"
    );
    assert!(
        std::fs::symlink_metadata(held_root.join("leaf.flac")).is_ok(),
        "leaf symlink itself stays untouched"
    );
    let still_held: i64 = acquire.db.db().one(
        "SELECT COUNT(*) FROM acquire_held_files WHERE id IN (?1, ?2, ?3) AND state = 'held'",
        rusqlite::params![inter_id, leaf_id, drop_inter_id],
    );
    assert_eq!(still_held, 3, "refused symlink rows remain held");

    // Upload source and sidecar disposal (`intake::dispose::remove_sources`)
    // refuses intermediate symlinks beneath drop staging (both a symlinked
    // subfolder inside a job dir and a symlinked job dir itself) and leaf
    // symlinks, leaving external targets and symlinks untouched.
    let victim_sidecar = outside.join("sub/cover.jpg");
    std::fs::write(&victim_sidecar, b"external-sidecar-bytes").expect("victim sidecar");
    let drop_job_dir = drop_root.join("job-1");
    std::fs::create_dir_all(&drop_job_dir).expect("drop job dir");
    std::os::unix::fs::symlink(outside.join("sub"), drop_job_dir.join("linked_sub"))
        .expect("drop nested dir symlink");
    let drop_job_link = drop_root.join("job-symlink");
    std::os::unix::fs::symlink(outside.join("sub"), &drop_job_link).expect("job dir symlink");
    let drop_leaf_link = drop_job_dir.join("leaf-cover.jpg");
    std::os::unix::fs::symlink(&victim_sidecar, &drop_leaf_link).expect("drop leaf symlink");
    let plain_drop_sidecar = drop_job_dir.join("plain-cover.jpg");
    std::fs::write(&plain_drop_sidecar, b"plain-sidecar").expect("plain sidecar");
    droppedneedle_acquire::intake::dispose::remove_sources(
        vec![
            drop_job_dir.join("linked_sub/cover.jpg"),
            drop_job_link.join("cover.jpg"),
            drop_leaf_link.clone(),
            plain_drop_sidecar.clone(),
        ],
        vec![drop_root.clone()],
    )
    .await;
    assert_eq!(
        std::fs::read(&victim_sidecar).expect("external sidecar stays untouched"),
        b"external-sidecar-bytes"
    );
    assert!(
        std::fs::symlink_metadata(&drop_leaf_link).is_ok(),
        "leaf symlink under drop staging stays untouched"
    );
    assert!(
        !plain_drop_sidecar.exists(),
        "plain regular sidecar under drop staging is still removed"
    );
}

/// A partial curator Match updates the held entry's album identity and keeps
/// its drop item open in `needs_review` so a follow-up Match works; an
/// unpaired retryable upload surfaces `next_retry_at`, offers `Retry`, and
/// imports on manual Retry; and upload zips carry their `cover.jpg` sidecar.
#[tokio::test]
async fn claimed_match_updates_entry_and_unpaired_retry_surfaces() {
    use droppedneedle_acquire::held::http::{HeldEntryResponse, HeldFileAction};
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    let (_db, library, dir, auth) = bundles().await;
    let music = dir.join("music");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let mysterons = tagged(&work, "flac_full_01.flac", "Odds", "Mysterons", 1);
    let sour_times = tagged(&work, "flac_full_02.flac", "Evens", "Sour Times", 2);
    let lengths = [length_ms(&mysterons, &work), length_ms(&sour_times, &work)];
    let dummy = release(&["Mysterons", "Sour Times"], &lengths);
    let acquire = acquire_over(
        &auth,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(LargeGroups(vec![dummy]))),
        )),
    );
    let curator = Viewer {
        user_id: "u-curator".to_owned(),
        admin: false,
    };
    let held_viewer = HeldViewer {
        user_id: curator.user_id.clone(),
        admin: false,
    };

    // 1. Partial Match updates acquire_held_entries identity and keeps drop_import_items open.
    let job = drop_zip(
        &acquire,
        &curator,
        "odds-with-cover",
        &[
            ("Odds/01 Mysterons.flac", &mysterons),
            ("Odds/02 Sour Times.flac", &sour_times),
            ("Odds/cover.jpg", &b"front-cover-bytes".to_vec()),
        ],
    )
    .await;
    let item = &job.items[0];
    assert_eq!(
        item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        item.detail
    );
    let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
    assert_eq!(entry.files.len(), 2, "{:?}", entry.files);
    let file1 = entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Mysterons"))
        .expect("file 1")
        .id;
    let file2 = entry
        .files
        .iter()
        .find(|file| file.original_name.contains("Sour Times"))
        .expect("file 2")
        .id;

    let first_match = acquire
        .held
        .match_album(
            &held_viewer,
            entry.id,
            GROUP,
            Some(vec![file1]),
            &curator.user_id,
        )
        .await
        .expect("first partial match");
    assert_eq!(first_match.imported, 1, "{first_match:?}");

    let (entry_after, _) = entry_of(&acquire, &curator.user_id, item.id).await;
    assert_eq!(
        entry_after.release_group_mbid.as_deref(),
        Some(GROUP),
        "claimed Match must update acquire_held_entries.release_group_mbid"
    );
    assert_eq!(
        entry_after.album_title.as_deref(),
        Some("Dummy"),
        "claimed Match must update acquire_held_entries.album_title"
    );
    assert_eq!(
        entry_after.artist_name.as_deref(),
        Some("Portishead"),
        "claimed Match must update acquire_held_entries.artist_name"
    );
    let item_status: String = acquire.db.db().one(
        "SELECT status FROM drop_import_items WHERE id = ?1",
        rusqlite::params![item.id],
    );
    assert_eq!(
        item_status, "needs_review",
        "drop_import_items must remain needs_review while held files remain"
    );

    // Sidecar cover.jpg carried from upload zip into the library album folder.
    let cover_path = music.join("Portishead/Dummy/cover.jpg");
    assert_eq!(
        std::fs::read(&cover_path).expect("upload zip cover.jpg carried into library"),
        b"front-cover-bytes"
    );

    // Second Match on the remaining held file succeeds because the item stayed needs_review.
    let second_match = acquire
        .held
        .match_album(
            &held_viewer,
            entry.id,
            GROUP,
            Some(vec![file2]),
            &curator.user_id,
        )
        .await
        .expect("second match on remaining held file must succeed");
    assert_eq!(second_match.imported, 1, "{second_match:?}");

    // 2. Unpaired retryable upload (held for LibraryOff) surfaces next_retry_at + Retry action
    //    and succeeds on manual Retry once the library turns back on.
    let switch = |on: bool| {
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut settings = stored.into_inner();
                settings.enabled = on;
                Ok(settings)
            })
            .expect("library switch saved");
        library.core.refresh_registry();
    };
    switch(false);

    let local_track = tagged(&work, "flac_full_01.flac", "Private Tape", "Intro", 1);
    let local_job = drop_zip(
        &acquire,
        &curator,
        "private-tape",
        &[("Private Tape/01 Intro.flac", &local_track)],
    )
    .await;
    let local_item = &local_job.items[0];
    assert_eq!(
        local_item.status,
        DropItemStatus::NeedsReview,
        "{:?}",
        local_item.detail
    );
    let (local_entry, _) = entry_of(&acquire, &curator.user_id, local_item.id).await;
    assert_eq!(local_entry.files.len(), 1);
    assert_eq!(local_entry.files[0].reason, Reason::LibraryOff);
    assert!(!local_entry.files[0].is_paired());

    // Schedule retry timestamp (as the held loop does after a failed retry while library is off).
    let local_entry_id = local_entry.id;
    acquire
        .db
        .write("test.set_retry_at", move |tx| {
            tx.execute(
                "UPDATE acquire_held_entries SET retry_tries = 1, retry_at = 1900000000000 \
                 WHERE id = ?1",
                rusqlite::params![local_entry_id],
            )?;
            Ok(())
        })
        .await
        .expect("set retry_at");

    let (reloaded, _) = entry_of(&acquire, &curator.user_id, local_item.id).await;
    let wire = HeldEntryResponse::from(reloaded);
    assert_eq!(
        wire.next_retry_at,
        Some(1_900_000_000_000),
        "unpaired retryable local entry must surface next_retry_at"
    );
    assert!(
        wire.files[0].actions.contains(&HeldFileAction::Retry),
        "unpaired retryable local file must offer Retry action: {:?}",
        wire.files[0].actions
    );

    // Re-enable library and press manual Retry (import): routes to retry_entry and succeeds.
    switch(true);
    let retried = acquire
        .held
        .import(&held_viewer, local_entry_id, None, &curator.user_id)
        .await
        .expect("manual Retry on unpaired local-only upload must succeed");
    assert_eq!(retried.imported, 1, "{retried:?}");
}

struct DropHeardDetailed {
    recording_id: &'static str,
    evidence: Option<(&'static str, &'static str, f64)>,
}

impl droppedneedle_library::identify::sources::FingerprintSource for DropHeardDetailed {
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
        let evidence = self.evidence.map(|(title, artist, score)| {
            droppedneedle_providers::acoustid::AcoustIdEvidence {
                recording_id: recording.clone(),
                title: Some(title.to_owned()),
                artist: Some(artist.to_owned()),
                score,
            }
        });
        Box::pin(async move {
            Ok(files
                .iter()
                .map(|(id, _)| {
                    (
                        id.clone(),
                        droppedneedle_library::identify::sources::HeardAudio {
                            recording_ids: vec![recording.clone()],
                            top_evidence: evidence.clone(),
                        },
                    )
                })
                .collect())
        })
    }
}

#[tokio::test]
async fn drop_upload_fingerprint_mismatch_records_acoustid_heard_evidence() {
    for (case, heard) in [
        (
            "with-summary",
            Some(("Heard Drop Song", "Heard Artist", 0.91)),
        ),
        ("without-summary", None),
    ] {
        let (_db, mut library, dir, auth) = bundles().await;
        library.imports.fingerprints = Arc::new(DropHeardDetailed {
            recording_id: "fe000616-c72c-43d4-8cba-a4083e99636b",
            evidence: heard,
        });
        let work = dir.join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        let track_bytes = tagged(&work, "flac_full_01.flac", "Dummy", "Mysterons", 1);
        let probed_ms = length_ms(&track_bytes, &work).map(|ms| ms + 6_000);
        let acquire = acquire_over(
            &auth,
            &library,
            Arc::new(LibraryLanding::new(
                &library,
                every_priority(Arc::new(one_release(release(&["Mysterons"], &[probed_ms])))),
            )),
        );
        let curator = Viewer {
            user_id: "u-curator".to_owned(),
            admin: false,
        };
        let job = drop_zip(
            &acquire,
            &curator,
            &format!("dummy-mismatch-{case}"),
            &[("Dummy/01 Mysterons.flac", &track_bytes)],
        )
        .await;
        let item = &job.items[0];
        assert_eq!(item.status, DropItemStatus::NeedsReview, "{case}: {item:?}");
        let (entry, _) = entry_of(&acquire, &curator.user_id, item.id).await;
        assert_eq!(entry.files.len(), 1, "{case}");
        let held_file = &entry.files[0];
        assert_eq!(held_file.reason, Reason::FingerprintMismatch, "{case}");
        match heard {
            Some((title, artist, score)) => {
                assert_eq!(held_file.evidence_title.as_deref(), Some(title), "{case}");
                assert_eq!(held_file.evidence_artist.as_deref(), Some(artist), "{case}");
                assert!(
                    (held_file.evidence_score.unwrap_or(0.0) - score).abs() < 1e-6,
                    "{case}: {held_file:?}"
                );
            }
            None => {
                assert_eq!(
                    (
                        held_file.evidence_title.as_deref(),
                        held_file.evidence_artist.as_deref(),
                        held_file.evidence_score,
                    ),
                    (None, None, None),
                    "{case}: fingerprint mismatch without AcoustID summary must not fall back to tags: {held_file:?}"
                );
            }
        }
    }
}
