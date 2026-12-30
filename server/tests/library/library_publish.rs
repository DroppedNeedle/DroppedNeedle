//! Publisher slice briefs: seal, crash matrix, preservation, archive safety.
//!
//! Each test pins one publisher behavior against a scratch sandbox and a
//! scratch application database (every migration applied, the bundle's
//! tracks seeded into the catalog): sealed previews reject stale state,
//! crash injection at every phase resumes or compensates without
//! half-renames or occupied overwrites, unknown tags and frames
//! survive Apply, and hostile archives never extract. The publisher
//! writes only under sandbox roots; nothing here touches real media.
//!
//! Tag staging goes through the real tag save
//! wrapper; publish-path briefs plant real
//! committed fixtures, never fake bytes with audio extensions.

use droppedneedle_library::identity::ReleaseIdentity;
use droppedneedle_library::publish;

use droppedneedle_library::tags;

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::common::{ScratchDir, track_file};
use droppedneedle_kernel::clock::SystemClock;
use droppedneedle_kernel::db::undo_dir::{self, Stored, UndoDir};
use droppedneedle_kernel::db::{Db, DurableLane, Lane};
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_kernel::test_support::ManualClock;
use publish::add::{Added, AddedFile, Origin, TakeBackRefusal};
use publish::paths::Root;
use publish::place::{PlacementMode, Seams};
use publish::planner::{
    Capability, CapabilityGate, CollisionGate, FileFingerprint, OutputKind, PlanBundle, PlanItem,
    PlanKind, SealError, SealRecheck, SealedPreview, SealedRow, SidecarPlan, SpaceProbe,
};
use publish::publisher::{locate, read_revision};
use publish::remove;
use publish::snapshots::{BaselineStore, BlobOwner, BlobStore, SnapshotStore, sha256_hex};
use publish::tags_seam::{TagDocument, TagTarget, TagUpdates};
use publish::undo::{
    BaselineBlock, BaselineInput, BeforeState, UndoBlock, UndoInput, UndoLive,
    plan_baseline_restore, plan_undo,
};
use publish::{
    ArchiveEntry, ArchivePolicy, CrashPoint, JournalState, JournalStore, PublishError,
    PublishOutcome, Publisher, Sandbox, validate_archive,
};
use rusqlite::Connection;
use tags::AudioFormat;
use tags::TagField;

/// Tracks the bundles in these tests publish, seeded into the catalog
/// at their source paths.
const CATALOG_TRACKS: [(&str, &str); 4] = [
    ("track-a", "staging/a.flac"),
    ("track-b", "staging/b.flac"),
    ("track-s", "staging/s.flac"),
    ("t", "s.flac"),
];

/// The catalog revision a fresh fixture database starts at (migrations
/// may move it), so bundles plan against the real value.
fn db_catalog_revision(fix: &Fixture) -> u64 {
    let conn = droppedneedle_kernel::db::open_connection(&fix.db_path).unwrap();
    let value: i64 = conn
        .query_row(
            "SELECT value FROM library_catalog_revision WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    value as u64
}

/// The catalog revision every fresh fixture starts from.
fn start_revision() -> u64 {
    db_catalog_revision(&fixture("start-revision"))
}

/// A migrated scratch database with the test tracks in the catalog, and
/// the album and track identities [`test_identity`] names.
fn scratch_db(dir: &std::path::Path) -> PathBuf {
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    seed_catalog(&db_path);
    db_path
}

/// The test tracks, album and identities of [`scratch_db`].
fn seed_catalog(db_path: &std::path::Path) {
    let conn = droppedneedle_kernel::db::open_connection(db_path).unwrap();
    conn.execute_batch(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) VALUES ('album', 'music', \
         'mbid:10000000-0000-4000-8000-000000000002', 'Album', 'album', \
         '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0);",
    )
    .unwrap();
    for (id, rel) in CATALOG_TRACKS {
        conn.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES (?1, 'album', 'music', ?2, ?2, ?1, 0, 0, '0:0', ?1, ?1, \
             'Album', 'album', 'flac', 'scan', 0, 'automatic')",
            rusqlite::params![id, rel],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at, \
             row_revision) VALUES (?1, 'musicbrainz', 'rec-1', 'release-1', 'rt-1', 'manual', \
             0, 4)",
            [id],
        )
        .unwrap();
    }
    conn.execute_batch(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album', 'musicbrainz', 'rg-1', 'release-1', 'manual', 0, 9);",
    )
    .unwrap();
}

/// Another track of the album in the catalog at `rel`, with no file.
fn seed_track(fix: &Fixture, id: &str, rel: &str, availability: &str, missing_at: Option<f64>) {
    open_db(fix)
        .execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability, missing_at) VALUES (?1, 'album', 'music', ?2, \
             ?2, ?1, 0, 0, '0:0', ?1, ?1, 'Album', 'album', 'flac', 'scan', 0, 'automatic', \
             ?3, ?4)",
            rusqlite::params![id, rel, availability, missing_at],
        )
        .unwrap();
}

/// A track row's path, availability and `missing_at`.
fn track_row(conn: &Connection, id: &str) -> (String, String, Option<f64>) {
    conn.query_row(
        "SELECT relative_path, availability, missing_at FROM local_tracks WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

/// A side connection for seeding and checking rows.
fn open_db(fix: &Fixture) -> Connection {
    droppedneedle_kernel::db::open_connection(&fix.db_path).unwrap()
}

/// The undo copies beside the fixture's database.
fn blobs(fix: &Fixture) -> BlobStore {
    BlobStore::new(UndoDir::new(undo_dir::beside(&fix.db_path)))
}

/// Put bytes in the fixture's undo folder, naming them by their hash.
fn undo_put(fix: &Fixture, bytes: &[u8]) -> String {
    let dir = blobs(fix).dir().clone();
    let hold = dir.hold_shared().unwrap();
    dir.put(&hold, bytes).unwrap()
}

/// The database as the next start sees it: a new handle on the file. The
/// publisher that ran before is dropped first, as a stopped server is.
fn restart(fix: &Fixture) -> Db {
    Db::open_for_tests(&fix.db_path).unwrap()
}

/// The jobs table a publisher queues a commit's follow-up work on.
fn jobs(db: &Db) -> JobQueue {
    JobQueue::new(db.clone(), std::sync::Arc::new(SystemClock))
}

/// Publish recovery over `db`, queueing on its jobs table.
fn reconcile(
    db: &Db,
    sandbox: &Sandbox,
) -> Result<Vec<publish::recovery::BundleRecovery>, PublishError> {
    publish::recovery::reconcile(db, sandbox, &jobs(db), &SystemClock)
}

/// [`reconcile`] on a filesystem made to lack a placement step.
fn reconcile_with_seams(
    db: &Db,
    sandbox: &Sandbox,
    seams: Seams,
) -> Result<Vec<publish::recovery::BundleRecovery>, PublishError> {
    droppedneedle_library::test_support::reconcile_with_seams(
        db,
        sandbox,
        &jobs(db),
        &SystemClock,
        seams,
    )
}

/// Fixed free-space probe so disk preflight pins exact values.
struct FixedSpace(u64);

impl SpaceProbe for FixedSpace {
    fn free_bytes(&self, _root_id: &str) -> Result<u64, PublishError> {
        Ok(self.0)
    }
}

struct Fixture {
    dir: PathBuf,
    sandbox: Sandbox,
    db_path: PathBuf,
    _scratch: ScratchDir,
}

fn fixture(tag: &str) -> Fixture {
    let scratch = ScratchDir::new(&format!("publish-{tag}"));
    let dir = scratch.to_path_buf();
    let music = dir.join("music");
    let incoming = dir.join("incoming");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let sandbox = Sandbox::new(vec![
        Root::library("music", music),
        Root::library("incoming", incoming),
        Root::bin("bin", dir.join("bin")),
    ])
    .unwrap();
    let db_path = scratch_db(&dir);
    Fixture {
        dir,
        sandbox,
        db_path,
        _scratch: scratch,
    }
}

fn write_source(fix: &Fixture, root: &str, rel: &str, bytes: &[u8]) -> FileFingerprint {
    let path = fix.sandbox.resolve(root, rel).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    FileFingerprint {
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        stat: None,
    }
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library")
}

/// Plant a real committed audio fixture as a publish source. Staging
/// runs the real save wrapper, so audio sources must parse.
fn write_fixture_source(fix: &Fixture, root: &str, rel: &str, name: &str) -> FileFingerprint {
    let bytes = std::fs::read(fixtures_dir().join(name)).unwrap();
    write_source(fix, root, rel, &bytes)
}

fn test_identity() -> ReleaseIdentity {
    ReleaseIdentity {
        release_mbid: "release-1".to_string(),
        release_group_mbid: "rg-1".to_string(),
        recording_mbid: "rec-1".to_string(),
        release_track_mbid: "rt-1".to_string(),
        album_identity_revision: 9,
        mapping_revision: 4,
    }
}

fn plan_item(
    track: &str,
    source_rel: &str,
    dest_rel: &str,
    fingerprint: FileFingerprint,
    kind: PlanKind,
) -> PlanItem {
    let mut managed_updates = TagUpdates::new();
    managed_updates.insert(
        TagTarget::Field(TagField::Title),
        vec![format!("Title {track}")],
    );
    PlanItem {
        track_id: track.to_string(),
        source_root: "music".to_string(),
        source_rel: source_rel.to_string(),
        dest_root: "music".to_string(),
        dest_rel: dest_rel.to_string(),
        kind,
        fingerprint,
        identity: test_identity(),
        override_revision: 2,
        capabilities: vec![Capability::Metadata, Capability::SameRootMove],
        format: AudioFormat::Flac,
        managed_updates,
        sidecars: Vec::new(),
        staged_bytes_estimate: 1024,
        adopt: None,
        replaces: None,
        outputs: Vec::new(),
        removals: Vec::new(),
        sealed: Some(SealedRow {
            album_id: "album".to_string(),
            stat_revision: "0:0".to_string(),
            album_release_group_mbid: "rg-1".to_string(),
            album_release_mbid: Some("release-1".to_string()),
            recording_mbid: Some("rec-1".to_string()),
            release_track_mbid: Some("rt-1".to_string()),
        }),
        source_stat_revision: None,
        normalize_tags: false,
        raw_header_restore: None,
    }
}

fn plan_bundle(id: impl Into<String>, items: Vec<PlanItem>) -> PlanBundle {
    PlanBundle {
        id: id.into(),
        items,
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: false,
        commit_as_undone: false,
    }
}

fn sidecar_plan(source_rel: &str, dest_rel: &str, fingerprint: FileFingerprint) -> SidecarPlan {
    SidecarPlan {
        source_root: "music".to_owned(),
        source_rel: source_rel.to_owned(),
        dest_root: "music".to_owned(),
        dest_rel: dest_rel.to_owned(),
        fingerprint,
        rewritten: None,
    }
}

/// Build a `LibrarySetup` over a `Fixture`'s migrated DB with its `music`
/// root added, on a fixed clock matching the publish tests.
async fn fixture_library(
    fix: &Fixture,
    db: &droppedneedle_kernel::db::Db,
) -> (
    droppedneedle_kernel::platform::Platform,
    droppedneedle_library::wiring::LibrarySetup,
) {
    let mut config = droppedneedle_kernel::config::AppConfig::with_root(0, &fix.dir);
    config.library_db_path = fix.db_path.clone();
    let platform = crate::common::TestPlatform::on(db, &fix.dir)
        .config(config)
        .clock(std::sync::Arc::new(ManualClock::at(60 * 86_400_000)))
        .build()
        .await;
    let (library, _) = crate::common::library::library_at(&platform);
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            fix.dir.join("music").to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("root adds");
    (platform, library)
}

fn two_track_bundle(fix: &Fixture, kind: PlanKind) -> (PlanBundle, BTreeMap<String, TagDocument>) {
    let dest_a = match kind {
        PlanKind::Move => "organized/a.flac",
        PlanKind::SamePath => "staging/a.flac",
    };
    let dest_b = match kind {
        PlanKind::Move => "organized/b.flac",
        PlanKind::SamePath => "staging/b.flac",
    };
    let fp_a = write_fixture_source(fix, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(fix, "music", "staging/b.flac", "management_full.flac");
    let mut item_a = plan_item("track-a", "staging/a.flac", dest_a, fp_a, kind);
    if kind == PlanKind::Move {
        let fp_cover = write_source(fix, "music", "staging/cover.jpg", b"cover-bytes");
        item_a.sidecars.push(sidecar_plan(
            "staging/cover.jpg",
            "organized/cover.jpg",
            fp_cover,
        ));
    }
    let item_b = plan_item("track-b", "staging/b.flac", dest_b, fp_b, kind);
    let bundle = plan_bundle("bundle-1", vec![item_a, item_b]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    docs.insert("track-b".to_string(), TagDocument::empty());
    (bundle, docs)
}

fn seal(bundle: &PlanBundle) -> (SealedPreview, SealRecheck) {
    let sealed = SealedPreview::seal(bundle.clone(), "tok".to_string(), 11, 100);
    let mut fingerprints = BTreeMap::new();
    let mut identities = BTreeMap::new();
    let mut overrides = BTreeMap::new();
    for item in bundle.items.iter() {
        fingerprints.insert(item.track_id.clone(), item.fingerprint.clone());
        identities.insert(item.track_id.clone(), item.identity.clone());
        overrides.insert(item.track_id.clone(), item.override_revision);
    }
    let live = SealRecheck {
        fingerprints,
        identities,
        overrides,
        profile_revision: bundle.profile_revision,
        naming_revision: bundle.naming_revision,
        policy_revision: bundle.policy_revision,
        settings_revision: 11,
        today_day: 50,
        token_hash: "tok".to_string(),
    };
    (sealed, live)
}

/// Day 50, in unix milliseconds.
const DAY_50_MS: i64 = 50 * 86_400_000;

fn open_publisher(fix: &Fixture) -> Publisher<FixedSpace> {
    Publisher::new(
        fix.sandbox.clone(),
        restart(fix),
        FixedSpace(u64::MAX),
        jobs(&restart(fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(fix),
    )
}

/// Staged bytes carry the planned title through the real save
/// wrapper and still decode as audio.
fn assert_staged(dest: &std::path::Path, track_id: &str) {
    let tag = tags::read::read_tag_only(track_file(dest), tags::AudioFormat::Flac).unwrap();
    assert_eq!(tag.title, format!("Title {track_id}"));
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"]);
    tags::probe(track_file(dest)).unwrap();
}

fn hidden_leftovers(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let text = name.to_string_lossy().to_string();
            if text.starts_with(publish::HIDDEN_PREFIX) {
                out.push(entry.path());
            }
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                stack.push(entry.path());
            }
        }
    }
    out
}

// --- Seal briefs: stale state is rejected before any mutation. ---

/// Nothing of `bundle-1` was recorded: no journal row and no operation.
fn assert_nothing_recorded(fix: &Fixture, case: &str) {
    let conn = open_db(fix);
    assert!(
        JournalStore::new(&conn)
            .bundle("bundle-1")
            .unwrap()
            .is_empty(),
        "{case}: no journal row"
    );
    let operations: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_publish_operations WHERE bundle_id = 'bundle-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(operations, 0, "{case}: no operation row");
}

/// A preview whose rechecked state changed in any one field, or an item
/// never sealed against its rows, is refused before anything is recorded,
/// staged or placed.
#[test]
fn seal_refuses_stale_or_unsealed_previews() {
    let fix = fixture("stale-preview");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let (sealed, fresh) = seal(&bundle);
    let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    let publisher = open_publisher(&fix);
    #[allow(clippy::type_complexity)]
    let cases: [(&str, fn(&mut SealRecheck), fn(&SealError) -> bool); 8] = [
        (
            "stale file",
            |live| {
                live.fingerprints.insert(
                    "track-a".to_string(),
                    FileFingerprint {
                        size: 3,
                        sha256: "changed".to_string(),
                        stat: None,
                    },
                );
            },
            |err| matches!(err, SealError::StaleFile(_)),
        ),
        (
            "stale identity",
            |live| {
                let mut changed = test_identity();
                changed.release_track_mbid = "rt-other".to_string();
                live.identities.insert("track-b".to_string(), changed);
            },
            |err| matches!(err, SealError::StaleIdentity(_)),
        ),
        (
            "stale profile",
            |live| live.profile_revision = 8,
            |err| matches!(err, SealError::StaleProfile(_)),
        ),
        (
            "stale policy",
            |live| live.policy_revision = 6,
            |err| matches!(err, SealError::StalePolicy(_)),
        ),
        (
            "stale override",
            |live| {
                live.overrides.insert("track-a".to_string(), 99);
            },
            |err| matches!(err, SealError::StaleProfile(text) if text.contains("override")),
        ),
        (
            "stale naming",
            |live| live.naming_revision = 8,
            |err| matches!(err, SealError::StaleProfile(_)),
        ),
        (
            "expired",
            |live| live.today_day = 100,
            |err| matches!(err, SealError::Expired),
        ),
        (
            "bad token",
            |live| live.token_hash = "wrong".to_string(),
            |err| matches!(err, SealError::BadToken),
        ),
    ];
    for (case, stale, expected) in cases {
        let mut live = fresh.clone();
        stale(&mut live);
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::Validation(_)),
            "{case}: got {err:?}"
        );
        let refused = sealed.recheck(&live).unwrap_err();
        assert!(expected(&refused), "{case}: got {refused:?}");
        assert!(
            dest.symlink_metadata().is_err(),
            "{case}: the destination is not created"
        );
        assert_nothing_recorded(&fix, case);
    }

    let (mut unsealed, docs) = two_track_bundle(&fix, PlanKind::Move);
    unsealed.items[0].sealed = None;
    let (sealed, live) = seal(&unsealed);
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(
        matches!(err, PublishError::Validation(_)),
        "unsealed item: got {err:?}"
    );
    assert_nothing_recorded(&fix, "unsealed item");
}

// --- Happy path: two-file album plus sidecar commits atomically. ---

/// A move of two files and a sidecar commits as one: every file lands
/// staged, the catalog follows in one revision, a hard link to a source
/// keeps the original bytes, and only the targeted root is probed.
#[test]
fn a_move_bundle_commits_atomically() {
    let fix = fixture("happy-move");
    let incoming = fix.dir.join("incoming");
    let touched = || std::fs::metadata(&incoming).unwrap().modified().unwrap();
    let before = touched();
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let source = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let link = fix.sandbox.resolve("music", "staging/a-link.flac").unwrap();
    std::fs::hard_link(&source, &link).unwrap();
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    assert_eq!(
        fix.sandbox.placement_mode("music"),
        PlacementMode::Unknown,
        "nothing is probed before a bundle"
    );
    let outcome = publisher.publish(&sealed, &live, &docs).unwrap();
    assert_eq!(outcome, PublishOutcome::Committed);

    for item in bundle.items.iter() {
        let dest = fix
            .sandbox
            .resolve(&item.dest_root, &item.dest_rel)
            .unwrap();
        assert_staged(&dest, &item.track_id);
        let source = fix
            .sandbox
            .resolve(&item.source_root, &item.source_rel)
            .unwrap();
        assert!(
            source.symlink_metadata().is_err(),
            "source removed after commit"
        );
    }
    let cover = fix.sandbox.resolve("music", "organized/cover.jpg").unwrap();
    assert_eq!(std::fs::read(&cover).unwrap(), b"cover-bytes");
    assert!(
        hidden_leftovers(&fix.dir).is_empty(),
        "no staging debris remains"
    );

    let journals = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    assert_eq!(journals.len(), 3);
    for journal in journals {
        assert_eq!(journal.state, JournalState::Cleaned);
        assert!(journal.seq >= 4, "monotonic transitions recorded");
    }
    // The catalog the reads API serves follows the move in the same
    // transaction, and its revision bump invalidates read caches.
    assert_eq!(read_revision(&open_db(&fix)).unwrap(), start_revision() + 1);
    let located = locate(&open_db(&fix), "track-a").unwrap().unwrap();
    assert_eq!(located.root_id, "music");
    assert_eq!(located.rel_path, "organized/a.flac");
    let at_dest: i64 = open_db(&fix)
        .query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE id = 'track-a' \
             AND relative_path = 'organized/a.flac'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(at_dest, 1);
    // Nothing the server owns is left inside the music root.
    assert!(hidden_leftovers(&fix.dir.join("music")).is_empty());

    // The placement probe ran only on the root the bundle targets.
    assert_eq!(fix.sandbox.placement_mode("music"), PlacementMode::Rename);
    assert_eq!(
        fix.sandbox.placement_mode("incoming"),
        PlacementMode::Unknown
    );
    assert_eq!(touched(), before, "the other root was never written to");
    assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 0);

    // The published file is a new inode: the source's other name still
    // holds the original bytes.
    assert_eq!(
        std::fs::read(&link).unwrap(),
        std::fs::read(fixtures_dir().join("management_full.flac")).unwrap(),
        "the hard link keeps the original bytes"
    );
}

// --- Crash matrix: restart resumes or compensates at every phase. ---

#[test]
fn crash_at_every_phase_resumes_without_half_state() {
    for point in CrashPoint::all() {
        let fix = fixture(&format!("crash-{}", point.as_str()));
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
        // The app recorded other bytes for track-a's file than the write
        // reads: it was changed outside since, and keeps its record.
        // track-b's record is the bytes the write reads: it records what
        // it places.
        let elsewhere = sha256_hex(b"bytes the app wrote earlier");
        open_db(&fix)
            .execute(
                "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
                 VALUES ('track-a', ?1), ('track-b', ?2)",
                [&elsewhere, &bundle.items[1].fingerprint.sha256],
            )
            .unwrap();
        // A track whose file went before the write still holds track-a's
        // destination in the catalog.
        seed_track(&fix, "gone", "organized/a.flac", "missing", Some(1234500.0));
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(_)),
            "{point:?}: got {err:?}"
        );
        drop(publisher);

        let db = restart(&fix);

        let conn = open_db(&fix);
        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(results.len(), 1, "{point:?}: one bundle reconciled");

        for item in bundle.items.iter() {
            let dest = fix
                .sandbox
                .resolve(&item.dest_root, &item.dest_rel)
                .unwrap();
            // Full staged bytes, never half: the planned title is in
            // the tags and the file still decodes.
            assert_staged(&dest, &item.track_id);
            // The roll-forward records the bytes it placed as the app's,
            // except over a file changed since the app wrote it.
            let recorded: Option<String> = conn
                .query_row(
                    "SELECT written_sha256 FROM library_track_management_state \
                     WHERE local_track_id = ?1",
                    [&item.track_id],
                    |row| row.get(0),
                )
                .unwrap();
            if item.track_id == "track-a" {
                assert_eq!(
                    recorded.as_deref(),
                    Some(elsewhere.as_str()),
                    "{point:?}: the record is left"
                );
            } else {
                assert_eq!(
                    recorded,
                    Some(sha256_hex(&std::fs::read(&dest).unwrap())),
                    "{point:?}: the placed bytes are recorded"
                );
            }
        }
        // Committed, the missing row gave the path up and kept the rest;
        // compensated, it still holds it.
        let committed = track_row(&conn, "track-a").0 == "organized/a.flac";
        let held = if committed {
            format!("{}gone/gone/organized/a.flac", publish::HIDDEN_PREFIX)
        } else {
            "organized/a.flac".to_string()
        };
        let file_path: String = conn
            .query_row(
                "SELECT file_path FROM local_tracks WHERE id = 'gone'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(file_path.ends_with(&held), "{point:?}: {file_path}");
        assert_eq!(
            track_row(&conn, "gone"),
            (held, "missing".to_string(), Some(1234500.0)),
            "{point:?}: the missing row"
        );
        let marks: i64 = conn
            .query_row("SELECT COUNT(*) FROM library_album_takeovers", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(marks, 0, "{point:?}: the app's own write marks nothing");
        assert!(
            hidden_leftovers(&fix.dir).is_empty(),
            "{point:?}: no staging debris remains"
        );
        let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Cleaned),
            "{point:?}: all journals cleaned"
        );
        assert_eq!(
            read_revision(&conn).unwrap(),
            start_revision() + 1,
            "{point:?}: catalog committed once"
        );
        let outcomes: Vec<String> = conn
            .prepare(
                "SELECT last_outcome FROM library_track_management_state \
                 ORDER BY local_track_id",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            outcomes,
            ["managed", "managed"],
            "{point:?}: the commit records a moved file as managed"
        );
    }
}

/// A write in place stopped at any phase before its commit resumes: each
/// file ends as the staged write (or the original, when no tag changed),
/// no hidden name is left and every row is cleaned. A resume that has no
/// backup yet records one as it sets the original aside.
#[test]
fn same_path_crash_at_each_phase_resumes() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for (case, point, unchanged) in [
        (
            "before the catalog commit",
            CrashPoint::BeforeCatalogCommit,
            false,
        ),
        ("backup journaled", CrashPoint::AfterBackupJournaled, false),
        ("after staging", CrashPoint::AfterStage, false),
        (
            "after staging, tags unchanged",
            CrashPoint::AfterStage,
            true,
        ),
    ] {
        let fix = fixture("crash-same-path");
        let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
        if unchanged {
            for item in bundle.items.iter_mut() {
                item.managed_updates = TagUpdates::new();
            }
        }
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(_)),
            "{case}: got {err:?}"
        );
        drop(publisher);

        let db = restart(&fix);
        let conn = open_db(&fix);
        let journaled = JournalStore::new(&conn).bundle("bundle-1").unwrap();
        if point == CrashPoint::AfterBackupJournaled {
            assert!(
                journaled.iter().any(|journal| journal.backup.is_some()),
                "{case}: a backup path is journaled"
            );
        }
        if point == CrashPoint::AfterStage && !unchanged {
            // No backup could exist yet: publish never reached its first
            // rename.
            assert_eq!(journaled.len(), 2, "{case}");
            assert!(
                journaled.iter().all(|journal| journal.backup.is_none()),
                "{case}: no backup before the resume"
            );
        }

        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(results.len(), 1, "{case}");
        if point != CrashPoint::BeforeCatalogCommit {
            assert_eq!(
                results[0].action,
                publish::RecoveryAction::ResumedCommitted,
                "{case}"
            );
        }
        if unchanged {
            for rel in ["staging/a.flac", "staging/b.flac"] {
                let path = fix.sandbox.resolve("music", rel).unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), original, "{case}: {rel}");
            }
        } else {
            for item in bundle.items.iter() {
                let dest = fix
                    .sandbox
                    .resolve(&item.dest_root, &item.dest_rel)
                    .unwrap();
                assert_staged(&dest, &item.track_id);
            }
        }
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
        let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Cleaned),
            "{case}: all journals cleaned"
        );
        if point == CrashPoint::AfterStage && !unchanged {
            assert_eq!(journals.len(), 2, "{case}");
            for journal in journals.iter() {
                // Only the resume-time backup rename could have recorded this.
                assert!(
                    journal.backup.is_some(),
                    "{case}: journal {} lost its backup",
                    journal.id
                );
            }
        }
        if point != CrashPoint::BeforeCatalogCommit && !unchanged {
            assert_eq!(
                read_revision(&conn).unwrap(),
                start_revision() + 1,
                "{case}"
            );
        }
    }
}

/// A bundle whose library folder is not there at recovery (a share not
/// yet mounted) waits with its rows as they were, and finishes once the
/// folder is back. It is never handed to an admin for it.
#[test]
fn a_bundle_waits_for_its_missing_folder_and_then_finishes() {
    let fix = fixture("crash-folder-missing");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)));
    drop(publisher);
    let db = restart(&fix);
    let conn = open_db(&fix);
    let music = fix.dir.join("music");
    let away = fix.dir.join("unmounted");
    std::fs::rename(&music, &away).unwrap();

    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results.len(), 1);
    assert!(
        matches!(results[0].action, publish::RecoveryAction::Deferred(_)),
        "{:?}",
        results[0].action
    );
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    assert!(
        journals.iter().all(|journal| !journal.state.is_terminal()),
        "{journals:?}"
    );

    std::fs::rename(&away, &music).unwrap();
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results.len(), 1);
    for item in bundle.items.iter() {
        let dest = fix
            .sandbox
            .resolve(&item.dest_root, &item.dest_rel)
            .unwrap();
        assert_staged(&dest, &item.track_id);
    }
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    assert!(
        journals
            .iter()
            .all(|journal| journal.state == JournalState::Cleaned),
        "{journals:?}"
    );
}

/// A file the writer refuses in the middle of an album unwinds the files
/// staged before it: nothing stays held, and recovery never finishes the
/// part that was staged.
#[test]
fn a_refused_file_unwinds_the_files_staged_before_it() {
    let fix = fixture("refused-second-file");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    bundle.items[1].managed_updates.insert(
        TagTarget::Native("id3:TXXX:X".to_string()),
        vec!["x".to_string()],
    );
    let path_a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let original_a = std::fs::read(&path_a).unwrap();
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::TagRefused(_)), "got {err:?}");
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    assert!(
        JournalStore::new(&conn)
            .active_bundles()
            .unwrap()
            .is_empty(),
        "no write is held"
    );
    assert!(
        hidden_leftovers(&fix.dir).is_empty(),
        "no staged copy is left"
    );
    assert_eq!(std::fs::read(&path_a).unwrap(), original_a);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert!(
        results.is_empty(),
        "recovery has nothing to do: {results:?}"
    );
    assert_eq!(std::fs::read(&path_a).unwrap(), original_a);
    drop(conn);

    let mut alone = bundle.clone();
    alone.id = "bundle-2".to_string();
    alone.items.truncate(1);
    let (sealed, live) = seal(&alone);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();
    assert_staged(&path_a, "track-a");
}

/// Where a bundle stopped before every file was staged.
#[derive(Debug, Clone, Copy)]
enum BeforeStaged {
    /// A move of two files, stopped once the first staged: on disk it
    /// looks complete.
    FirstFileStaged,
    /// A write in place stopped before its file's before-state was
    /// captured: never finished without the snapshot its undo needs.
    BeforeTheBeforeState,
    /// A move stopped while its first temp was written, left in part.
    PartWrittenTemp,
    /// A write in place with no tag change, stopped once its temp was
    /// written: the file at its name is the original, not a second copy.
    UnchangedWriteAtItsTemp,
}

/// A bundle stopped before every file staged is unwound by recovery, never
/// committed: every original is home as it was and no hidden name is left.
#[test]
fn a_crash_before_every_file_is_staged_unwinds() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for case in [
        BeforeStaged::FirstFileStaged,
        BeforeStaged::BeforeTheBeforeState,
        BeforeStaged::PartWrittenTemp,
        BeforeStaged::UnchangedWriteAtItsTemp,
    ] {
        let fix = fixture("crash-before-staged");
        let kind = match case {
            BeforeStaged::FirstFileStaged | BeforeStaged::PartWrittenTemp => PlanKind::Move,
            BeforeStaged::BeforeTheBeforeState | BeforeStaged::UnchangedWriteAtItsTemp => {
                PlanKind::SamePath
            }
        };
        let (mut bundle, docs) = two_track_bundle(&fix, kind);
        match case {
            BeforeStaged::BeforeTheBeforeState => bundle.items.truncate(1),
            BeforeStaged::UnchangedWriteAtItsTemp => {
                for item in bundle.items.iter_mut() {
                    item.managed_updates = TagUpdates::new();
                }
            }
            BeforeStaged::FirstFileStaged | BeforeStaged::PartWrittenTemp => {}
        }
        let point = match case {
            BeforeStaged::FirstFileStaged => CrashPoint::AfterFirstFileStaged,
            _ => CrashPoint::AfterTempWritten,
        };
        let path_a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let row_a = track_row(&open_db(&fix), "track-a");
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(_)),
            "{case:?}: got {err:?}"
        );
        drop(publisher);
        if let BeforeStaged::PartWrittenTemp = case {
            let journals = JournalStore::new(&open_db(&fix))
                .bundle("bundle-1")
                .unwrap();
            let temp = &journals[0].staged;
            let half = std::fs::read(temp).unwrap().len() as u64 / 2;
            std::fs::OpenOptions::new()
                .write(true)
                .open(temp)
                .unwrap()
                .set_len(half)
                .unwrap();
        }

        let db = restart(&fix);
        let conn = open_db(&fix);
        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(results.len(), 1, "{case:?}");
        assert_eq!(
            results[0].action,
            publish::RecoveryAction::Compensated,
            "{case:?}"
        );
        assert_eq!(std::fs::read(&path_a).unwrap(), original, "{case:?}");
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
        if let BeforeStaged::FirstFileStaged = case {
            assert!(
                std::fs::symlink_metadata(
                    fix.sandbox.resolve("music", "organized/a.flac").unwrap()
                )
                .is_err(),
                "{case:?}"
            );
            assert_eq!(track_row(&conn, "track-a"), row_a, "{case:?}");
            assert_eq!(
                std::fs::read(fix.sandbox.resolve("music", "staging/cover.jpg").unwrap()).unwrap(),
                b"cover-bytes",
                "{case:?}"
            );
            assert!(
                std::fs::symlink_metadata(
                    fix.sandbox.resolve("music", "organized/cover.jpg").unwrap()
                )
                .is_err(),
                "{case:?}"
            );
            assert!(
                JournalStore::new(&conn)
                    .active_bundles()
                    .unwrap()
                    .is_empty(),
                "{case:?}"
            );
        }
    }
}

/// Unwinding a file whose staged copy was never written leaves the file
/// it was to replace, even when that file holds the very bytes the write
/// would have placed.
#[test]
fn an_unwind_keeps_an_identical_file_it_never_replaced() {
    let fix = fixture("unwind-identical-replaced");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    bundle.items.truncate(1);
    bundle.items[0].sidecars.clear();
    bundle.items[0].managed_updates = TagUpdates::new();
    let source = std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap();
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, &source).unwrap();
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'organized/a.flac' WHERE id = 'track-s'",
            [],
        )
        .unwrap();
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(&source),
        track_id: Some("track-s".to_string()),
        recycle_to: fix.dir.join("bin/entry/a.flac").display().to_string(),
    });
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterTempWritten));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    // The process stopped before its staged copy reached the disk.
    for temp in hidden_leftovers(&fix.dir) {
        std::fs::remove_file(temp).unwrap();
    }

    let db = restart(&fix);

    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    assert_eq!(std::fs::read(&occupier).unwrap(), source);
}

/// A publisher stays open for days. Each write is timed when it is made,
/// and one still unsettled 24 hours later is listed as being retried, not
/// before, whatever midnight it crossed. A committed write whose cleanup
/// is pending is finished and is not listed.
#[test]
fn a_write_counts_as_stuck_after_24_hours() {
    use droppedneedle_library::management::recovery::retrying_bundles;

    const HOUR: i64 = 3_600_000;
    let fix = fixture("stuck-after-24-hours");
    let now = ManualClock::at(DAY_50_MS);
    let mut publisher = Publisher::new(
        fix.sandbox.clone(),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(now.clone()),
        blobs(&fix),
    );
    // Day 53, 23:00.
    let made = 53 * 86_400_000 + 23 * HOUR;
    now.set(made);
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let (sealed, live) = seal(&bundle);
    publisher.set_crash_point(Some(CrashPoint::AfterStage));
    publisher.publish(&sealed, &live, &docs).unwrap_err();
    drop(publisher);

    let conn = open_db(&fix);
    let stuck = |at: i64| -> Vec<String> {
        retrying_bundles(&conn, at)
            .unwrap()
            .into_iter()
            .map(|bundle| bundle.bundle_id)
            .collect()
    };
    assert!(
        stuck(made + 23 * HOUR).is_empty(),
        "23 hours, past midnight: not yet"
    );
    assert_eq!(stuck(made + 24 * HOUR), vec!["bundle-1".to_string()]);
    conn.execute(
        "UPDATE library_publish_journal SET state = 'cleanup_pending'",
        [],
    )
    .unwrap();
    assert!(
        stuck(made + 24 * HOUR).is_empty(),
        "a committed write is finished"
    );
}

/// A set-aside original whose journal rows are gone is reported once it
/// is more than a day old, and stays where it is. A file a row names, or
/// one young enough to belong to a publish in flight, is not reported. A
/// row names its file by root and path, so a library folder set to a new
/// path, or a folder whose name changed only in case, keeps it named. The
/// report is kept across a restart, and a file someone removed leaves it.
#[test]
fn leftover_pass_reports_old_unjournaled_hidden_files_and_keeps_them() {
    use droppedneedle_library::publish::session::LeftoverFiles;
    use droppedneedle_library::scan::models::EffectivePolicy;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};

    let fix = fixture("leftover-pass");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    publisher.publish(&sealed, &live, &docs).unwrap_err();
    drop(publisher);
    let hidden = hidden_leftovers(&fix.dir);
    assert!(!hidden.is_empty(), "the crash left set-aside originals");
    // Names other cleanups own are never reported.
    let music = fix.dir.join("music");
    let import = music.join(format!("{}import/task", publish::HIDDEN_PREFIX));
    std::fs::create_dir_all(&import).unwrap();
    std::fs::write(import.join("01.flac"), b"staged").unwrap();
    std::fs::create_dir_all(music.join(publish::place::PROBE_DIR)).unwrap();

    let conn = open_db(&fix);
    let db = restart(&fix);
    let roots = [Root::library("music", music.clone())];
    let now = std::time::SystemTime::now();
    let later = now + std::time::Duration::from_secs(2 * 86_400);
    let pass_over = |roots: &[Root], at| {
        let mut found =
            publish::recovery::find_leftovers(&db, roots, &Default::default(), at, &|| false)
                .unwrap()
                .expect("not cancelled");
        assert_eq!(found.len(), 1, "one root looked through");
        found.remove(0)
    };
    let pass = |at| pass_over(&roots, at);
    assert_eq!(pass(later).count, 0, "the journal names every hidden file");

    let moved = fix.dir.join("Music");
    std::fs::rename(&music, &moved).unwrap();
    std::fs::rename(moved.join("staging"), moved.join("Staging")).unwrap();
    assert_eq!(
        pass_over(&[Root::library("music", moved.clone())], later).count,
        0,
        "a root at a new path, its folder renamed in case, keeps its files named"
    );
    std::fs::rename(moved.join("Staging"), moved.join("staging")).unwrap();
    std::fs::rename(&moved, &music).unwrap();

    conn.execute("DELETE FROM library_publish_journal", [])
        .unwrap();
    assert_eq!(pass(now).count, 0, "a fresh hidden file is left alone");
    let report = pass(later);
    assert_eq!(report.count, hidden.len());
    let mut reported: Vec<PathBuf> = report
        .files
        .iter()
        .map(|rel| roots[0].dir.join(rel))
        .collect();
    reported.sort();
    let mut expected = hidden.clone();
    expected.sort();
    assert_eq!(reported, expected);
    assert!(
        hidden.iter().all(|path| path.exists()),
        "nothing is removed"
    );

    let registry = RootRegistry::new(
        vec![LibraryRoot::new(
            "music",
            music.clone(),
            EffectivePolicy::Automatic,
        )],
        true,
        "rev-1",
    );
    let at = later
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let clock = std::sync::Arc::new(ManualClock::at(at));
    let checked = LeftoverFiles::new(db.clone(), clock.clone())
        .check(&registry, &|| false)
        .unwrap();
    assert_eq!(checked, Some(hidden.len()));
    drop(db);
    let kept = LeftoverFiles::new(restart(&fix), clock.clone());
    let report = kept.report(&registry).unwrap();
    assert_eq!(report.count, hidden.len(), "the report outlives a restart");
    assert_eq!(report.files.len(), hidden.len());

    // A share that dropped out leaves its mount point empty: the list stays.
    let aside = fix.dir.join("music-aside");
    std::fs::rename(&music, &aside).unwrap();
    std::fs::create_dir(&music).unwrap();
    clock.advance(7 * 60 * 60 * 1000);
    kept.check(&registry, &|| false).unwrap();
    assert_eq!(
        kept.report(&registry).unwrap().count,
        hidden.len(),
        "an empty library folder keeps its list"
    );
    std::fs::remove_dir(&music).unwrap();
    std::fs::rename(&aside, &music).unwrap();

    std::fs::remove_file(&expected[0]).unwrap();
    kept.check(&registry, &|| false).unwrap();
    let report = kept.report(&registry).unwrap();
    assert_eq!(report.count, hidden.len() - 1, "a removed file leaves it");
    assert!(
        report
            .files
            .iter()
            .all(|file| music.join(&file.rel_path) != expected[0])
    );
}

/// What turns up at a move's destination after it staged, before it placed.
#[derive(Debug, Clone, Copy)]
enum Planted {
    /// Another program's bytes.
    ForeignBytes,
    /// The user's own copy of the source.
    UsersCopy,
    /// A symlink to a file outside the library.
    Symlink,
}

/// A move stopped after staging whose destination then holds another file
/// never touches that file at recovery: foreign bytes or the user's copy
/// unwind the bundle once with the sources home, and a symlink leaves the
/// bundle for an administrator with its target untouched.
#[test]
fn another_file_at_an_unplaced_destination_is_never_touched() {
    use std::os::unix::fs::MetadataExt as _;
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for case in [Planted::ForeignBytes, Planted::UsersCopy, Planted::Symlink] {
        let fix = fixture("planted-dest");
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(CrashPoint::AfterStage));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(_)),
            "{case:?}: got {err:?}"
        );
        drop(publisher);

        let dest_a = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
        let dest_b = fix.sandbox.resolve("music", "organized/b.flac").unwrap();
        std::fs::create_dir_all(dest_a.parent().unwrap()).unwrap();
        let canary = fix.dir.join("canary.bin");
        let mut copy_inode = 0;
        match case {
            Planted::ForeignBytes => std::fs::write(&dest_a, b"external-file").unwrap(),
            Planted::UsersCopy => {
                let source = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
                std::fs::copy(&source, &dest_b).unwrap();
                copy_inode = std::fs::metadata(&dest_b).unwrap().ino();
            }
            Planted::Symlink => {
                std::fs::write(&canary, b"canary").unwrap();
                std::os::unix::fs::symlink(&canary, &dest_a).unwrap();
            }
        }

        let db = restart(&fix);
        let conn = open_db(&fix);
        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(results.len(), 1, "{case:?}");
        match case {
            Planted::ForeignBytes => {
                assert!(
                    matches!(results[0].action, publish::RecoveryAction::Compensated),
                    "{case:?}: got {:?}",
                    results[0].action
                );
                assert_eq!(
                    std::fs::read(&dest_a).unwrap(),
                    b"external-file",
                    "{case:?}"
                );
                assert_eq!(
                    std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap(),
                    original,
                    "{case:?}"
                );
                assert_eq!(read_revision(&conn).unwrap(), start_revision(), "{case:?}");
            }
            Planted::UsersCopy => {
                assert_eq!(
                    results[0].action,
                    publish::RecoveryAction::Compensated,
                    "{case:?}"
                );
                assert!(std::fs::read(&dest_b).unwrap() == original, "{case:?}");
                assert_eq!(
                    std::fs::metadata(&dest_b).unwrap().ino(),
                    copy_inode,
                    "{case:?}: the copy is never replaced"
                );
                for rel in ["staging/a.flac", "staging/b.flac"] {
                    let path = fix.sandbox.resolve("music", rel).unwrap();
                    assert!(
                        std::fs::read(&path).unwrap() == original,
                        "{case:?}: {rel} is home"
                    );
                }
                assert!(dest_a.symlink_metadata().is_err(), "{case:?}");
                assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
                let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
                assert!(
                    journals
                        .iter()
                        .all(|journal| journal.state == JournalState::Compensated),
                    "{case:?}"
                );
                let again = reconcile(&db, &fix.sandbox).unwrap();
                assert!(
                    again.is_empty(),
                    "{case:?}: a second pass finds nothing to do"
                );
            }
            Planted::Symlink => {
                assert!(
                    matches!(
                        results[0].action,
                        publish::RecoveryAction::NeedsAttention(_)
                    ),
                    "{case:?}: got {:?}",
                    results[0].action
                );
                assert_eq!(std::fs::read(&canary).unwrap(), b"canary", "{case:?}");
                assert_eq!(read_revision(&conn).unwrap(), start_revision(), "{case:?}");
            }
        }
    }
}

#[test]
fn occupied_destination_is_never_overwritten() {
    let fix = fixture("occupied");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"existing-library-file").unwrap();
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::Collision(_)), "got {err:?}");
    assert_eq!(std::fs::read(&occupier).unwrap(), b"existing-library-file");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A row the catalog still lists as indexed at the destination, whose
/// file went before any scan saw it, is not given up: the commit fails
/// and compensates, and nothing moves.
#[test]
fn an_indexed_row_on_the_destination_fails_the_commit() {
    let fix = fixture("indexed-occupant");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    seed_track(&fix, "stale", "organized/a.flac", "indexed", None);
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::Catalog(_)), "got {err:?}");
    drop(publisher);

    let conn = open_db(&fix);
    assert_eq!(
        track_row(&conn, "stale"),
        ("organized/a.flac".to_string(), "indexed".to_string(), None)
    );
    for item in bundle.items.iter() {
        assert_eq!(track_row(&conn, &item.track_id).0, item.source_rel);
        let source = fix.sandbox.resolve("music", &item.source_rel).unwrap();
        assert_eq!(
            sha256_hex(&std::fs::read(&source).unwrap()),
            item.fingerprint.sha256
        );
        let dest = fix.sandbox.resolve("music", &item.dest_rel).unwrap();
        assert!(dest.symlink_metadata().is_err(), "nothing placed");
    }
    assert_eq!(read_revision(&conn).unwrap(), start_revision());
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A file another program creates at the destination after the publisher's
/// last check is never replaced, whether the file is placed by the
/// no-replace rename or by link-then-unlink (the step an NFS library
/// takes). The bundle reports a collision and nothing of the user's is
/// lost.
#[test]
fn late_occupier_survives_placement() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for (kind, skip_rename) in [
        (PlanKind::Move, false),
        (PlanKind::Move, true),
        (PlanKind::SamePath, false),
        (PlanKind::SamePath, true),
    ] {
        let case = format!("{kind:?} skip_rename={skip_rename}");
        let fix = fixture("late-occupier");
        let (bundle, docs) = two_track_bundle(&fix, kind);
        let (sealed, live) = seal(&bundle);
        let target = fix
            .sandbox
            .resolve("music", &bundle.items[0].dest_rel)
            .unwrap();
        let mut publisher = open_publisher(&fix);
        publisher.set_place_seams(Seams {
            skip_rename,
            ..Seams::default()
        });
        let planted = target.clone();
        publisher.set_before_place(Some(Box::new(move |dest| {
            if dest == planted {
                std::fs::write(dest, b"arrived-late").unwrap();
            }
        })));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::Collision(_)),
            "{case}: got {err:?}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"arrived-late", "{case}");

        let journals = JournalStore::new(&open_db(&fix))
            .bundle("bundle-1")
            .unwrap();
        match kind {
            PlanKind::Move => {
                for rel in ["staging/a.flac", "staging/b.flac"] {
                    let source = fix.sandbox.resolve("music", rel).unwrap();
                    assert_eq!(std::fs::read(source).unwrap(), original, "{case}");
                }
                assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
                assert!(
                    journals
                        .iter()
                        .all(|journal| journal.state == JournalState::Compensated),
                    "{case}"
                );
            }
            PlanKind::SamePath => {
                // The original cannot go home: it waits under its backup
                // name, untouched.
                let backup = journals[0].backup.as_deref().expect("backup journaled");
                assert_eq!(std::fs::read(backup).unwrap(), original, "{case}");
                assert_eq!(journals[0].state, JournalState::NeedsAttention, "{case}");
                let other = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
                assert_eq!(std::fs::read(other).unwrap(), original, "{case}");
            }
        }
        assert_eq!(
            read_revision(&open_db(&fix)).unwrap(),
            start_revision(),
            "{case}"
        );
    }
}

/// A placement that stopped between the link and the unlink leaves the
/// staged file under two names. Recovery, taking whichever step the disk
/// offers, sees one file, drops the hidden name and finishes the bundle.
#[test]
fn interrupted_link_is_finished_by_recovery() {
    use std::os::unix::fs::MetadataExt as _;
    for kind in [PlanKind::Move, PlanKind::SamePath] {
        let fix = fixture("link-interrupted");
        let (bundle, docs) = two_track_bundle(&fix, kind);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_place_seams(Seams {
            skip_rename: true,
            stop_after_link: true,
            ..Seams::default()
        });
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(_)),
            "{kind:?}: got {err:?}"
        );
        drop(publisher);

        let db = restart(&fix);

        let conn = open_db(&fix);
        let first = JournalStore::new(&conn)
            .bundle("bundle-1")
            .unwrap()
            .remove(0);
        assert_eq!(first.state, JournalState::Staged);
        let dest = fix
            .sandbox
            .resolve(&first.dest_root, &first.dest_rel)
            .unwrap();
        assert_eq!(
            std::fs::metadata(&first.staged).unwrap().ino(),
            std::fs::metadata(&dest).unwrap().ino(),
            "{kind:?}: linked, not yet unlinked"
        );

        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(
            results[0].action,
            publish::RecoveryAction::ResumedCommitted,
            "{kind:?}"
        );
        for item in bundle.items.iter() {
            let dest = fix
                .sandbox
                .resolve(&item.dest_root, &item.dest_rel)
                .unwrap();
            assert_staged(&dest, &item.track_id);
            assert_eq!(std::fs::metadata(&dest).unwrap().nlink(), 1, "{kind:?}");
        }
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{kind:?}");
        let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Cleaned),
            "{kind:?}"
        );
        assert_eq!(read_revision(&conn).unwrap(), start_revision() + 1);
    }
}

/// What a committed move's first destination holds when recovery runs.
#[derive(Debug, Clone, Copy)]
enum AtCommittedDest {
    /// The user's newer file, with the staged copy still there.
    UsersFile,
    /// Nothing, with the staged copy still there.
    Free,
    /// A symlink to a file outside the library.
    Symlink,
}

/// After the commit, recovery restores a missing output from a staged
/// copy that is still there, but only onto a free name. A destination
/// holding anything else is the user's: both files stay and the bundle
/// waits for an administrator. A destination swapped for a symlink fails
/// closed: the link's target keeps its bytes, the sources are not cleaned
/// through it, and once the real output is back the next pass finishes.
#[test]
fn a_committed_output_is_restored_only_onto_a_free_name() {
    for case in [
        AtCommittedDest::UsersFile,
        AtCommittedDest::Free,
        AtCommittedDest::Symlink,
    ] {
        let fix = fixture("committed-restore");
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
        assert!(
            matches!(
                publisher.publish(&sealed, &live, &docs),
                Err(PublishError::InjectedCrash(_))
            ),
            "{case:?}"
        );
        drop(publisher);

        let db = restart(&fix);

        let conn = open_db(&fix);
        let first = JournalStore::new(&conn)
            .bundle("bundle-1")
            .unwrap()
            .remove(0);
        assert_eq!(first.state, JournalState::Committed, "{case:?}");

        if let AtCommittedDest::Symlink = case {
            let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
            let staged_bytes = std::fs::read(&dest).unwrap();
            std::fs::remove_file(&dest).unwrap();
            let canary = fix.dir.join("canary.bin");
            std::fs::write(&canary, b"canary").unwrap();
            std::os::unix::fs::symlink(&canary, &dest).unwrap();

            let results = reconcile(&db, &fix.sandbox).unwrap();
            assert!(
                matches!(&results[0].action, publish::RecoveryAction::Deferred(reason) if reason.contains("symlink")),
                "{case:?}: got {results:?}"
            );
            assert_eq!(std::fs::read(&canary).unwrap(), b"canary", "{case:?}");
            let source = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
            assert!(
                source.is_file(),
                "{case:?}: source was cleaned through a symlink"
            );

            std::fs::remove_file(&dest).unwrap();
            std::fs::write(&dest, &staged_bytes).unwrap();
            let results = reconcile(&db, &fix.sandbox).unwrap();
            assert_eq!(results.len(), 1, "{case:?}");
            assert_eq!(
                results[0].action,
                publish::RecoveryAction::CleanupFinished,
                "{case:?}"
            );
            continue;
        }

        let dest = fix
            .sandbox
            .resolve(&first.dest_root, &first.dest_rel)
            .unwrap();
        let staged_bytes = std::fs::read(&dest).unwrap();
        std::fs::write(&first.staged, &staged_bytes).unwrap();
        std::fs::remove_file(&dest).unwrap();
        let occupied = matches!(case, AtCommittedDest::UsersFile);
        if occupied {
            std::fs::write(&dest, b"users-newer-file").unwrap();
        }

        let results = reconcile(&db, &fix.sandbox).unwrap();
        if occupied {
            assert!(
                matches!(
                    results[0].action,
                    publish::RecoveryAction::NeedsAttention(_)
                ),
                "{case:?}: got {:?}",
                results[0].action
            );
            assert_eq!(
                std::fs::read(&dest).unwrap(),
                b"users-newer-file",
                "{case:?}"
            );
            assert_eq!(
                std::fs::read(&first.staged).unwrap(),
                staged_bytes,
                "{case:?}"
            );
        } else {
            assert_eq!(
                results[0].action,
                publish::RecoveryAction::CleanupFinished,
                "{case:?}"
            );
            assert_eq!(std::fs::read(&dest).unwrap(), staged_bytes, "{case:?}");
            assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
        }
    }
}

/// An unwind never calls a row compensated while its set-aside original
/// is still under the hidden backup name: a backup whose bytes changed
/// stays where it is, with the published file, for an administrator.
#[test]
fn unwind_keeps_a_backup_it_cannot_restore() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("unwind-backup-changed");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let first_dest = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let second_dest = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    let mut publisher = open_publisher(&fix);
    let late = second_dest.clone();
    let first_backup = fix
        .sandbox
        .backup_path_for(&first_dest, "bundle-1-000-audio")
        .unwrap();
    publisher.set_before_place(Some(Box::new(move |dest| {
        if dest != late {
            return;
        }
        // The first file is published by now. Its backup is tampered with,
        // then a late occupier fails the second file and so the bundle.
        std::fs::write(&first_backup, b"tampered").unwrap();
        std::fs::write(dest, b"arrived-late").unwrap();
    })));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::Collision(_)), "got {err:?}");

    let journals = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    let first_backup = journals[0].backup.as_deref().expect("backup journaled");
    assert_eq!(journals[0].state, JournalState::NeedsAttention);
    assert_eq!(std::fs::read(first_backup).unwrap(), b"tampered");
    assert_staged(&first_dest, "track-a");
    let second_backup = journals[1].backup.as_deref().expect("backup journaled");
    assert_eq!(journals[1].state, JournalState::NeedsAttention);
    assert_eq!(std::fs::read(second_backup).unwrap(), original);
    assert_eq!(std::fs::read(&second_dest).unwrap(), b"arrived-late");
}

/// The two unwinds that do finish. A backup path that was journaled but
/// never used leaves nothing to restore. A put-back that linked the
/// original home and stopped before the unlink is finished by removing
/// the hidden name. Both end compensated with every original in place.
#[test]
fn unwind_finishes_when_no_backup_is_left() {
    use std::os::unix::fs::MetadataExt as _;
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for put_back_interrupted in [false, true] {
        let case = format!("put_back_interrupted={put_back_interrupted}");
        let fix = fixture("unwind-finishes");
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(if put_back_interrupted {
            CrashPoint::BeforeCatalogCommit
        } else {
            CrashPoint::AfterBackupJournaled
        }));
        assert!(matches!(
            publisher.publish(&sealed, &live, &docs),
            Err(PublishError::InjectedCrash(_))
        ));
        drop(publisher);

        let db = restart(&fix);

        let conn = open_db(&fix);
        let first = JournalStore::new(&conn)
            .bundle("bundle-1")
            .unwrap()
            .remove(0);
        let backup = first.backup.as_deref().expect("backup journaled");
        let dest = fix
            .sandbox
            .resolve(&first.dest_root, &first.dest_rel)
            .unwrap();
        if put_back_interrupted {
            // An unwind removed the published copy and linked the original
            // home, then stopped.
            std::fs::remove_file(&dest).unwrap();
            std::fs::hard_link(backup, &dest).unwrap();
        } else {
            // With the staged copy gone the bundle cannot resume.
            assert!(std::fs::symlink_metadata(backup).is_err());
            std::fs::remove_file(&first.staged).unwrap();
        }

        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(
            results[0].action,
            publish::RecoveryAction::Compensated,
            "{case}"
        );
        for rel in ["staging/a.flac", "staging/b.flac"] {
            let path = fix.sandbox.resolve("music", rel).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), original, "{case}");
            assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 1, "{case}");
        }
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
        let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Compensated),
            "{case}"
        );
        assert_eq!(read_revision(&conn).unwrap(), start_revision());
    }
}

/// An unwind that stopped between two rows is finished as an unwind. The
/// row it had not reached still looks ready to commit, but its sibling is
/// already compensated, so the bundle can never commit: both originals go
/// home and the bundle is settled for good.
#[test]
fn recovery_finishes_an_unwind_that_stopped_between_rows() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("unwind-between-rows");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let second_dest = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    let mut publisher = open_publisher(&fix);
    // A scan rewrites track-b's row while the files are placed, so the
    // commit fails with both files published and both originals set aside.
    let db_path = fix.db_path.clone();
    publisher.set_before_place(Some(Box::new(move |dest| {
        if dest == second_dest {
            let conn = droppedneedle_kernel::db::open_connection(&db_path).unwrap();
            conn.execute(
                "UPDATE local_tracks SET stat_revision = '1:1' WHERE id = 'track-b'",
                [],
            )
            .unwrap();
        }
    })));
    publisher.set_crash_point(Some(CrashPoint::AfterFirstUnwind));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
    let journals = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    assert_eq!(journals[0].state, JournalState::Compensated);
    assert_eq!(journals[1].state, JournalState::Published);
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    for rel in ["staging/a.flac", "staging/b.flac"] {
        let path = fix.sandbox.resolve("music", rel).unwrap();
        assert!(std::fs::read(&path).unwrap() == original, "{rel} is home");
    }
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    assert!(
        journals
            .iter()
            .all(|journal| journal.state == JournalState::Compensated)
    );
    let again = reconcile(&db, &fix.sandbox).unwrap();
    assert!(again.is_empty(), "a second pass finds nothing to do");
}

/// An unwind that finds no safe way to put an original back moves nothing
/// more. Recovery keeps to that when the unwind stopped before every row
/// was marked: the next file keeps its placed copy and its backup, and
/// needs attention with the rest.
#[test]
fn recovery_moves_nothing_after_a_put_back_with_no_safe_way() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("unwind-no-way-back");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    let store = JournalStore::new(&conn);
    let first = store.bundle("bundle-1").unwrap().remove(0);
    // As that unwind leaves its row: the placed copy is off the name, the
    // original is still under its backup name.
    let first_dest = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    std::fs::remove_file(&first_dest).unwrap();
    assert!(
        db.write_durable(DurableLane::Background, "test.flag", |tx| {
            publish::JournalWriter::new(tx).transition(
                &first.id,
                first.state,
                JournalState::NeedsAttention,
            )
        })
        .unwrap()
    );

    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert!(
        matches!(
            results[0].action,
            publish::RecoveryAction::NeedsAttention(_)
        ),
        "got {:?}",
        results[0].action
    );
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    for journal in journals.iter() {
        assert_eq!(journal.state, JournalState::NeedsAttention);
        let backup = journal.backup.as_deref().expect("backup journaled");
        assert!(std::fs::read(backup).unwrap() == original);
    }
    assert!(first_dest.symlink_metadata().is_err());
    let second_dest = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    assert_staged(&second_dest, "track-b");
}

/// A resume that cannot set an original aside unwinds the bundle, as a
/// publish does. The file resumed just before it gets its original back
/// under its own name. The refused file never moved, and the foreign file
/// under its backup name is kept, so that row alone needs attention.
#[test]
fn a_refused_set_aside_during_resume_unwinds_the_bundle() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("resume-aside-refused");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterStage));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    let second = JournalStore::new(&conn)
        .bundle("bundle-1")
        .unwrap()
        .remove(1);
    let second_dest = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    let taken = fix
        .sandbox
        .backup_path_for(&second_dest, &second.id)
        .unwrap();
    std::fs::write(&taken, b"not-ours").unwrap();

    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert!(
        matches!(
            &results[0].action,
            publish::RecoveryAction::NeedsAttention(reason)
                if reason.contains("the hidden name is taken")
        ),
        "got {:?}",
        results[0].action
    );
    for rel in ["staging/a.flac", "staging/b.flac"] {
        let path = fix.sandbox.resolve("music", rel).unwrap();
        assert!(std::fs::read(&path).unwrap() == original, "{rel} is home");
    }
    assert_eq!(std::fs::read(&taken).unwrap(), b"not-ours");
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    assert_eq!(journals[0].state, JournalState::Compensated);
    let first_backup = journals[0].backup.as_deref().expect("backup journaled");
    assert!(std::fs::symlink_metadata(first_backup).is_err());
    assert_eq!(journals[1].state, JournalState::NeedsAttention);
}

/// A resume that finds no safe way to place a file unwinds the bundle, as
/// a publish does: the file placed before the stop comes off its new name
/// and every file is where it was, under its own name.
#[test]
fn a_refused_placement_during_resume_unwinds_the_bundle() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("resume-place-refused");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterFirstRename));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
    drop(publisher);
    let placed = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    assert_staged(&placed, "track-a");

    let db = restart(&fix);

    let conn = open_db(&fix);
    let no_safe_step = Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    };
    let results = reconcile_with_seams(&db, &fix.sandbox, no_safe_step).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    assert!(placed.symlink_metadata().is_err(), "the placed copy is off");
    for rel in ["staging/a.flac", "staging/b.flac"] {
        let path = fix.sandbox.resolve("music", rel).unwrap();
        assert!(std::fs::read(&path).unwrap() == original, "{rel} is home");
    }
    let cover = fix.sandbox.resolve("music", "staging/cover.jpg").unwrap();
    assert_eq!(std::fs::read(cover).unwrap(), b"cover-bytes");
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let journals = JournalStore::new(&conn).bundle("bundle-1").unwrap();
    assert!(
        journals
            .iter()
            .all(|journal| journal.state == JournalState::Compensated)
    );
}

/// A same-path row with no tag change stages the file's own bytes. When
/// an earlier row fails the bundle before that row is placed, the unwind
/// must not take the user's untouched file for the staged copy.
#[test]
fn unwind_keeps_an_original_that_was_never_set_aside() {
    use std::os::unix::fs::MetadataExt as _;
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let fix = fixture("unwind-unchanged");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    for item in bundle.items.iter_mut() {
        item.managed_updates = TagUpdates::new();
    }
    let (sealed, live) = seal(&bundle);
    let first = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let second = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    let inode = std::fs::metadata(&second).unwrap().ino();
    let mut publisher = open_publisher(&fix);
    let late = first.clone();
    publisher.set_before_place(Some(Box::new(move |dest| {
        if dest == late {
            std::fs::write(dest, b"arrived-late").unwrap();
        }
    })));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::Collision(_)), "got {err:?}");

    assert_eq!(std::fs::read(&second).unwrap(), original);
    assert_eq!(std::fs::metadata(&second).unwrap().ino(), inode);
    let journals = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    assert_eq!(journals[1].state, JournalState::Compensated);
    assert!(std::fs::symlink_metadata(&journals[1].staged).is_err());
}

/// A file neither safe step can place is left alone on a root whose
/// probe found a safe step: check-then-rename is not a fallback there.
/// Only a root probed as having neither step places that way.
#[test]
fn check_then_rename_needs_a_check_root() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let no_safe_step = Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    };
    for mode in [PlacementMode::Rename, PlacementMode::Check] {
        let fix = fixture("no-safe-step");
        fix.sandbox.set_placement_mode("music", mode);
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_place_seams(no_safe_step);
        let outcome = publisher.publish(&sealed, &live, &docs);
        if mode == PlacementMode::Check {
            assert_eq!(outcome.unwrap(), PublishOutcome::Committed);
            let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
            assert_staged(&dest, "track-a");
            continue;
        }
        let err = outcome.unwrap_err();
        assert!(
            matches!(&err, PublishError::NoSafePlacement(text) if text.message == publish::place::NO_SAFE_METHOD),
            "got {err:?}"
        );
        for rel in ["staging/a.flac", "staging/b.flac"] {
            let source = fix.sandbox.resolve("music", rel).unwrap();
            assert_eq!(std::fs::read(source).unwrap(), original);
        }
        let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
        assert!(dest.symlink_metadata().is_err(), "nothing was placed");
        assert!(hidden_leftovers(&fix.dir).is_empty());
    }
}

/// A tagger can save a file after the publisher last read it and before
/// the file is set aside for a write in place. The newer file is never
/// lost or left under a hidden name: it goes back under its own name and
/// the bundle fails with a collision. The same holds on a disk without a
/// no-replace rename, where the file is set aside by a plain rename.
#[test]
fn a_file_replaced_before_its_set_aside_goes_back() {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for skip_rename in [false, true] {
        let case = format!("skip_rename={skip_rename}");
        let fix = fixture("aside-replaced");
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
        let (sealed, live) = seal(&bundle);
        let target = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let mut publisher = open_publisher(&fix);
        publisher.set_place_seams(Seams {
            skip_rename,
            ..Seams::default()
        });
        let saved = target.clone();
        publisher.set_before_set_aside(Some(Box::new(move |dest| {
            if dest == saved {
                // As a tagger saves: a new file renamed over the old one.
                let temp = dest.with_extension("tagger");
                std::fs::write(&temp, b"saved-by-a-tagger").unwrap();
                std::fs::rename(&temp, dest).unwrap();
            }
        })));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::Collision(_)),
            "{case}: got {err:?}"
        );

        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"saved-by-a-tagger",
            "{case}"
        );
        let other = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
        assert!(std::fs::read(other).unwrap() == original, "{case}");
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
        let journals = JournalStore::new(&open_db(&fix))
            .bundle("bundle-1")
            .unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Compensated),
            "{case}"
        );
        assert_eq!(
            read_revision(&open_db(&fix)).unwrap(),
            start_revision(),
            "{case}"
        );
    }
}

/// A file written in place is set aside first, so it has to be able to
/// come back. Where neither safe step works for it, it is refused before
/// anything moves: the original keeps its own name, nothing hidden is
/// left, and the error names the file.
#[test]
fn a_file_that_could_not_come_back_is_never_set_aside() {
    use std::os::unix::fs::MetadataExt as _;
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let no_safe_step = Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    };
    for mode in [PlacementMode::Rename, PlacementMode::Link] {
        let fix = fixture("aside-refused");
        fix.sandbox.set_placement_mode("music", mode);
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
        let (sealed, live) = seal(&bundle);
        let first = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let inode = std::fs::metadata(&first).unwrap().ino();
        let mut publisher = open_publisher(&fix);
        publisher.set_place_seams(no_safe_step);
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();

        for rel in ["staging/a.flac", "staging/b.flac"] {
            let path = fix.sandbox.resolve("music", rel).unwrap();
            assert!(
                std::fs::read(path).is_ok_and(|bytes| bytes == original),
                "{mode:?}: {rel} is in place"
            );
        }
        assert_eq!(
            std::fs::metadata(&first).unwrap().ino(),
            inode,
            "{mode:?}: never moved"
        );
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{mode:?}");
        assert!(
            matches!(&err, PublishError::NotLinkable(text) if text.message.contains("\"staging/a.flac\"")),
            "{mode:?}: got {err:?}"
        );
        let journals = JournalStore::new(&open_db(&fix))
            .bundle("bundle-1")
            .unwrap();
        assert!(
            journals
                .iter()
                .all(|journal| journal.state == JournalState::Compensated),
            "{mode:?}"
        );
    }
}

/// A planned replacement sets the file in the way aside under the
/// journal. A crash before the commit resumes; the replaced file reaches
/// the recycle bin only after the commit, and its track is retired as
/// missing in the same transaction.
#[test]
fn replacement_recycles_only_after_commit() {
    let fix = fixture("replace");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"replaced-library-file").unwrap();
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'organized/a.flac' WHERE id = 'track-s'",
            [],
        )
        .unwrap();
    let bin = fix.dir.join("bin/entry/a.flac");
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(b"replaced-library-file"),
        track_id: Some("track-s".to_string()),
        recycle_to: bin.display().to_string(),
    });
    open_db(&fix)
        .execute(
            "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
             VALUES ('track-s', ?1)",
            [sha256_hex(b"replaced-library-file")],
        )
        .unwrap();
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterFirstRename));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    assert!(!bin.exists(), "nothing is recycled before the commit");
    assert!(
        hidden_leftovers(&fix.dir)
            .iter()
            .any(|path| std::fs::read(path).ok().as_deref()
                == Some(b"replaced-library-file".as_slice())),
        "set aside, not gone"
    );

    let db = restart(&fix);

    let conn = open_db(&fix);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::ResumedCommitted);
    assert_staged(&occupier, "track-a");
    assert_eq!(std::fs::read(&bin).unwrap(), b"replaced-library-file");
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let retired: (String, String) = conn
        .query_row(
            "SELECT availability, file_path FROM local_tracks WHERE id = 'track-s'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(retired, ("missing".to_string(), bin.display().to_string()));

    // The retired row's record goes with its file, so a file added by hand
    // to the album ('t', no record) does not stand in for it; nor for an
    // excluded row. A row whose file went missing still counts.
    let recorded: Option<String> = conn
        .query_row(
            "SELECT written_sha256 FROM library_track_management_state \
             WHERE local_track_id = 'track-s'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, None, "the retired row keeps no record");
    let stands_in = |conn: &Connection| {
        publish::record::changed_since_written(conn, "t", "music", "s.flac", "added-by-hand")
            .unwrap()
    };
    assert!(!stands_in(&conn));
    conn.execute(
        "UPDATE local_tracks SET availability = 'excluded' WHERE id = 'track-b'",
        [],
    )
    .unwrap();
    assert!(!stands_in(&conn), "an excluded row is no stand-in");
    conn.execute(
        "UPDATE local_tracks SET availability = 'missing' WHERE id = 'track-b'",
        [],
    )
    .unwrap();
    assert!(stands_in(&conn), "a missing written file is");
}

/// A generated file lands only on an empty path, and a later bundle takes
/// it away again (set aside, then deleted after the commit) only while it
/// still holds the bytes that were written.
#[test]
fn generated_files_land_and_go_away_journaled() {
    let fix = fixture("generated");
    let cover = b"generated-cover-bytes".to_vec();
    let sha = undo_put(&fix, &cover);
    let output = publish::GeneratedOutput {
        dest_root: "music".to_string(),
        dest_rel: "staging/cover.jpg".to_string(),
        sha256: sha.clone(),
        size: cover.len() as u64,
        kind: OutputKind::Artwork,
        replaces: None,
        put_back: false,
    };
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.outputs.push(output.clone());
    let bundle = plan_bundle("bundle-gen", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();
    let path = fix.sandbox.resolve("music", "staging/cover.jpg").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), cover);
    assert_eq!(
        outputs_follow_the_rule(&open_db(&fix)),
        1,
        "kept at the commit"
    );

    // Taking it away: a crash after it was set aside unwinds or finishes,
    // never loses it half way.
    let fp = FileFingerprint {
        size: std::fs::metadata(fix.sandbox.resolve("music", "staging/a.flac").unwrap())
            .unwrap()
            .len(),
        sha256: sha256_hex(
            &std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap(),
        ),
        stat: None,
    };
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    item.managed_updates = TagUpdates::new();
    item.removals.push(output);
    let bundle = PlanBundle {
        id: "bundle-undo".to_string(),
        items: vec![item],
        ..bundle
    };
    let (sealed, live) = seal(&bundle);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    assert!(!path.exists(), "set aside before the commit");
    let db = restart(&fix);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::ResumedCommitted);
    assert!(!path.exists(), "gone after the commit");
    assert_eq!(
        outputs_follow_the_rule(&open_db(&fix)),
        1,
        "taking a file away keeps the run that made it"
    );
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

const IMPORTED_COVER: &[u8] = b"imported-cover-of-another-record";
const ARCHIVE_COVER: &[u8] = b"archive-cover-bytes";

/// How [`replace_cover`] runs its publish.
#[derive(Default)]
struct CoverRun {
    /// Make the commit fail.
    break_commit: bool,
    /// Stop the publish there.
    crash: Option<CrashPoint>,
    /// The cover is one Undo brings back.
    put_back: bool,
    /// Publish over this sandbox, made from the fixture, instead of the
    /// fixture's own.
    sandbox: Option<fn(&Fixture) -> Sandbox>,
}

/// Publish a same-path retag whose plan writes the archive's cover over
/// `staging/cover.jpg`, which holds `on_disk` (mode 0640) and is expected
/// to hold [`IMPORTED_COVER`]. Answers the fixture, the cover's path, its
/// bin entry and the publish's result.
fn replace_cover(
    name: &str,
    on_disk: &[u8],
    run: CoverRun,
) -> (Fixture, PathBuf, PathBuf, Result<(), PublishError>) {
    use std::os::unix::fs::PermissionsExt as _;
    let fix = fixture(name);
    let sha = undo_put(&fix, ARCHIVE_COVER);
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let path = fix.sandbox.resolve("music", "staging/cover.jpg").unwrap();
    std::fs::write(&path, on_disk).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let bin = fix.dir.join("bin/entry/cover.jpg");
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.outputs.push(publish::GeneratedOutput {
        dest_root: "music".to_string(),
        dest_rel: "staging/cover.jpg".to_string(),
        sha256: sha,
        size: ARCHIVE_COVER.len() as u64,
        kind: OutputKind::Artwork,
        replaces: Some(publish::Replacement {
            sha256: sha256_hex(IMPORTED_COVER),
            track_id: None,
            recycle_to: bin.display().to_string(),
        }),
        put_back: run.put_back,
    });
    let bundle = plan_bundle(format!("bundle-{name}"), vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let mut publisher = Publisher::new(
        run.sandbox
            .map_or_else(|| fix.sandbox.clone(), |make| make(&fix)),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    if run.break_commit {
        let db_path = fix.db_path.clone();
        publisher.set_before_place(Some(Box::new(move |_| {
            droppedneedle_kernel::db::open_connection(&db_path)
                .unwrap()
                .execute(
                    "UPDATE local_tracks SET relative_path = 'elsewhere/a.flac' \
                     WHERE id = 'track-a'",
                    [],
                )
                .unwrap();
        })));
    }
    publisher.set_crash_point(run.crash);
    let published = publisher.publish(&sealed, &live, &docs);
    (fix, path, bin, published.map(|_| ()))
}

/// A generated cover may replace the one file it names: a cover that came
/// with imported files, which the archive's cover replaces. The old one is
/// set aside under the journal and reaches its recycle bin only after the
/// commit, its bytes kept for undo and, as the cover the album came with,
/// as the track's original; the new one keeps its permission bits. A
/// publish that unwinds puts it back; one that changed since planning is
/// never touched, nor is one whose bin is unknown or missing. A cover
/// Undo brings back is not recorded as generated.
#[test]
fn a_generated_cover_replaces_the_imported_one_through_the_bin() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fix, path, bin, published) =
        replace_cover("cover-replace", IMPORTED_COVER, CoverRun::default());
    published.expect("the cover replaces the imported one");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        ARCHIVE_COVER,
        "the archive's cover is in place"
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640,
        "it keeps the replaced file's permission bits"
    );
    assert_eq!(
        std::fs::read(&bin).unwrap(),
        IMPORTED_COVER,
        "the imported one is in the bin"
    );
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let conn = open_db(&fix);
    let kept: (String, String, String) = conn
        .query_row(
            "SELECT root_id, rel, blob_sha256 FROM library_publish_cover_baselines \
             WHERE track_id = 'track-a'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        kept,
        (
            "music".to_owned(),
            "staging/cover.jpg".to_owned(),
            sha256_hex(IMPORTED_COVER)
        )
    );
    let owners: Vec<String> = conn
        .prepare("SELECT owner_kind FROM library_publish_blob_refs WHERE sha256 = ?1 ORDER BY 1")
        .unwrap()
        .query_map([sha256_hex(IMPORTED_COVER)], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        owners,
        ["baseline", "operation"],
        "kept for undo and restore"
    );
    assert_eq!(outputs_follow_the_rule(&conn), 1);

    let (fix, path, bin, published) = replace_cover(
        "cover-replace-unwind",
        IMPORTED_COVER,
        CoverRun {
            break_commit: true,
            ..CoverRun::default()
        },
    );
    assert!(published.is_err());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        IMPORTED_COVER,
        "an unwind puts it back"
    );
    assert!(!bin.exists(), "nothing reaches the bin");
    assert!(hidden_leftovers(&fix.dir).is_empty());

    let (fix, path, bin, published) = replace_cover(
        "cover-replace-changed",
        b"edited-since-planning",
        CoverRun::default(),
    );
    assert!(matches!(published, Err(PublishError::Validation(_))));
    assert_eq!(std::fs::read(&path).unwrap(), b"edited-since-planning");
    assert!(!bin.exists());
    assert!(hidden_leftovers(&fix.dir).is_empty());

    // The bin is checked before anything moves: while the bins are unknown
    // the replacement waits, and a library folder with no bin refuses it.
    let (fix, path, _, published) = replace_cover(
        "cover-bins-unknown",
        IMPORTED_COVER,
        CoverRun {
            sandbox: Some(|fix| {
                fix.sandbox
                    .clone()
                    .with_bins_unknown(publish::bin::BinsUnknown::SettingsUnread)
            }),
            ..CoverRun::default()
        },
    );
    assert!(
        matches!(published, Err(PublishError::BinsUnknown(_))),
        "bins unknown: {published:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        IMPORTED_COVER,
        "bins unknown"
    );
    assert!(hidden_leftovers(&fix.dir).is_empty(), "bins unknown");

    let (fix, path, _, published) = replace_cover(
        "cover-no-bin",
        IMPORTED_COVER,
        CoverRun {
            sandbox: Some(|fix| {
                Sandbox::new(vec![
                    Root::library("music", fix.dir.join("music")),
                    Root::library("incoming", fix.dir.join("incoming")),
                ])
                .unwrap()
            }),
            ..CoverRun::default()
        },
    );
    assert!(
        matches!(published, Err(PublishError::Interrupted(_))),
        "no bin: {published:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), IMPORTED_COVER, "no bin");
    assert!(hidden_leftovers(&fix.dir).is_empty(), "no bin");

    // A cover Undo brings back is the person's own: placed like any
    // generated file, but recorded as nothing Library Management made, so
    // a later "Restore originals" never takes it away.
    let (fix, path, _, published) = replace_cover(
        "cover-put-back",
        IMPORTED_COVER,
        CoverRun {
            put_back: true,
            ..CoverRun::default()
        },
    );
    published.expect("the cover is put back");
    assert_eq!(std::fs::read(&path).unwrap(), ARCHIVE_COVER, "put back");
    assert_eq!(
        outputs_follow_the_rule(&open_db(&fix)),
        0,
        "put back: nothing recorded"
    );
}

/// A crash at any point of a cover replacement, from staging to the move
/// into the recycle bin, loses neither cover: recovery either finishes it
/// (the archive's cover in place, the old one in the bin) or puts the old
/// one back, and leaves no hidden file.
#[test]
fn a_cover_replacement_loses_nothing_at_any_crash() {
    for crash in CrashPoint::all() {
        let name = format!("cover-crash-{crash:?}").to_lowercase();
        let (fix, path, bin, published) = replace_cover(
            &name,
            IMPORTED_COVER,
            CoverRun {
                crash: Some(crash),
                ..CoverRun::default()
            },
        );
        assert!(
            matches!(published, Err(PublishError::InjectedCrash(_))),
            "{crash:?}: {published:?}"
        );
        if matches!(crash, CrashPoint::AfterStage | CrashPoint::AfterFirstRename) {
            assert!(
                !bin.exists(),
                "{crash:?}: nothing is recycled before the commit"
            );
        }
        reconcile(&restart(&fix), &fix.sandbox).unwrap();
        let at_home = std::fs::read(&path).unwrap();
        if at_home == ARCHIVE_COVER {
            assert_eq!(std::fs::read(&bin).unwrap(), IMPORTED_COVER, "{crash:?}");
        } else {
            assert_eq!(at_home, IMPORTED_COVER, "{crash:?}");
            assert!(!bin.exists(), "{crash:?}");
        }
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{crash:?}");
    }
}

/// An unwind that linked a set-aside generated file back to its name and
/// stopped before removing the hidden name leaves one file under two
/// names. Recovery reads that as the put-back it is: the hidden name goes,
/// the generated file stays, and the bundle ends unwound.
#[test]
fn interrupted_generated_put_back_is_finished_by_recovery() {
    use std::os::unix::fs::MetadataExt as _;
    let fix = fixture("generated-put-back");
    let cover = b"generated-cover-bytes".to_vec();
    let sha = undo_put(&fix, &cover);
    let path = fix.sandbox.resolve("music", "staging/cover.jpg").unwrap();
    let audio = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let audio_bytes = std::fs::read(&audio).unwrap();
    std::fs::write(&path, &cover).unwrap();
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    item.managed_updates = TagUpdates::new();
    item.removals.push(publish::GeneratedOutput {
        dest_root: "music".to_string(),
        dest_rel: "staging/cover.jpg".to_string(),
        sha256: sha,
        size: cover.len() as u64,
        kind: OutputKind::Artwork,
        replaces: None,
        put_back: false,
    });
    let bundle = plan_bundle("bundle-undo", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    let removal = JournalStore::new(&conn)
        .bundle("bundle-undo")
        .unwrap()
        .into_iter()
        .find(|journal| journal.kind == publish::JournalKind::Delete)
        .expect("removal journaled");
    assert!(!path.exists(), "set aside before the commit");
    std::fs::hard_link(&removal.staged, &path).unwrap();

    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    assert_eq!(std::fs::read(&path).unwrap(), cover);
    assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 1);
    assert!(std::fs::read(&audio).unwrap() == audio_bytes);
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let journals = JournalStore::new(&conn).bundle("bundle-undo").unwrap();
    assert!(
        journals
            .iter()
            .all(|journal| journal.state == JournalState::Compensated)
    );
}

/// An occupant that changed since planning is never set aside.
#[test]
fn replacement_of_a_changed_file_is_refused() {
    let fix = fixture("replace-changed");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"edited-since-planning").unwrap();
    let bin = fix.dir.join("bin/entry/a.flac");
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(b"replaced-library-file"),
        track_id: None,
        recycle_to: bin.display().to_string(),
    });
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    assert!(publisher.publish(&sealed, &live, &docs).is_err());
    assert_eq!(std::fs::read(&occupier).unwrap(), b"edited-since-planning");
    assert!(!bin.exists());
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A replace whose old track's row moved to another path after the plan
/// is refused at commit, never committed with a row left on a file now in
/// the bin: the old file stays, the new one is not placed, and the moved
/// row keeps its new path.
#[test]
fn a_replace_whose_old_track_moved_is_refused() {
    let fix = fixture("replace-moved");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"replaced-library-file").unwrap();
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'organized/a.flac' WHERE id = 'track-s'",
            [],
        )
        .unwrap();
    let bin = fix.dir.join("bin/entry/a.flac");
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(b"replaced-library-file"),
        track_id: Some("track-s".to_string()),
        recycle_to: bin.display().to_string(),
    });
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    // A scan moves the old track's row while the bundle is being written.
    let db_path = fix.db_path.clone();
    publisher.set_before_place(Some(Box::new(move |_| {
        droppedneedle_kernel::db::open_connection(&db_path)
            .unwrap()
            .execute(
                "UPDATE local_tracks SET relative_path = 'elsewhere/s.flac' WHERE id = 'track-s'",
                [],
            )
            .unwrap();
    })));

    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();

    assert!(matches!(err, PublishError::Catalog(_)), "got {err:?}");
    assert_eq!(std::fs::read(&occupier).unwrap(), b"replaced-library-file");
    assert!(
        fix.sandbox
            .resolve("music", "staging/a.flac")
            .unwrap()
            .exists()
    );
    assert!(!bin.exists(), "nothing reaches the bin");
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let conn = open_db(&fix);
    assert_eq!(
        track_row(&conn, "track-s"),
        ("elsewhere/s.flac".to_string(), "indexed".to_string(), None)
    );
    assert_eq!(track_row(&conn, "track-a").0, "staging/a.flac");
}

/// A file in the way that a bundle replaces, planted at the bundle's
/// first destination, with its bin entry `entry`.
fn replace_into(fix: &Fixture, bundle: &mut PlanBundle, entry: &std::path::Path) -> PathBuf {
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"replaced-library-file").unwrap();
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(b"replaced-library-file"),
        track_id: None,
        recycle_to: entry.display().to_string(),
    });
    occupier
}

/// A replaced file goes into its recycle bin by the bin's own placement
/// mode, not the library's. On a bin whose disk has neither a no-replace
/// rename nor hard links it still reaches its entry, by check-then-rename
/// into the fresh entry folder, and nothing is left pending.
#[test]
fn a_replaced_file_reaches_a_bin_with_no_safe_step() {
    let fix = fixture("replace-check-bin");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fix.dir.join("bin/entry/a.flac");
    let occupier = replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    fix.sandbox
        .set_bin_placement_mode("bin", PlacementMode::Check);
    let mut publisher = open_publisher(&fix);
    publisher.set_bin_seams(Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    });

    let outcome = publisher.publish(&sealed, &live, &docs).unwrap();

    assert_eq!(outcome, PublishOutcome::Committed);
    assert_staged(&occupier, "track-a");
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A bin entry never reaches through a symlink below the bin's folder:
/// one that would is refused before anything moves. A configured bin that
/// is itself a symlink still works: it is resolved once, and its checks
/// run on the folder it points to, so a link into a library folder is
/// not used and each root's `.recycle` takes its place. A root's own
/// `.recycle` that links into another library folder is not used either:
/// that root has no bin, and no other bin stands in.
#[test]
fn bin_entries_never_follow_a_symlink_below_the_bin() {
    use publish::bin::{BinRefusal, CONFIGURED_BIN_ID, fresh_entry};
    use std::os::unix::fs::symlink;

    let fix = fixture("bin-symlink");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let elsewhere = fix.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(fix.dir.join("bin")).unwrap();
    symlink(&elsewhere, fix.dir.join("bin/entry")).unwrap();
    let occupier = replace_into(&fix, &mut bundle, &fix.dir.join("bin/entry/a.flac"));
    let (sealed, live) = seal(&bundle);
    let err = open_publisher(&fix)
        .publish(&sealed, &live, &docs)
        .unwrap_err();
    assert!(matches!(err, PublishError::UnsafePath(_)), "got {err:?}");
    assert_eq!(std::fs::read(&occupier).unwrap(), b"replaced-library-file");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(hidden_leftovers(&fix.dir).is_empty());

    let fix = fixture("bin-symlinked");
    let music = fix.dir.join("music");
    let library = [Root::library("music", music.clone())];
    let disk = fix.dir.join("bin-disk");
    std::fs::create_dir_all(&disk).unwrap();
    let linked = fix.dir.join("bin-link");
    symlink(&disk, &linked).unwrap();
    let choice = choose_bins(&linked.display().to_string(), &library, &[]).unwrap();
    let resolved = std::fs::canonicalize(&disk).unwrap();
    assert_eq!(choice.refused, None);
    assert_eq!(
        choice.roots,
        vec![Root::bin(CONFIGURED_BIN_ID, resolved.clone())]
    );
    std::fs::create_dir_all(music.join("Band")).unwrap();
    let into_library = fix.dir.join("into-library");
    symlink(music.join("Band"), &into_library).unwrap();
    let refused = choose_bins(&into_library.display().to_string(), &library, &[]).unwrap();
    assert_eq!(refused.refused, Some(BinRefusal::OverlapsLibrary));
    assert_eq!(refused.roots, vec![Root::recycle_of("music", &music)]);

    let mut roots = vec![
        Root::library("music", music),
        Root::library("incoming", fix.dir.join("incoming")),
    ];
    roots.extend(choice.roots);
    let sandbox = Sandbox::new(roots).unwrap();
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fresh_entry(&resolved, "a.flac", std::time::SystemTime::now()).unwrap();
    let occupier = replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let publisher = Publisher::new(
        sandbox,
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    assert_eq!(
        publisher.publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );
    assert_staged(&occupier, "track-a");
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");

    let music = fix.dir.join("music");
    let other = fix.dir.join("other");
    std::fs::create_dir_all(other.join("Album")).unwrap();
    symlink(other.join("Album"), music.join(".recycle")).unwrap();
    let both = [
        Root::library("music", music),
        Root::library("other", other.clone()),
    ];
    let choice = choose_bins("", &both, &[]).unwrap();
    assert_eq!(choice.roots, vec![Root::recycle_of("other", &other)]);
    assert_eq!(
        choice.unusable,
        vec![("music".to_owned(), BinRefusal::OverlapsLibrary)]
    );
}

/// When the bin is on another disk the replaced file is copied there, and
/// the set-aside copy goes only once the bin's folder is synced. A sync
/// that fails keeps the set-aside copy and leaves the row pending; the
/// next pass finishes the move.
#[test]
fn a_bin_copy_that_did_not_sync_keeps_the_set_aside_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let fix = fixture("bin-unsynced");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fix.dir.join("bin/entry/a.flac");
    let occupier = replace_into(&fix, &mut bundle, &entry);
    std::fs::set_permissions(&occupier, std::fs::Permissions::from_mode(0o640)).unwrap();
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_bin_seams(Seams {
        cross_device: true,
        unsynced: true,
        ..Seams::default()
    });

    let outcome = publisher.publish(&sealed, &live, &docs).unwrap();

    assert_eq!(outcome, PublishOutcome::CleanupPending);
    assert_staged(&occupier, "track-a");
    let set_aside = hidden_leftovers(&fix.dir.join("music"))
        .iter()
        .filter(|path| {
            std::fs::read(path).ok().as_deref() == Some(b"replaced-library-file".as_slice())
        })
        .count();
    assert_eq!(set_aside, 1, "the set-aside copy is kept");
    drop(publisher);
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert_eq!(
        std::fs::metadata(&entry).unwrap().permissions().mode() & 0o777,
        0o640,
        "the copy keeps the file's permission bits"
    );
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// While the bins are unknown (a setting they come from cannot be read),
/// nothing moves into a bin and no other bin stands in. A publish that
/// would replace a file waits before anything moves; a replacement
/// already committed stays set aside, with no `.recycle` made, until the
/// bins are known again.
#[test]
fn nothing_goes_to_a_bin_while_the_bins_are_unknown() {
    let fix = fixture("bins-unknown");
    let music = fix.dir.join("music");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fix.dir.join("bin/entry/a.flac");
    let occupier = replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let unknown = fix
        .sandbox
        .clone()
        .with_bins_unknown(publish::bin::BinsUnknown::SettingsUnread);
    let publisher = Publisher::new(
        unknown.clone(),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::BinsUnknown(_)), "got {err:?}");
    assert_eq!(std::fs::read(&occupier).unwrap(), b"replaced-library-file");
    drop(publisher);

    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    reconcile(&restart(&fix), &unknown).unwrap();
    assert!(!entry.exists(), "nothing reached the bin");
    assert!(!music.join(".recycle").exists(), "no other bin stood in");
    let rows = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.state == JournalState::CleanupPending)
    );

    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// The bins a session would choose for `library` from the configured
/// path, with `downloads` as the download folders.
fn choose_bins(
    configured: &str,
    library: &[Root],
    downloads: &[PathBuf],
) -> Result<publish::bin::BinChoice, publish::bin::BinsUnknown> {
    let resolved: Vec<publish::paths::ResolvedRoot> = library
        .iter()
        .map(|root| publish::paths::ResolvedRoot::of(&root.id, &root.dir))
        .collect();
    publish::bin::choose(configured, &resolved, &mut || Ok(downloads.to_vec()))
}

/// A folder made unsearchable for a test, searchable again when dropped.
struct Unsearchable(PathBuf);

impl Unsearchable {
    fn new(dir: &std::path::Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        Self(dir.to_path_buf())
    }
}

impl Drop for Unsearchable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// A configured recycle bin that cannot be reached (a folder above it
/// cannot be searched) makes a committed replacement wait under its hidden
/// name: no library folder's `.recycle` stands in, and the journal still
/// names the configured bin. Once the bin can be reached, the next pass
/// moves the file into it.
#[test]
fn an_unreachable_bin_makes_the_replaced_file_wait() {
    use publish::bin::fresh_entry;

    let fix = fixture("bin-unreachable");
    let music = fix.dir.join("music");
    let vault = fix.dir.join("vault");
    std::fs::create_dir_all(vault.join("bin")).unwrap();
    let configured = vault.join("bin").display().to_string();
    let library = vec![
        Root::library("music", music.clone()),
        Root::library("incoming", fix.dir.join("incoming")),
    ];
    let sandbox_now = || match choose_bins(&configured, &library, &[]) {
        Ok(choice) => {
            let mut roots = library.clone();
            roots.extend(choice.roots);
            Sandbox::new(roots).unwrap()
        }
        Err(cause) => Sandbox::new(library.clone())
            .unwrap()
            .with_bins_unknown(cause),
    };
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let bin = std::fs::canonicalize(vault.join("bin")).unwrap();
    let entry = fresh_entry(&bin, "a.flac", std::time::SystemTime::now()).unwrap();
    replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let mut publisher = Publisher::new(
        sandbox_now(),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);

    let locked = Unsearchable::new(&vault);
    if std::fs::read_dir(&vault).is_ok() {
        eprintln!("skipped: this user can search a folder at mode 000 (running as root)");
        return;
    }
    reconcile(&restart(&fix), &sandbox_now()).unwrap();
    assert!(!music.join(".recycle").exists(), "no other bin stood in");
    let named: String = open_db(&fix)
        .query_row(
            "SELECT recycle_to FROM library_publish_replacements",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(named, entry.display().to_string());
    let set_aside = hidden_leftovers(&music)
        .iter()
        .filter(|path| {
            std::fs::read(path).ok().as_deref() == Some(b"replaced-library-file".as_slice())
        })
        .count();
    assert_eq!(
        set_aside, 1,
        "the replaced file waits under its hidden name"
    );

    drop(locked);
    reconcile(&restart(&fix), &sandbox_now()).unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(!music.join(".recycle").exists());
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// The bins a session takes for the fixture's two library folders, from a
/// bin source over `db` whose Library Management settings name
/// `configured` as the recycle bin. The runtime and platform it runs on
/// come back with it, to be held for as long as it is used.
fn bin_source(
    fix: &Fixture,
    db: &Db,
    configured: &str,
) -> (
    tokio::runtime::Runtime,
    droppedneedle_kernel::platform::Platform,
    publish::bin::BinSource,
) {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let platform = runtime.block_on(crate::common::TestPlatform::on(db, &fix.dir).build());
    let path = configured.to_owned();
    platform
        .settings
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = path;
                Ok(stored)
            },
        )
        .unwrap();
    let bins = publish::bin::BinSource::new(
        db.clone(),
        platform.clock.clone(),
        platform.settings.live(),
        platform.settings.live(),
        std::sync::Arc::new(|| Some(Vec::new())),
    );
    (runtime, platform, bins)
}

/// The fixture's two library folders as a session resolves them.
fn fixture_roots(fix: &Fixture) -> (Vec<Root>, Vec<publish::paths::ResolvedRoot>) {
    let library = vec![
        Root::library("music", fix.dir.join("music")),
        Root::library("incoming", fix.dir.join("incoming")),
    ];
    let resolved = library
        .iter()
        .map(|root| publish::paths::ResolvedRoot::of(&root.id, &root.dir))
        .collect();
    (library, resolved)
}

/// The first session to use the configured bin marks it. When its share
/// is not mounted, the empty folder left at its path has no marker: a
/// committed replacement waits under its hidden name, nothing lands in
/// that folder, it is not marked, and no `.recycle` stands in. Once the
/// share is back the file goes into the bin by itself.
#[test]
fn a_bin_folder_without_its_marker_makes_the_replaced_file_wait() {
    use publish::bin::{BIN_MARKER, BinsUnknown, fresh_entry};

    let fix = fixture("bin-unmarked");
    let music = fix.dir.join("music");
    let vault = fix.dir.join("vault");
    std::fs::create_dir_all(vault.join("bin")).unwrap();
    let bin = std::fs::canonicalize(vault.join("bin")).unwrap();
    let db = restart(&fix);
    let (_runtime, _platform, bins) = bin_source(&fix, &db, &bin.display().to_string());
    let (library, resolved) = fixture_roots(&fix);
    let sandbox_now = || match bins.current_over(&resolved) {
        Ok(choice) => {
            let mut roots = library.clone();
            roots.extend(choice.roots);
            Sandbox::new(roots).unwrap()
        }
        Err(cause) => Sandbox::new(library.clone())
            .unwrap()
            .with_bins_unknown(cause),
    };
    let opened = sandbox_now();
    assert!(bin.join(BIN_MARKER).is_file(), "the session marked the bin");

    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fresh_entry(&bin, "a.flac", std::time::SystemTime::now()).unwrap();
    replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let mut publisher = Publisher::new(
        opened,
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);

    // The share is not mounted: an empty folder is left at its path.
    let share = vault.join("share");
    std::fs::rename(&bin, &share).unwrap();
    std::fs::create_dir(&bin).unwrap();
    assert_eq!(
        bins.current_over(&resolved).err(),
        Some(BinsUnknown::Unmarked)
    );
    reconcile(&db, &sandbox_now()).unwrap();
    assert_eq!(
        std::fs::read_dir(&bin).unwrap().count(),
        0,
        "nothing landed in the empty folder and it was not marked"
    );
    assert!(!music.join(".recycle").exists(), "no other bin stood in");
    let set_aside = hidden_leftovers(&music)
        .iter()
        .filter(|path| {
            std::fs::read(path).ok().as_deref() == Some(b"replaced-library-file".as_slice())
        })
        .count();
    assert_eq!(
        set_aside, 1,
        "the replaced file waits under its hidden name"
    );

    std::fs::remove_dir(&bin).unwrap();
    std::fs::rename(&share, &bin).unwrap();
    reconcile(&db, &sandbox_now()).unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(!music.join(".recycle").exists());
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A bin used before it was ever marked, whose share is not mounted at
/// the next start: the journal still has a copy in it and the folder left
/// at its path holds none, so that folder is not marked and files wait.
/// With the share back, the next session marks the real folder.
#[test]
fn a_bin_holding_none_of_its_copies_is_never_marked() {
    use publish::bin::{BIN_MARKER, BinsUnknown, fresh_entry};

    let fix = fixture("bin-first-mark");
    let vault = fix.dir.join("vault");
    std::fs::create_dir_all(vault.join("bin")).unwrap();
    let bin = std::fs::canonicalize(vault.join("bin")).unwrap();
    let configured = bin.display().to_string();
    let (library, resolved) = fixture_roots(&fix);
    let mut roots = library.clone();
    roots.extend(choose_bins(&configured, &library, &[]).unwrap().roots);
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fresh_entry(&bin, "a.flac", std::time::SystemTime::now()).unwrap();
    replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let db = restart(&fix);
    Publisher::new(
        Sandbox::new(roots).unwrap(),
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    )
    .publish(&sealed, &live, &docs)
    .unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(!bin.join(BIN_MARKER).exists());

    let share = vault.join("share");
    std::fs::rename(&bin, &share).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let (_runtime, _platform, bins) = bin_source(&fix, &db, &configured);
    let marks = || -> i64 {
        open_db(&fix)
            .query_row(
                "SELECT COUNT(*) FROM library_recycle_bin_marks",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        bins.current_over(&resolved).err(),
        Some(BinsUnknown::Unmarked)
    );
    assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 0, "no marker");
    assert_eq!(marks(), 0);

    std::fs::remove_dir(&bin).unwrap();
    std::fs::rename(&share, &bin).unwrap();
    assert!(bins.current_over(&resolved).is_ok());
    assert!(bin.join(BIN_MARKER).is_file());
    assert_eq!(marks(), 1);
}

/// After an upgrade from v2, the bin path v2 used holds no entry folder at
/// the first use (its share not mounted, or v2 never put a file there): it
/// is not marked, files wait and Library Management offers the folder to
/// an admin. Once it holds v2's dated entry folders, the next session
/// marks it and leaves v2's entries where they are.
#[test]
fn a_v2_bin_holding_no_entry_folder_is_never_marked() {
    use publish::bin::{BIN_MARKER, BinsUnknown, record_v2_path};

    let fix = fixture("bin-v2-first-mark");
    let vault = fix.dir.join("vault");
    std::fs::create_dir_all(vault.join("bin")).unwrap();
    let bin = std::fs::canonicalize(vault.join("bin")).unwrap();
    let configured = bin.display().to_string();
    let (_, resolved) = fixture_roots(&fix);
    let db = restart(&fix);
    let mut conn = open_db(&fix);
    let tx = conn.transaction().unwrap();
    assert_eq!(record_v2_path(&tx, &configured, 1).unwrap(), 1);
    tx.commit().unwrap();
    let (_runtime, _platform, bins) = bin_source(&fix, &db, &configured);
    let marks = || -> i64 {
        open_db(&fix)
            .query_row(
                "SELECT COUNT(*) FROM library_recycle_bin_marks",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    assert_eq!(
        bins.current_over(&resolved).err(),
        Some(BinsUnknown::Unmarked)
    );
    assert!(
        bins.warning(&configured)
            .is_some_and(|warning| warning.accept_folder),
        "an admin may use the folder"
    );
    assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 0, "no marker");
    assert_eq!(marks(), 0);

    let entry = bin.join("20250101T000000-deadbeef");
    std::fs::create_dir(&entry).unwrap();
    std::fs::write(entry.join("a.flac"), b"v2-binned-file").unwrap();
    assert!(bins.current_over(&resolved).is_ok());
    assert!(bin.join(BIN_MARKER).is_file());
    assert_eq!(marks(), 1);
    assert_eq!(
        std::fs::read(entry.join("a.flac")).unwrap(),
        b"v2-binned-file"
    );
}

/// A configured recycle bin whose folder is not there (a share not
/// mounted) is never made. A new session finds no bin and waits; one that
/// opened while the folder was there leaves a replaced file under its
/// hidden name and a removed file in place, and nothing appears at the
/// bin's path. Once the folder is made, the waiting replaced file goes
/// into it by itself.
#[test]
fn a_bin_folder_that_is_not_there_is_never_made() {
    use publish::bin::{BinsUnknown, CONFIGURED_BIN_ID, fresh_entry};

    let fix = fixture("bin-not-there");
    let music = fix.dir.join("music");
    let share = fix.dir.join("share");
    std::fs::create_dir_all(&share).unwrap();
    let bin = std::fs::canonicalize(&share).unwrap().join("bin");
    let configured = bin.display().to_string();
    let library = vec![
        Root::library("music", music.clone()),
        Root::library("incoming", fix.dir.join("incoming")),
    ];
    assert_eq!(
        choose_bins(&configured, &library, &[]),
        Err(BinsUnknown::Unreachable)
    );
    let sandbox_now = || match choose_bins(&configured, &library, &[]) {
        Ok(choice) => {
            let mut roots = library.clone();
            roots.extend(choice.roots);
            Sandbox::new(roots).unwrap()
        }
        Err(cause) => Sandbox::new(library.clone())
            .unwrap()
            .with_bins_unknown(cause),
    };
    let opened = |fix: &Fixture, bin: &std::path::Path| {
        Sandbox::new(vec![
            Root::library("music", fix.dir.join("music")),
            Root::library("incoming", fix.dir.join("incoming")),
            Root::bin(CONFIGURED_BIN_ID, bin.to_path_buf()),
        ])
        .unwrap()
    };
    let publisher_over = |fix: &Fixture, sandbox: Sandbox| {
        Publisher::new(
            sandbox,
            restart(fix),
            FixedSpace(u64::MAX),
            jobs(&restart(fix)),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            blobs(fix),
        )
    };

    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fresh_entry(&bin, "a.flac", std::time::SystemTime::now()).unwrap();
    replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let err = publisher_over(&fix, sandbox_now())
        .publish(&sealed, &live, &docs)
        .unwrap_err();
    assert!(matches!(err, PublishError::BinsUnknown(_)), "got {err:?}");
    let outcome = publisher_over(&fix, opened(&fix, &bin))
        .publish(&sealed, &live, &docs)
        .unwrap();
    assert_eq!(outcome, PublishOutcome::CleanupPending);
    reconcile(&restart(&fix), &sandbox_now()).unwrap();
    reconcile(&restart(&fix), &opened(&fix, &bin)).unwrap();
    assert!(
        std::fs::symlink_metadata(&bin).is_err(),
        "the bin folder was not made"
    );
    assert!(!music.join(".recycle").exists(), "no other bin stood in");
    let set_aside = hidden_leftovers(&music)
        .iter()
        .filter(|path| {
            std::fs::read(path).ok().as_deref() == Some(b"replaced-library-file".as_slice())
        })
        .count();
    assert_eq!(
        set_aside, 1,
        "the replaced file waits under its hidden name"
    );

    std::fs::create_dir(&bin).unwrap();
    reconcile(&restart(&fix), &sandbox_now()).unwrap();
    assert_eq!(std::fs::read(&entry).unwrap(), b"replaced-library-file");
    assert!(hidden_leftovers(&fix.dir).is_empty());

    let fix = fixture("bin-not-there-removal");
    let bin = std::fs::canonicalize(&fix.dir)
        .unwrap()
        .join("bin-on-share");
    write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let file = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let bytes = std::fs::read(&file).unwrap();
    let sandbox = opened(&fix, &bin);
    let bundle = removal_bundle(&fix, &sandbox, "music", &[("track-a", "staging/a.flac")]);
    let (sealed, live) = seal(&bundle);
    let outcome = publisher_over(&fix, sandbox)
        .publish(&sealed, &live, &BTreeMap::new())
        .unwrap();
    assert_eq!(outcome, PublishOutcome::CleanupPending);
    assert!(
        std::fs::symlink_metadata(&bin).is_err(),
        "the bin folder was not made"
    );
    assert!(
        !fix.dir.join("music/.recycle").exists(),
        "no other bin stood in"
    );
    let kept = std::fs::read(&file).ok().into_iter().chain(
        hidden_leftovers(&fix.dir.join("music"))
            .into_iter()
            .filter_map(|path| std::fs::read(path).ok()),
    );
    assert_eq!(
        kept.filter(|held| *held == bytes).count(),
        1,
        "the file is kept"
    );
}

/// A replaced file whose bin is no longer the session's goes to a fresh
/// entry in the bin that serves its folder now, and every record of where
/// it went follows: the journal and the retired track's path. A removed
/// track keeps its own path.
#[test]
fn a_rebind_moves_every_record_of_the_replaced_file() {
    let fix = fixture("rebind-records");
    let other_bin = |fix: &Fixture| {
        std::fs::create_dir_all(fix.dir.join("bin2")).unwrap();
        Sandbox::new(vec![
            Root::library("music", fix.dir.join("music")),
            Root::library("incoming", fix.dir.join("incoming")),
            Root::bin("bin2", fix.dir.join("bin2")),
        ])
        .unwrap()
    };
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let occupier = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(occupier.parent().unwrap()).unwrap();
    std::fs::write(&occupier, b"replaced-library-file").unwrap();
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'organized/a.flac' WHERE id = 'track-s'",
            [],
        )
        .unwrap();
    bundle.items[0].replaces = Some(publish::Replacement {
        sha256: sha256_hex(b"replaced-library-file"),
        track_id: Some("track-s".to_string()),
        recycle_to: fix.dir.join("bin/entry/a.flac").display().to_string(),
    });
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);

    reconcile(&restart(&fix), &other_bin(&fix)).unwrap();
    let conn = open_db(&fix);
    let named: String = conn
        .query_row(
            "SELECT recycle_to FROM library_publish_replacements WHERE replaced_track_id = 'track-s'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(named.starts_with(&fix.dir.join("bin2").display().to_string()));
    assert_eq!(std::fs::read(&named).unwrap(), b"replaced-library-file");
    let file_path: String = conn
        .query_row(
            "SELECT file_path FROM local_tracks WHERE id = 'track-s'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(file_path, named, "the retired track names its file's place");

    let fix = fixture("rebind-removed");
    write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let bundle = removal_bundle(
        &fix,
        &fix.sandbox,
        "music",
        &[("track-a", "staging/a.flac")],
    );
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &BTreeMap::new()),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    let path_of = |fix: &Fixture| -> String {
        open_db(fix)
            .query_row(
                "SELECT file_path FROM local_tracks WHERE id = 'track-a'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let before = path_of(&fix);
    reconcile(&restart(&fix), &other_bin(&fix)).unwrap();
    assert_eq!(files_under(&fix.dir.join("bin2")).len(), 1);
    assert_eq!(path_of(&fix), before, "a removed track keeps its path");
}

// --- Removal briefs: a removed file is set aside, then binned; never lost. ---

/// A removal of `tracks` (id, path under `music`) with the files the test
/// planted, planned as a request plans one, against `sandbox`.
fn removal_bundle(
    fix: &Fixture,
    sandbox: &Sandbox,
    root: &str,
    tracks: &[(&str, &str)],
) -> PlanBundle {
    let targets: Vec<remove::Target> = tracks
        .iter()
        .map(|(track, rel)| remove::Target {
            track_id: (*track).to_string(),
            root_id: root.to_string(),
            relative_path: (*rel).to_string(),
            probe: remove::probe(
                sandbox.removal_root_dir(root).unwrap(),
                &sandbox.resolve_removal(root, rel).unwrap(),
            )
            .unwrap(),
            expect_sha256: None,
        })
        .collect();
    let removal = remove::plan(
        &restart(fix),
        sandbox,
        "bundle-r",
        &targets,
        &[],
        "FILE_RECYCLED",
        None,
        None,
        std::time::SystemTime::now(),
    )
    .unwrap();
    PlanBundle {
        id: "bundle-r".to_string(),
        items: Vec::new(),
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: Some(removal),
        from_match: false,
        commit_as_undone: false,
    }
}

/// Every regular file under `dir`.
fn files_under(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => out.push(entry.path()),
                _ => {}
            }
        }
    }
    out
}

/// A removal of two files stopped before its commit is unwound by
/// recovery, never committed: one stopped after its first file was
/// journaled never counts as staged in full, and one whose unwind put a
/// file home and stopped before it recorded so, or stopped with the file
/// linked home and its hidden name not yet removed, is finished as an
/// unwind. Both files stay home under one name each, both tracks stay
/// listed, and nothing reaches the bin.
#[test]
fn a_stopped_removal_unwinds_with_every_file_home() {
    for (case, point, linked) in [
        (
            "after the first file",
            CrashPoint::AfterFirstFileStaged,
            false,
        ),
        (
            "unwind stopped after a file went home",
            CrashPoint::BeforeCatalogCommit,
            false,
        ),
        (
            "unwind stopped between the link and the unlink",
            CrashPoint::BeforeCatalogCommit,
            true,
        ),
    ] {
        let fix = fixture("remove-stopped");
        write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
        let bundle = removal_bundle(
            &fix,
            &fix.sandbox,
            "music",
            &[("track-a", "staging/a.flac"), ("track-b", "staging/b.flac")],
        );
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        assert!(
            matches!(
                publisher.publish(&sealed, &live, &BTreeMap::new()),
                Err(PublishError::InjectedCrash(_))
            ),
            "{case}"
        );
        drop(publisher);
        if point == CrashPoint::BeforeCatalogCommit {
            // The unwind put track-a's file home, then the process died
            // before the row was marked compensated.
            let rows = JournalStore::new(&open_db(&fix))
                .bundle("bundle-r")
                .unwrap();
            let row_a = rows
                .iter()
                .find(|row| {
                    row.replaces
                        .as_ref()
                        .and_then(|replaced| replaced.track_id.as_deref())
                        == Some("track-a")
                })
                .unwrap();
            assert_eq!(row_a.state, JournalState::Published, "{case}");
            let a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
            if linked {
                std::fs::hard_link(&row_a.staged, &a).unwrap();
            } else {
                std::fs::rename(&row_a.staged, &a).unwrap();
            }
        }

        reconcile(&restart(&fix), &fix.sandbox).unwrap();
        let conn = open_db(&fix);
        for (track, rel) in [("track-a", "staging/a.flac"), ("track-b", "staging/b.flac")] {
            let home = fix.sandbox.resolve("music", rel).unwrap();
            assert!(home.exists(), "{case}: {rel} is home");
            assert_eq!(
                std::os::unix::fs::MetadataExt::nlink(&std::fs::metadata(&home).unwrap()),
                1,
                "{case}: {rel} has one name"
            );
            assert_eq!(
                track_row(&conn, track).1,
                "indexed",
                "{case}: {track} is listed"
            );
        }
        assert!(
            files_under(&fix.dir.join("bin")).is_empty(),
            "{case}: nothing in the bin"
        );
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
    }
}

/// [`removal_bundle`] with `sidecars` (path, the folder it goes with when
/// no music is left there) going with the tracks.
fn removal_with_sidecars(
    fix: &Fixture,
    tracks: &[(&str, &str)],
    sidecars: &[(&str, Option<&str>)],
) -> PlanBundle {
    let mut bundle = removal_bundle(fix, &fix.sandbox, "music", tracks);
    let targets: Vec<remove::SidecarTarget> = sidecars
        .iter()
        .map(|(rel, emptied)| remove::SidecarTarget {
            root_id: "music".to_string(),
            relative_path: (*rel).to_string(),
            emptied_folder: emptied.map(str::to_owned),
            probe: remove::probe(
                fix.sandbox.removal_root_dir("music").unwrap(),
                &fix.sandbox.resolve_removal("music", rel).unwrap(),
            )
            .unwrap(),
        })
        .collect();
    let with = remove::plan(
        &restart(fix),
        &fix.sandbox,
        "bundle-r",
        &[],
        &targets,
        "FILE_RECYCLED",
        None,
        None,
        std::time::SystemTime::now(),
    )
    .unwrap();
    if let Some(removal) = bundle.removal.as_mut() {
        removal.sidecars = with.sidecars;
    }
    bundle
}

/// A removal that stops after its track's file is journaled, before its
/// sidecars are, unwinds on restart. One whose commit finds a track listed
/// under a folder whose sidecars go because no music was left there is
/// refused and unwound. Either way the track's file and every sidecar stay
/// home.
#[test]
fn a_removal_that_stops_or_is_refused_leaves_its_sidecars_home() {
    for (name, emptied, crash) in [
        (
            "remove-sidecar-crash",
            None,
            Some(CrashPoint::AfterFirstFileStaged),
        ),
        ("remove-sidecar-listed", Some("staging"), None),
    ] {
        let fix = fixture(name);
        write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        write_source(&fix, "music", "staging/a.lrc", b"[00:01.00]words");
        write_source(&fix, "music", "staging/cover.jpg", b"jpeg");
        let bundle = removal_with_sidecars(
            &fix,
            &[("track-a", "staging/a.flac")],
            &[("staging/a.lrc", None), ("staging/cover.jpg", emptied)],
        );
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(crash);
        let published = publisher.publish(&sealed, &live, &BTreeMap::new());
        drop(publisher);
        if crash.is_some() {
            assert!(
                matches!(published, Err(PublishError::InjectedCrash(_))),
                "{name}"
            );
            reconcile(&restart(&fix), &fix.sandbox).unwrap();
        } else {
            assert!(matches!(published, Err(PublishError::Catalog(_))), "{name}");
        }

        for rel in ["staging/a.flac", "staging/a.lrc", "staging/cover.jpg"] {
            assert!(
                fix.sandbox.resolve("music", rel).unwrap().is_file(),
                "{name}: {rel} is home"
            );
        }
        assert_eq!(track_row(&open_db(&fix), "track-a").1, "indexed", "{name}");
        assert!(files_under(&fix.dir.join("bin")).is_empty(), "{name}");
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{name}");
    }
}

/// How a removed file changes after its removal was planned.
#[derive(Debug, Clone, Copy)]
enum RemovalChange {
    /// The file went before the removal ran.
    Went,
    /// The second of two files is saved by another program as it is set
    /// aside, after the first already was.
    SavedAsItIsSetAside,
    /// The file is edited in place after the removal read it, keeping its
    /// size and modified time; its change time gives it away.
    EditedInPlace,
}

/// A removal whose file changed since its plan fails with the collision
/// the caller reads as "changed" and unwinds as a whole: every file is as
/// it now is, at its own name, its track still listed, and nothing reaches
/// the bin.
#[test]
fn a_removal_whose_file_changed_since_its_plan_unwinds() {
    for case in [
        RemovalChange::Went,
        RemovalChange::SavedAsItIsSetAside,
        RemovalChange::EditedInPlace,
    ] {
        let fix = fixture("remove-changed");
        write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let a_bytes = std::fs::read(&a).unwrap();
        let tracks: &[(&str, &str)] = match case {
            RemovalChange::SavedAsItIsSetAside => {
                write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
                &[("track-a", "staging/a.flac"), ("track-b", "staging/b.flac")]
            }
            RemovalChange::Went | RemovalChange::EditedInPlace => &[("track-a", "staging/a.flac")],
        };
        let bundle = removal_bundle(&fix, &fix.sandbox, "music", tracks);
        let mut edited = Vec::new();
        match case {
            RemovalChange::Went => std::fs::remove_file(&a).unwrap(),
            RemovalChange::EditedInPlace => {
                edit_keeping_size_and_mtime(&a);
                edited = std::fs::read(&a).unwrap();
            }
            RemovalChange::SavedAsItIsSetAside => {}
        }
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        if let RemovalChange::SavedAsItIsSetAside = case {
            publisher.set_before_set_aside(Some(Box::new(|dest| {
                if dest.ends_with("b.flac") {
                    std::fs::write(dest, b"saved by another program").unwrap();
                }
            })));
        }

        let err = publisher
            .publish(&sealed, &live, &BTreeMap::new())
            .unwrap_err();

        assert!(
            matches!(err, PublishError::Collision(_)),
            "{case:?}: got {err:?}"
        );
        let conn = open_db(&fix);
        assert_eq!(track_row(&conn, "track-a").1, "indexed", "{case:?}");
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
        match case {
            RemovalChange::Went => {
                let journals = JournalStore::new(&conn).bundle("bundle-r").unwrap();
                assert!(
                    journals
                        .iter()
                        .all(|journal| journal.state == JournalState::Compensated),
                    "{case:?}: the bundle is unwound"
                );
            }
            RemovalChange::SavedAsItIsSetAside => {
                assert_eq!(
                    std::fs::read(&a).unwrap(),
                    a_bytes,
                    "{case:?}: the first file is home byte for byte"
                );
                assert_eq!(
                    std::fs::read(fix.sandbox.resolve("music", "staging/b.flac").unwrap()).unwrap(),
                    b"saved by another program",
                    "{case:?}: the changed file is as it now is"
                );
                assert_eq!(track_row(&conn, "track-b").1, "indexed", "{case:?}");
                assert!(
                    files_under(&fix.dir.join("bin")).is_empty(),
                    "{case:?}: nothing reached the bin"
                );
            }
            RemovalChange::EditedInPlace => {
                assert_eq!(
                    std::fs::read(&a).unwrap(),
                    edited,
                    "{case:?}: the file is home as edited"
                );
            }
        }
    }
}

/// Two tracks whose files are hard links to one inode go in one removal
/// on the first try: setting the first aside moves the inode's change
/// time, which does not count as a change to the second.
#[test]
fn a_removal_of_two_hard_links_to_one_file_removes_both() {
    let fix = fixture("remove-hard-links");
    write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let b = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    std::fs::hard_link(&a, &b).unwrap();
    let bytes = std::fs::read(&a).unwrap();
    let bundle = removal_bundle(
        &fix,
        &fix.sandbox,
        "music",
        &[("track-a", "staging/a.flac"), ("track-b", "staging/b.flac")],
    );
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);

    let outcome = publisher.publish(&sealed, &live, &BTreeMap::new());

    assert_eq!(outcome.unwrap(), PublishOutcome::Committed);
    assert!(!a.exists() && !b.exists(), "both names are gone");
    let binned = files_under(&fix.dir.join("bin"));
    assert_eq!(binned.len(), 2, "both reach the bin");
    assert!(
        binned
            .iter()
            .all(|path| std::fs::read(path).unwrap() == bytes)
    );
    let conn = open_db(&fix);
    assert_eq!(track_row(&conn, "track-a").1, "missing");
    assert_eq!(track_row(&conn, "track-b").1, "missing");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A removed file its recycle bin cannot take waits under its hidden name
/// with its row pending, and every retry keeps it there. Once the bin can
/// take it, it moves in. It is never deleted.
#[test]
fn a_removal_the_bin_cannot_take_stays_set_aside() {
    let fix = fixture("remove-bin-blocked");
    write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let bytes = std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap();
    let bundle = removal_bundle(
        &fix,
        &fix.sandbox,
        "music",
        &[("track-a", "staging/a.flac")],
    );
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    // Something takes the bin's folder name once every check has passed.
    let blocker = fix.dir.join("bin");
    let planted = blocker.clone();
    publisher.set_before_set_aside(Some(Box::new(move |_| {
        std::fs::remove_dir(&planted).unwrap();
        std::fs::write(&planted, b"in the way").unwrap();
    })));

    let outcome = publisher.publish(&sealed, &live, &BTreeMap::new()).unwrap();

    assert_eq!(outcome, PublishOutcome::CleanupPending);
    drop(publisher);
    let held = |fix: &Fixture| {
        let hidden = hidden_leftovers(&fix.dir.join("music"));
        assert_eq!(hidden.len(), 1, "one hidden copy");
        assert_eq!(
            std::fs::read(&hidden[0]).unwrap(),
            bytes,
            "it is the removed file"
        );
        let rows = JournalStore::new(&open_db(fix)).bundle("bundle-r").unwrap();
        assert!(
            rows.iter()
                .all(|row| row.state == JournalState::CleanupPending)
        );
    };
    held(&fix);
    assert_eq!(track_row(&open_db(&fix), "track-a").1, "missing");
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    held(&fix);

    std::fs::remove_file(&blocker).unwrap();
    std::fs::create_dir(&blocker).unwrap();
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    let binned = files_under(&blocker);
    assert_eq!(binned.len(), 1);
    assert_eq!(std::fs::read(&binned[0]).unwrap(), bytes);
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

// --- Upgrade briefs: the old file and the new one in one bundle. ---

/// One upgrade bundle: track-a's file (staged at `staging/a.flac`) is
/// placed at `dest` while track-b's file (`staging/b.flac`, the old copy)
/// is taken to the bin. `dest` is the old copy's own path or a new one.
/// Answers the bundle and the old copy's bytes.
fn upgrade_bundle(
    fix: &Fixture,
    dest: &str,
) -> (PlanBundle, BTreeMap<String, TagDocument>, Vec<u8>) {
    let fp_a = write_fixture_source(fix, "music", "staging/a.flac", "management_full.flac");
    write_fixture_source(fix, "music", "staging/b.flac", "flac_full_01.flac");
    let old = std::fs::read(fix.sandbox.resolve("music", "staging/b.flac").unwrap()).unwrap();
    let target = remove::Target {
        track_id: "track-b".to_string(),
        root_id: "music".to_string(),
        relative_path: "staging/b.flac".to_string(),
        probe: remove::probe(
            fix.sandbox.removal_root_dir("music").unwrap(),
            &fix.sandbox
                .resolve_removal("music", "staging/b.flac")
                .unwrap(),
        )
        .unwrap(),
        expect_sha256: None,
    };
    let removal = remove::plan(
        &restart(fix),
        &fix.sandbox,
        "bundle-u",
        &[target],
        &[],
        "FILE_RECYCLED",
        None,
        None,
        std::time::SystemTime::now(),
    )
    .unwrap();
    let bundle = PlanBundle {
        id: "bundle-u".to_string(),
        items: vec![plan_item(
            "track-a",
            "staging/a.flac",
            dest,
            fp_a,
            PlanKind::Move,
        )],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: Some(removal),
        from_match: false,
        commit_as_undone: false,
    };
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    (bundle, docs, old)
}

/// How an upgrade bundle ended once recovery ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The new file is at its destination and listed; the old copy is in
    /// the bin and its track missing.
    Upgraded,
    /// The old copy is at its path and listed; the new file never landed.
    OldInPlace,
}

fn assert_ended(fix: &Fixture, dest: &str, old: &[u8], ended: Ended, case: &str) {
    let conn = open_db(fix);
    let old_path = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    let binned: Vec<PathBuf> = files_under(&fix.dir.join("bin"));
    match ended {
        Ended::Upgraded => {
            assert_staged(&fix.sandbox.resolve("music", dest).unwrap(), "track-a");
            assert_eq!(
                track_row(&conn, "track-a").0,
                dest,
                "{case}: the new file is listed at its destination"
            );
            assert_eq!(track_row(&conn, "track-a").1, "indexed", "{case}");
            assert_eq!(track_row(&conn, "track-b").1, "missing", "{case}");
            assert_eq!(binned.len(), 1, "{case}: the old copy is in the bin");
            assert_eq!(std::fs::read(&binned[0]).unwrap(), old, "{case}");
            if dest != "staging/b.flac" {
                assert!(!old_path.exists(), "{case}: the old copy left its path");
            }
        }
        Ended::OldInPlace => {
            assert_eq!(
                std::fs::read(&old_path).unwrap(),
                old,
                "{case}: the old copy is home"
            );
            assert_eq!(
                track_row(&conn, "track-b"),
                ("staging/b.flac".to_string(), "indexed".to_string(), None),
                "{case}"
            );
            assert_eq!(track_row(&conn, "track-a").0, "staging/a.flac", "{case}");
            assert!(binned.is_empty(), "{case}: nothing in the bin");
        }
    }
    assert!(
        hidden_leftovers(&fix.dir).is_empty(),
        "{case}: no hidden file is left"
    );
}

/// An upgrade publishes its new file and takes its old copy away in one
/// bundle. Stopped at any step and recovered, the new file is in place and
/// the old copy in the bin, or the old copy is in place and the new file
/// never landed: never neither. The new file goes to a path of its own or
/// to the old copy's own path. A resume whose commit is refused unwinds:
/// the new file comes off before the old copy goes home.
#[test]
fn an_upgrade_stopped_at_any_step_keeps_one_copy() {
    let resumed = CrashPoint::all()
        .into_iter()
        .map(|point| (point, Ended::Upgraded));
    let unwound = [
        (CrashPoint::AfterFirstFileStaged, Ended::OldInPlace),
        (CrashPoint::AfterTempWritten, Ended::OldInPlace),
    ];
    for dest in ["organized/a.flac", "staging/b.flac"] {
        for (point, ended) in resumed.clone().chain(unwound) {
            let case = format!("{dest} {}", point.as_str());
            let fix = fixture(&format!("upgrade-{}-{}", dest.len(), point.as_str()));
            let (bundle, docs, old) = upgrade_bundle(&fix, dest);
            let (sealed, live) = seal(&bundle);
            let mut publisher = open_publisher(&fix);
            publisher.set_crash_point(Some(point));
            let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
            assert!(
                matches!(err, PublishError::InjectedCrash(_)),
                "{case}: {err:?}"
            );
            drop(publisher);
            reconcile(&restart(&fix), &fix.sandbox).unwrap();
            assert_ended(&fix, dest, &old, ended, &case);
        }

        // Stopped with both files moved, then the old copy's row changed:
        // the resumed commit is refused and the bundle unwinds.
        let case = format!("{dest} refused resume");
        let fix = fixture(&format!("upgrade-{}-refused", dest.len()));
        let (bundle, docs, old) = upgrade_bundle(&fix, dest);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
        assert!(publisher.publish(&sealed, &live, &docs).is_err(), "{case}");
        drop(publisher);
        open_db(&fix)
            .execute(
                "UPDATE local_tracks SET stat_revision = '1:1' WHERE id = 'track-b'",
                [],
            )
            .unwrap();
        reconcile(&restart(&fix), &fix.sandbox).unwrap();
        let conn = open_db(&fix);
        assert_eq!(
            std::fs::read(fix.sandbox.resolve("music", "staging/b.flac").unwrap()).unwrap(),
            old,
            "{case}: the old copy is home"
        );
        assert_eq!(track_row(&conn, "track-b").1, "indexed", "{case}");
        assert_eq!(track_row(&conn, "track-a").0, "staging/a.flac", "{case}");
        assert!(files_under(&fix.dir.join("bin")).is_empty(), "{case}");
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
    }

    // A placement refused by a file that turned up at the new path, and
    // the unwind stopped after its first row: recovery finishes it, and
    // the old copy and the file in the way both stay.
    let fix = fixture("upgrade-first-unwind");
    let (bundle, docs, old) = upgrade_bundle(&fix, "organized/a.flac");
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_before_place(Some(Box::new(|dest| {
        std::fs::write(dest, b"someone else's file").unwrap();
    })));
    publisher.set_crash_point(Some(CrashPoint::AfterFirstUnwind));
    assert!(publisher.publish(&sealed, &live, &docs).is_err());
    drop(publisher);
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    let conn = open_db(&fix);
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/b.flac").unwrap()).unwrap(),
        old
    );
    assert_eq!(track_row(&conn, "track-b").1, "indexed");
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "organized/a.flac").unwrap()).unwrap(),
        b"someone else's file"
    );
    assert!(files_under(&fix.dir.join("bin")).is_empty());
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// Rewrite `path` in place with other bytes of the same length and put its
/// modified time back, as a tag editor that keeps timestamps does.
fn edit_keeping_size_and_mtime(path: &std::path::Path) {
    use std::io::{Seek, Write};
    let mut bytes = std::fs::read(path).unwrap();
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    bytes[0] ^= 0xff;
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(std::io::SeekFrom::Start(0)).unwrap();
    file.write_all(&bytes).unwrap();
    file.set_modified(modified).unwrap();
}

/// A set-aside file edited in place after its removal committed, keeping
/// its size and modified time, still reaches the bin as it is now (the
/// change is logged) instead of waiting for good: on recovery on the same
/// disk, and when the bin is on another disk.
#[test]
fn a_removed_file_edited_in_place_still_reaches_the_bin() {
    let fix = fixture("remove-edited");
    write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let bundle = removal_bundle(
        &fix,
        &fix.sandbox,
        "music",
        &[("track-a", "staging/a.flac")],
    );
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed, &live, &BTreeMap::new()),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    let hidden = hidden_leftovers(&fix.dir.join("music"));
    assert_eq!(hidden.len(), 1);
    edit_keeping_size_and_mtime(&hidden[0]);
    let edited = std::fs::read(&hidden[0]).unwrap();

    reconcile(&restart(&fix), &fix.sandbox).unwrap();

    let binned = files_under(&fix.dir.join("bin"));
    assert_eq!(binned.len(), 1, "the edited file is in the bin");
    assert_eq!(std::fs::read(&binned[0]).unwrap(), edited);
    assert!(hidden_leftovers(&fix.dir).is_empty());
    let rows = JournalStore::new(&open_db(&fix))
        .bundle("bundle-r")
        .unwrap();
    assert!(rows.iter().all(|row| row.state == JournalState::Cleaned));

    // The bin on another disk: the bytes copied are the ones read now.
    let from = fix.sandbox.resolve("music", "staging/c.flac").unwrap();
    std::fs::create_dir_all(from.parent().unwrap()).unwrap();
    std::fs::write(&from, b"removed-library-file").unwrap();
    let known = publish::paths::FileStat::read(&from).unwrap();
    edit_keeping_size_and_mtime(&from);
    let edited = std::fs::read(&from).unwrap();
    let to = fix.dir.join("bin/entry/c.flac");
    let moved = publish::paths::recycle_backup(
        PlacementMode::Unknown,
        Seams {
            cross_device: true,
            ..Seams::default()
        },
        &fix.dir.join("bin"),
        &from,
        &to,
        &sha256_hex(b"removed-library-file"),
        Some(known),
    )
    .unwrap();
    assert!(moved);
    assert_eq!(std::fs::read(&to).unwrap(), edited);
    assert!(!from.exists());
}

/// A copy to another disk that stops part way leaves nothing behind: no
/// file at the destination, no hidden temp, and the source keeps its
/// bytes. The move into the bin copies this way.
#[test]
fn a_copy_that_fails_part_way_leaves_nothing_behind() {
    let fix = fixture("copy-short");
    let from = fix.dir.join("bin/entry/a.flac");
    std::fs::create_dir_all(from.parent().unwrap()).unwrap();
    std::fs::write(&from, b"removed-library-file").unwrap();
    let to = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let seams = Seams {
        cross_device: true,
        short_write: true,
        ..Seams::default()
    };

    let err = publish::paths::recycle_backup(
        PlacementMode::Unknown,
        seams,
        &fix.dir.join("music"),
        &from,
        &to,
        &sha256_hex(b"removed-library-file"),
        None,
    )
    .unwrap_err();

    assert!(matches!(err, PublishError::Io(_)), "got {err:?}");
    assert!(
        std::fs::symlink_metadata(&to).is_err(),
        "nothing at the destination"
    );
    assert!(hidden_leftovers(&fix.dir).is_empty(), "no unfinished copy");
    assert_eq!(std::fs::read(&from).unwrap(), b"removed-library-file");
}

/// A library folder only removals may take files from (an excluded
/// folder whose included subfolders are in the catalog): a removal moves
/// its file to the bin, and any other write aimed at it is refused before
/// anything moves.
#[test]
fn a_remove_only_root_takes_removals_only() {
    let fix = fixture("remove-only");
    let excluded = fix.dir.join("excluded");
    std::fs::create_dir_all(&excluded).unwrap();
    let sandbox = Sandbox::new(vec![
        Root::library("music", fix.dir.join("music")),
        Root::remove_only("excluded", excluded.clone()),
        Root::bin("bin", fix.dir.join("bin")),
    ])
    .unwrap();
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET root_id = 'excluded' WHERE id = 't'",
            [],
        )
        .unwrap();
    std::fs::write(excluded.join("s.flac"), b"excluded-file").unwrap();
    let publisher = Publisher::new(
        sandbox.clone(),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );

    let removal = removal_bundle(&fix, &sandbox, "excluded", &[("t", "s.flac")]);
    let (sealed, live) = seal(&removal);
    let outcome = publisher.publish(&sealed, &live, &BTreeMap::new()).unwrap();

    assert_eq!(outcome, PublishOutcome::Committed);
    assert!(!excluded.join("s.flac").exists());
    let binned = files_under(&fix.dir.join("bin"));
    assert_eq!(binned.len(), 1);
    assert_eq!(std::fs::read(&binned[0]).unwrap(), b"excluded-file");
    assert_eq!(track_row(&open_db(&fix), "t").1, "missing");

    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "organized/a.flac",
        fp,
        PlanKind::Move,
    );
    item.dest_root = "excluded".to_string();
    item.capabilities.push(Capability::CrossRootMove);
    let bundle = plan_bundle("bundle-into-excluded", vec![item]);
    let (sealed, live) = seal(&bundle);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_string(), TagDocument::empty());
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();

    assert!(matches!(err, PublishError::UnsafePath(_)), "got {err:?}");
    assert!(!excluded.join("organized/a.flac").exists());
    assert!(
        fix.sandbox
            .resolve("music", "staging/a.flac")
            .unwrap()
            .exists()
    );
}

// --- Preservation brief: unknown, empty, and multi-valued tags plus
// unknown native frames survive Apply through the real save wrapper. ---

#[test]
fn unknown_empty_and_multivalued_tags_survive_apply() {
    let mut before = TagDocument::empty();
    before
        .custom
        .insert("custom_rating".to_string(), vec!["5".to_string()]);
    before
        .custom
        .insert("empty_note".to_string(), vec!["".to_string()]);
    before.managed.insert(
        TagTarget::Field(TagField::Genre),
        vec!["Rock".to_string(), "Indie".to_string()],
    );
    before
        .unknown_frames
        .insert("TXXX:PRIV".to_string(), vec![0, 1, 2, 3]);
    before
        .unknown_frames
        .insert("APIC:odd".to_string(), vec![9, 9, 9]);

    let mut updates = TagUpdates::new();
    updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["New Title".to_string()],
    );

    let fix = fixture("preserve-apply");
    let fp = write_fixture_source(&fix, "music", "staging/s.flac", "management_full.flac");
    let mut item = plan_item(
        "track-s",
        "staging/s.flac",
        "staging/s.flac",
        fp,
        PlanKind::SamePath,
    );
    item.managed_updates = updates;
    let bundle = plan_bundle("bundle-preserve", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-s".to_string(), before);
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();
    let dest = fix.sandbox.resolve("music", "staging/s.flac").unwrap();
    // The planned title landed through the real save wrapper while
    // multi-values, custom fields, and the vendor spelling survived.
    let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Flac).unwrap();
    assert_eq!(tag.title, "New Title");
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"]);
    let bytes = std::fs::read(&dest).unwrap();
    for needle in [b"opaque local value".as_slice(), b"TOTALTRACKS".as_slice()] {
        assert!(
            bytes.windows(needle.len()).any(|window| window == needle),
            "missing {needle:?}"
        );
    }
    tags::probe(track_file(&dest)).unwrap();
}

// --- Archive safety briefs. ---

fn entry(name: &str, size: u64, compressed: u64) -> ArchiveEntry {
    ArchiveEntry {
        name: name.to_string(),
        size,
        compressed_size: compressed,
        is_link: false,
        is_dir: false,
    }
}

#[test]
fn archive_safety_blocks_hostile_manifests() {
    let policy = ArchivePolicy::default();
    assert!(validate_archive(&[entry("a/../../evil.flac", 10, 10)], &policy).is_err());
    assert!(validate_archive(&[entry("/abs/evil.flac", 10, 10)], &policy).is_err());
    assert!(validate_archive(&[entry("C:\\evil.flac", 10, 10)], &policy).is_err());
    assert!(
        validate_archive(
            &[ArchiveEntry {
                name: "link.flac".to_string(),
                size: 4,
                compressed_size: 4,
                is_link: true,
                is_dir: false,
            }],
            &policy,
        )
        .is_err()
    );
    assert!(validate_archive(&[entry("bomb", 200 * 1024 * 1024, 1024 * 1024)], &policy).is_err());
    let many: Vec<ArchiveEntry> = (0..10_001)
        .map(|i| entry(&format!("f{i}.flac"), 10, 10))
        .collect();
    assert!(validate_archive(&many, &policy).is_err());
    assert!(validate_archive(&[entry(&"d/".repeat(20), 10, 10)], &policy).is_err());

    let ok = validate_archive(
        &[
            entry("album/01.flac", 1024, 900),
            entry("album/cover.jpg", 512, 500),
        ],
        &policy,
    )
    .unwrap();
    assert_eq!(ok.files, 2);
    assert_eq!(ok.total_bytes, 1536);
}

// --- Sandbox brief: every write stays under sandbox roots. ---

/// A path stays below its library folder. A `..`, an absolute path, a NUL
/// or an unknown folder is refused. The folder itself may be reached
/// through a link, at the folder or above it, and below it no link is
/// followed, whether the folder is a plain one or a linked one: plain
/// `resolve` joins through a linked component, so every mutation-time
/// site uses the refusing form. A folder that is a link to nothing
/// refuses, and so does a path outside its folder. A remove-only folder
/// reached through a link keeps its plain `.recycle` as a bin.
#[cfg(unix)]
#[test]
fn sandbox_paths_stay_below_their_roots() {
    use std::os::unix::fs::symlink;
    let scratch = ScratchDir::new("publish-sandbox-roots");
    let dir = scratch.to_path_buf();
    let real = dir.join("real");
    for folder in ["music", "kept", "foreign"] {
        std::fs::create_dir_all(real.join(folder)).unwrap();
    }
    std::fs::write(real.join("foreign/secret.flac"), b"secret").unwrap();
    symlink(&real, dir.join("parent")).unwrap();
    symlink(real.join("music"), dir.join("alias")).unwrap();
    symlink(real.join("foreign"), real.join("music/linked")).unwrap();
    symlink(
        real.join("foreign/secret.flac"),
        real.join("music/alias.flac"),
    )
    .unwrap();
    let kept = dir.join("parent/kept");
    for (case, root) in [
        ("plain folder", real.join("music")),
        ("linked above the folder", dir.join("parent/music")),
        ("linked at the folder", dir.join("alias")),
    ] {
        let sandbox = publish::Sandbox::new(vec![
            Root::library("music", &root),
            Root::remove_only("kept", &kept),
            Root::recycle_of("kept", &kept),
        ])
        .unwrap();
        for escape in ["../kept/x", "/abs/x", "a\0b"] {
            assert!(
                sandbox.resolve("music", escape).is_err(),
                "{case}: {escape:?}"
            );
        }
        assert!(
            sandbox.resolve("nope", "x").is_err(),
            "{case}: unknown root"
        );
        assert_eq!(
            sandbox.resolve_no_symlink("music", "Band/01.flac").unwrap(),
            root.join("Band/01.flac"),
            "{case}"
        );
        assert!(
            sandbox.resolve("music", "linked/secret.flac").is_ok(),
            "{case}: plain resolve joins through the link"
        );
        for rel in ["linked/secret.flac", "alias.flac"] {
            assert!(
                sandbox.resolve_no_symlink("music", rel).is_err(),
                "{case}: {rel}"
            );
            assert!(
                sandbox.resolve_removal("music", rel).is_err(),
                "{case}: {rel}"
            );
        }
        assert!(
            sandbox
                .resolve_no_symlink("music", "linked/x.flac")
                .is_err(),
            "{case}: a missing file under a linked folder"
        );
        let entry = kept.join(".recycle/20260101T000000-0a1b2c3d/01.flac");
        assert_eq!(
            sandbox.ensure_under_bin(&entry).unwrap().id,
            ".recycle:kept",
            "{case}: the remove-only folder's bin"
        );
    }

    symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
    let dangling =
        publish::Sandbox::new(vec![Root::library("music", dir.join("dangling"))]).unwrap();
    assert!(
        dangling
            .resolve_no_symlink("music", "Band/01.flac")
            .is_err()
    );
    let music = real.join("music");
    for outside in [music.join("../foreign/secret.flac"), real.join("foreign")] {
        assert!(
            publish::paths::ensure_no_symlink_below(&music, &outside).is_err(),
            "{outside:?}"
        );
    }
}

// --- Undo briefs: later external edits are never rolled back. ---

fn undo_input(published_sha: &str) -> UndoInput {
    let mut doc = TagDocument::empty();
    doc.managed.insert(
        TagTarget::Field(TagField::Title),
        vec!["Before".to_string()],
    );
    UndoInput {
        track_id: "track-a".to_string(),
        before: BeforeState {
            doc,
            source_root: "music".to_string(),
            source_rel: "staging/a.flac".to_string(),
            source_sha256: "source-sha".to_string(),
            mgmt_state_before: Some("managed:6".to_string()),
            management_state_before: None,
            raw_header_blob: None,
        },
        published: FileFingerprint {
            size: 10,
            sha256: published_sha.to_string(),
            stat: None,
        },
        published_root: "music".to_string(),
        published_rel: "organized/a.flac".to_string(),
        identity: test_identity(),
        override_revision: 2,
        expires_day: 140,
    }
}

fn undo_live(published_sha: &str) -> UndoLive {
    let mut fingerprints = BTreeMap::new();
    fingerprints.insert(
        "track-a".to_string(),
        FileFingerprint {
            size: 10,
            sha256: published_sha.to_string(),
            stat: None,
        },
    );
    let mut locations = BTreeMap::new();
    locations.insert(
        "track-a".to_string(),
        ("music".to_string(), "organized/a.flac".to_string()),
    );
    let mut identities = BTreeMap::new();
    identities.insert("track-a".to_string(), test_identity());
    let mut overrides = BTreeMap::new();
    overrides.insert("track-a".to_string(), 2);
    UndoLive {
        fingerprints,
        locations,
        identities,
        overrides,
        today_day: 50,
    }
}

/// Undo writes only while every file is as the publish left it: a file
/// edited since, a sibling moved since, or an occupied restore path blocks
/// the whole bundle. Later external edits are never rolled back.
#[test]
fn plan_undo_blocks_changed_moved_and_occupied() {
    let input = undo_input("published-sha");
    let live = undo_live("published-sha");
    let plan = plan_undo("op-1", std::slice::from_ref(&input), &live, &|_, _| false);
    assert!(plan.writable(), "unchanged: writable");
    assert_eq!(plan.eligible[0].restore_rel, "staging/a.flac", "unchanged");
    assert_eq!(
        plan.eligible[0].mgmt_state_before.as_deref(),
        Some("managed:6"),
        "unchanged"
    );

    let edited = undo_live("externally-retagged");
    let plan = plan_undo("op-1", std::slice::from_ref(&input), &edited, &|_, _| false);
    assert!(!plan.writable(), "edited since");
    assert_eq!(
        plan.blocked,
        vec![("track-a".to_string(), UndoBlock::ExternallyChanged)],
        "edited since"
    );

    let mut second = undo_input("published-sha");
    second.track_id = "track-b".to_string();
    let mut moved = undo_live("published-sha");
    moved.fingerprints.insert(
        "track-b".to_string(),
        FileFingerprint {
            size: 10,
            sha256: "published-sha".to_string(),
            stat: None,
        },
    );
    moved.locations.insert(
        "track-b".to_string(),
        ("music".to_string(), "elsewhere/b.flac".to_string()),
    );
    moved
        .identities
        .insert("track-b".to_string(), test_identity());
    moved.overrides.insert("track-b".to_string(), 2);
    let plan = plan_undo("op-1", &[input.clone(), second], &moved, &|_, _| false);
    assert!(!plan.writable(), "a sibling moved");
    assert_eq!(plan.blocked.len(), 1, "a sibling moved");
    assert_eq!(plan.blocked[0].1, UndoBlock::Moved, "a sibling moved");

    let plan = plan_undo("op-1", &[input], &live, &|_, _| true);
    assert!(!plan.writable(), "restore path occupied");
    assert_eq!(
        plan.blocked[0].1,
        UndoBlock::RestoreOccupied,
        "restore path occupied"
    );
}

// --- Baseline restore and purge briefs. ---

fn baseline_input() -> BaselineInput {
    let mut doc = TagDocument::empty();
    doc.managed.insert(
        TagTarget::Field(TagField::Title),
        vec!["Original".to_string()],
    );
    BaselineInput {
        track_id: "track-a".to_string(),
        baseline: Some(BeforeState {
            doc,
            source_root: "music".to_string(),
            source_rel: "original/a.flac".to_string(),
            source_sha256: "orig-sha".to_string(),
            mgmt_state_before: None,
            management_state_before: None,
            raw_header_blob: None,
        }),
        current: FileFingerprint {
            size: 12,
            sha256: "current-sha".to_string(),
            stat: None,
        },
        pinned_current: FileFingerprint {
            size: 12,
            sha256: "current-sha".to_string(),
            stat: None,
        },
        identity: test_identity(),
        pinned_identity: test_identity(),
        format: AudioFormat::Flac,
        pinned_format: AudioFormat::Flac,
    }
}

#[test]
fn baseline_restore_blocks_missing_changed_and_occupied() {
    let input = baseline_input();
    let plan = plan_baseline_restore(std::slice::from_ref(&input), &|_, _| Some(false));
    assert!(plan.writable());

    let missing = BaselineInput {
        baseline: None,
        ..input.clone()
    };
    let plan = plan_baseline_restore(std::slice::from_ref(&missing), &|_, _| Some(false));
    assert_eq!(plan.blocked[0].1, BaselineBlock::MissingBaseline);

    let plan = plan_baseline_restore(std::slice::from_ref(&input), &|_, _| Some(true));
    assert_eq!(plan.blocked[0].1, BaselineBlock::OriginalOccupied);

    let plan = plan_baseline_restore(std::slice::from_ref(&input), &|_, _| None);
    assert_eq!(plan.blocked[0].1, BaselineBlock::MissingRoot);

    let changed = BaselineInput {
        current: FileFingerprint {
            size: 99,
            sha256: "other".to_string(),
            stat: None,
        },
        ..input.clone()
    };
    let plan = plan_baseline_restore(std::slice::from_ref(&changed), &|_, _| Some(false));
    assert_eq!(plan.blocked[0].1, BaselineBlock::CurrentChanged);

    let reformatted = BaselineInput {
        format: AudioFormat::Mp3,
        ..input
    };
    let plan = plan_baseline_restore(std::slice::from_ref(&reformatted), &|_, _| Some(false));
    assert_eq!(plan.blocked[0].1, BaselineBlock::FormatMismatch);
}

// --- Snapshot briefs: expiry GC, immutable baselines, dedup. ---

#[test]
fn snapshots_expire_baselines_stay_and_blobs_dedup() {
    let fix = fixture("snapshots");
    let db = restart(&fix);
    let conn = open_db(&fix);
    let blobs = blobs(&fix);
    let keep = |bytes: &[u8], job: &str| {
        blobs
            .keep(
                &db,
                Lane::Background,
                "test.keep",
                &[bytes],
                |tx, hashes| {
                    SnapshotStore::new(tx).add_ref(&hashes[0], BlobOwner::Preview, job)?;
                    Ok(hashes[0].clone())
                },
            )
            .unwrap()
    };
    let first = keep(b"same-bytes", "job-1");
    let second = keep(b"same-bytes", "job-2");
    assert_eq!(first, second);
    assert_eq!(blobs.get(&conn, &first).unwrap(), b"same-bytes");

    let snapshots = SnapshotStore::new(&conn);
    snapshots.record("old", "b1", "t1", &first, 10, 20).unwrap();
    snapshots
        .record("fresh", "b1", "t2", &first, 40, 130)
        .unwrap();
    assert_eq!(
        publish::snapshots::purge_expired(&restart(&fix), 50).unwrap(),
        1
    );
    assert!(snapshots.get("old").unwrap().is_none());
    assert!(snapshots.get("fresh").unwrap().is_some());

    let baselines = BaselineStore::new(&conn);
    baselines
        .capture("t1", &first, "music", "original/a.flac", 50)
        .unwrap();
    assert!(
        baselines
            .capture("t1", &first, "music", "original/a.flac", 51)
            .is_err()
    );
    assert_eq!(baselines.impact().unwrap(), (1, 1));

    // A copy whose bytes do not match its name is refused, never used;
    // keeping the right bytes again puts them back.
    let path = blobs.dir().file_path(&first).unwrap();
    std::fs::write(&path, b"other-bytes").unwrap();
    assert!(blobs.get(&conn, &first).is_err());
    keep(b"same-bytes", "job-3");
    assert_eq!(blobs.get(&conn, &first).unwrap(), b"same-bytes");

    // The sweep removes only the copies nothing names.
    let loose = undo_put(&fix, b"loose-bytes");
    assert_eq!(blobs.sweep(&db).unwrap(), 1);
    assert!(blobs.get(&conn, &loose).is_err());
    assert_eq!(blobs.get(&conn, &first).unwrap(), b"same-bytes");

    // A copy whose reference is still being written is held, so a sweep
    // in between leaves it.
    let dir = blobs.dir().clone();
    let hold = dir.hold_shared().unwrap();
    let pending = dir.put(&hold, b"pending-bytes").unwrap();
    assert_eq!(blobs.sweep(&db).unwrap(), 0);
    drop(hold);
    assert_eq!(blobs.get(&conn, &pending).unwrap(), b"pending-bytes");
}

/// The one-time move of undo copies out of the database survives a crash
/// at every point it can stop: a file written whose row is still there, a
/// file at its name with the wrong bytes, a file left half written. After
/// the move runs again every copy reads from the folder and its row is
/// gone. A row whose bytes do not match its name is never moved or used.
#[test]
fn a_crash_in_the_move_out_of_the_database_loses_no_undo_copy() {
    let fix = fixture("undo-move");
    let conn = open_db(&fix);
    let blobs = blobs(&fix);
    let dir = blobs.dir().clone();
    let copies: [&[u8]; 4] = [
        b"written-before-the-crash",
        b"not-started",
        b"wrong-bytes-at-its-name",
        b"half-written",
    ];
    let hashes: Vec<String> = copies.iter().map(|bytes| sha256_hex(bytes)).collect();
    for (index, (sha256, bytes)) in hashes.iter().zip(copies).enumerate() {
        conn.execute(
            "INSERT INTO library_publish_blobs (sha256, bytes) VALUES (?1, ?2)",
            rusqlite::params![sha256, bytes],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO library_publish_blob_refs (sha256, owner_kind, owner_id) \
             VALUES (?1, 'baseline', ?2)",
            rusqlite::params![sha256, format!("t{index}")],
        )
        .unwrap();
    }
    let damaged = sha256_hex(b"what-it-should-hold");
    conn.execute(
        "INSERT INTO library_publish_blobs (sha256, bytes) VALUES (?1, ?2)",
        rusqlite::params![damaged, b"what-it-holds".as_slice()],
    )
    .unwrap();
    undo_put(&fix, copies[0]);
    let wrong = dir.file_path(&hashes[2]).unwrap();
    std::fs::create_dir_all(wrong.parent().unwrap()).unwrap();
    std::fs::write(&wrong, b"something else").unwrap();
    let half = dir.file_path(&hashes[3]).unwrap();
    std::fs::create_dir_all(half.parent().unwrap()).unwrap();
    std::fs::write(
        half.with_file_name(format!(".tmp-{}-1-0", hashes[3])),
        b"half",
    )
    .unwrap();

    let db = restart(&fix);
    assert_eq!(blobs.move_out_of_database(&db, &|| true).unwrap(), 4);
    blobs.sweep(&db).unwrap();
    for (sha256, bytes) in hashes.iter().zip(copies) {
        assert_eq!(dir.read(sha256).unwrap(), Stored::Found(bytes.to_vec()));
        assert_eq!(blobs.get(&conn, sha256).unwrap(), bytes);
    }
    let left: Vec<String> = conn
        .prepare("SELECT sha256 FROM library_publish_blobs")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(left, vec![damaged.clone()]);
    assert!(dir.shard(&hashes[3][..2]).unwrap().temps.is_empty());
    assert!(blobs.get(&conn, &damaged).is_err());
}

// --- Publish hardening briefs: gate strictness, 4xx path hygiene,
// symlink refusal, MP3 frame survival. ---

#[test]
fn capability_gate_rejects_wma_and_unhandled_capabilities() {
    let gate = CapabilityGate::production();
    let fp = FileFingerprint {
        size: 1,
        sha256: "x".to_string(),
        stat: None,
    };
    // WMA has no reader, so no plan can name it: a stored one that does
    // never decodes.
    let mut stored = serde_json::to_value(plan_item(
        "t",
        "s.flac",
        "d.flac",
        fp.clone(),
        PlanKind::SamePath,
    ))
    .unwrap();
    stored["format"] = "wma".into();
    assert!(serde_json::from_value::<PlanItem>(stored).is_err());
    // Raw AAC has no artwork path.
    let mut aac_art = plan_item("t", "s.flac", "d.flac", fp.clone(), PlanKind::SamePath);
    aac_art.format = AudioFormat::Aac;
    aac_art.capabilities = vec![Capability::Artwork];
    let err = gate.check(&aac_art).unwrap_err();
    assert!(matches!(err, PublishError::Capability(_)), "got {err:?}");
    assert!(err.to_string().contains("aac"), "{err}");
    // Capabilities staging cannot express fail loudly, never as a
    // silent half-manage downstream.
    for capability in [Capability::Genre, Capability::Rename, Capability::Scrub] {
        let mut item = plan_item("t", "s.flac", "d.flac", fp.clone(), PlanKind::SamePath);
        item.capabilities = vec![capability];
        let err = gate.check(&item).unwrap_err();
        assert!(matches!(err, PublishError::Capability(_)), "got {err:?}");
        assert!(
            err.to_string().contains(capability.as_str()),
            "{capability:?}: {err}"
        );
    }
    // The wired surface still passes: metadata plus moves.
    let item = plan_item("t", "s.flac", "d.flac", fp, PlanKind::SamePath);
    gate.check(&item).unwrap();
}

#[test]
fn error_messages_name_files_not_server_paths() {
    let fix = fixture("m1-paths");
    let root_text = fix.dir.to_string_lossy().into_owned();
    // Sandbox escape: no path at all.
    let outside = fix.dir.join("elsewhere");
    let err = fix.sandbox.ensure_under_roots(&outside).unwrap_err();
    assert!(!err.to_string().contains(&root_text), "{err}");
    // Missing and symlinked files: file name only.
    let missing = fix.sandbox.resolve("music", "gone.flac").unwrap();
    let err = publish::paths::hash_regular_file(&missing).unwrap_err();
    assert!(matches!(err, PublishError::Validation(_)), "got {err:?}");
    assert!(err.to_string().contains("gone.flac"), "{err}");
    assert!(!err.to_string().contains(&root_text), "{err}");
    #[cfg(unix)]
    {
        let target = fix.dir.join("real.bin");
        std::fs::write(&target, b"real").unwrap();
        let link = fix.sandbox.resolve("music", "alias.flac").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = publish::paths::hash_regular_file(&link).unwrap_err();
        assert!(matches!(err, PublishError::UnsafePath(_)), "got {err:?}");
        assert!(err.to_string().contains("alias.flac"), "{err}");
        assert!(!err.to_string().contains(&root_text), "{err}");
    }
    // Tag staging on garbage bytes: the hidden temp path stays home.
    let mut updates = TagUpdates::new();
    updates.insert(TagTarget::Field(TagField::Title), vec!["X".to_string()]);
    let temp = fix.dir.join("w.tmp.flac");
    std::fs::write(&temp, [0u8; 64]).unwrap();
    let err = publish::staging::stage_tags(&temp, &updates, None).unwrap_err();
    assert!(matches!(err, PublishError::Validation(_)), "got {err:?}");
    assert!(!err.to_string().contains(&root_text), "{err}");
    // Reading the current tag document off garbage: file name only.
    let garbage = fix.sandbox.resolve("music", "garbage.flac").unwrap();
    std::fs::write(&garbage, [0u8; 64]).unwrap();
    let err = publish::staging::document_from_file(track_file(&garbage)).unwrap_err();
    assert!(!err.to_string().contains(&root_text), "{err}");
    assert!(err.to_string().contains("garbage.flac"), "{err}");
    // The collision gate on a symlinked destination: root and relative
    // path only.
    let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("target", &dest).unwrap();
    let (bundle, _) = two_track_bundle(&fix, PlanKind::Move);
    let err = CollisionGate::check_bundle(&fix.sandbox, &bundle).unwrap_err();
    assert!(
        matches!(err, PublishError::UnsafePath(_)),
        "collision gate: got {err:?}"
    );
    assert!(!err.to_string().contains(&root_text), "{err}");
}

/// One same-path retag of `rel`, which holds the committed FLAC fixture.
fn retag_bundle(
    fix: &Fixture,
    id: &str,
    rel: &str,
    title: &str,
) -> (PlanBundle, BTreeMap<String, TagDocument>) {
    let bytes = std::fs::read(fix.sandbox.resolve("music", rel).unwrap()).unwrap();
    let fingerprint = FileFingerprint {
        size: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
        stat: None,
    };
    let mut item = plan_item("track-s", rel, rel, fingerprint, PlanKind::SamePath);
    item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(fix, "track-s");
    item.managed_updates
        .insert(TagTarget::Field(TagField::Title), vec![title.to_string()]);
    let bundle = plan_bundle(id, vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-s".to_string(), TagDocument::empty());
    (bundle, docs)
}

/// A file name close to the 255-byte limit leaves no room for a hidden
/// name built around it: the track is still published and retagged.
#[test]
fn a_240_byte_file_name_is_published_and_retagged() {
    let fix = fixture("long-name");
    // Two-byte letters after one plain one: the cut falls inside a letter.
    let long_rel = format!("organized/n{}.flac", "\u{e9}".repeat(117));
    assert_eq!(long_rel.len() - "organized/".len(), 240);
    let fp = write_fixture_source(&fix, "music", "staging/s.flac", "management_full.flac");
    let item = plan_item("track-s", "staging/s.flac", &long_rel, fp, PlanKind::Move);
    let bundle = plan_bundle("bundle-long-move", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-s".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    let (bundle, docs) = retag_bundle(&fix, "bundle-long-retag", &long_rel, "Retagged");
    let (sealed, live) = seal(&bundle);
    publisher.publish(&sealed, &live, &docs).unwrap();

    let dest = fix.sandbox.resolve("music", &long_rel).unwrap();
    let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Flac).unwrap();
    assert_eq!(tag.title, "Retagged");
    tags::probe(track_file(&dest)).unwrap();
    assert!(hidden_leftovers(&fix.dir).is_empty());

    // The longest hidden name is a tag write's temp, which ends in the
    // container's extension. It keeps the start of the file's name and
    // stays short.
    let temp = fix
        .sandbox
        .audio_temp_path_for(&dest, "bundle-long-retag-000-audio", "flac")
        .unwrap();
    let temp = temp.file_name().unwrap().to_string_lossy().into_owned();
    assert!(temp.contains(".n\u{e9}"), "{temp}");
    assert!(temp.len() <= 128, "{} bytes", temp.len());
}

/// A hidden working name that someone turned into a symlink is unlinked,
/// never written through: the files the links point at keep their bytes.
#[test]
fn a_symlink_at_a_hidden_working_name_is_never_written_through() {
    let fix = fixture("temp-symlink");
    write_fixture_source(&fix, "music", "staging/s.flac", "management_full.flac");
    let (bundle, docs) = retag_bundle(&fix, "bundle-link", "staging/s.flac", "Retagged");
    let dest = fix.sandbox.resolve("music", "staging/s.flac").unwrap();
    let temp = fix
        .sandbox
        .audio_temp_path_for(&dest, "bundle-link-000-audio", "flac")
        .unwrap();
    let victim = fix.dir.join("victim-temp");
    std::fs::write(&victim, b"theirs").unwrap();
    std::os::unix::fs::symlink(&victim, &temp).unwrap();
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    assert_eq!(std::fs::read(&victim).unwrap(), b"theirs");

    let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Flac).unwrap();
    assert_eq!(tag.title, "Retagged");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A retag keeps the permission bits of the file it replaces. Two modes,
/// so one of them is never what a new file gets by default here.
#[test]
fn a_retag_keeps_the_files_permission_bits() {
    use std::os::unix::fs::PermissionsExt as _;
    let fix = fixture("keep-mode");
    write_fixture_source(&fix, "music", "staging/s.flac", "management_full.flac");
    let dest = fix.sandbox.resolve("music", "staging/s.flac").unwrap();
    let publisher = open_publisher(&fix);
    for bits in [0o664, 0o640] {
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(bits)).unwrap();
        let title = format!("Retagged {bits:o}");
        let (bundle, docs) = retag_bundle(
            &fix,
            &format!("bundle-mode-{bits:o}"),
            "staging/s.flac",
            &title,
        );
        let (sealed, live) = seal(&bundle);
        publisher.publish(&sealed, &live, &docs).unwrap();

        let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Flac).unwrap();
        assert_eq!(tag.title, title);
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, bits, "{bits:o}");
    }
}

/// A bundle journaled before hidden names changed still resumes: recovery
/// keeps the backup name its row holds, so a link an interrupted put-back
/// left under that name is recognised and removed, not stranded.
#[test]
fn rows_with_old_style_hidden_names_resume() {
    let fix = fixture("old-names");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::SamePath);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::AfterBackupJournaled));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);

    let db = restart(&fix);

    let conn = open_db(&fix);
    let mut backups = 0;
    for journal in JournalStore::new(&conn).bundle("bundle-1").unwrap() {
        let dest = fix
            .sandbox
            .resolve(&journal.dest_root, &journal.dest_rel)
            .unwrap();
        let old_name = |ending: &str| {
            dest.with_file_name(format!(
                "{}{}.{}.{ending}",
                publish::HIDDEN_PREFIX,
                journal.id,
                dest.file_name().unwrap().to_string_lossy()
            ))
        };
        let staged = old_name("tmp");
        std::fs::rename(&journal.staged, &staged).unwrap();
        conn.execute(
            "UPDATE library_publish_journal SET staged = ?1 WHERE id = ?2",
            rusqlite::params![staged.to_string_lossy(), journal.id],
        )
        .unwrap();
        if journal.backup.is_some() {
            let backup = old_name("bak");
            std::fs::hard_link(&dest, &backup).unwrap();
            conn.execute(
                "UPDATE library_publish_journal SET backup = ?1 WHERE id = ?2",
                rusqlite::params![backup.to_string_lossy(), journal.id],
            )
            .unwrap();
            backups += 1;
        }
    }
    assert_eq!(backups, 1);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::ResumedCommitted);
    for item in bundle.items.iter() {
        let dest = fix
            .sandbox
            .resolve(&item.dest_root, &item.dest_rel)
            .unwrap();
        assert_staged(&dest, &item.track_id);
    }
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// Splice raw ID3v2.4 frames ahead of the existing tag, fixing the
/// header size. Mirrors the tags-slice helper: lofty's own save
/// cannot plant unknown frames while upstream #732 is open.
fn id3_inject_frames(path: &std::path::Path, frames: &[(&str, &[u8])]) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..3], b"ID3");
    assert_eq!(bytes[3], 4);
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
    let mut injected = Vec::new();
    for (id, payload) in frames {
        injected.extend_from_slice(id.as_bytes());
        let len = payload.len();
        injected.extend_from_slice(&[
            ((len >> 21) & 0x7F) as u8,
            ((len >> 14) & 0x7F) as u8,
            ((len >> 7) & 0x7F) as u8,
            (len & 0x7F) as u8,
        ]);
        injected.extend_from_slice(&[0, 0]);
        injected.extend_from_slice(payload);
    }
    let new_size = size + injected.len();
    let mut out = bytes[..6].to_vec();
    out.extend_from_slice(&[
        ((new_size >> 21) & 0x7F) as u8,
        ((new_size >> 14) & 0x7F) as u8,
        ((new_size >> 7) & 0x7F) as u8,
        (new_size & 0x7F) as u8,
    ]);
    out.extend_from_slice(&injected);
    out.extend_from_slice(&bytes[10..]);
    std::fs::write(path, out).unwrap();
}

#[test]
fn mp3_unknown_frames_survive_publish_staging() {
    let fix = fixture("preserve-mp3");
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'staging/s.mp3' WHERE id = 'track-s'",
            [],
        )
        .unwrap();
    let source = fix.sandbox.resolve("music", "staging/s.mp3").unwrap();
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::copy(fixtures_dir().join("management_full.mp3"), &source).unwrap();
    let mut wxxx = vec![3u8];
    wxxx.extend_from_slice(b"ZZZ_LINK\0https://example.invalid/publish");
    let mut priv_frame = b"com.example.publish\0".to_vec();
    priv_frame.extend_from_slice(b"opaque-publish");
    id3_inject_frames(&source, &[("PRIV", &priv_frame), ("WXXX", &wxxx)]);
    let bytes = std::fs::read(&source).unwrap();
    let fp = FileFingerprint {
        size: bytes.len() as u64,
        sha256: sha256_hex(&bytes),
        stat: None,
    };
    let mut item = plan_item(
        "track-s",
        "staging/s.mp3",
        "staging/s.mp3",
        fp,
        PlanKind::SamePath,
    );
    item.format = AudioFormat::Mp3;
    let bundle = plan_bundle("bundle-mp3", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-s".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    let dest = fix.sandbox.resolve("music", "staging/s.mp3").unwrap();
    let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Mp3).unwrap();
    assert_eq!(tag.title, "Title track-s");
    let saved = std::fs::read(&dest).unwrap();
    for needle in [
        b"opaque-publish".as_slice(),
        b"https://example.invalid/publish".as_slice(),
        b"com.example.publish".as_slice(),
        b"ZZZ_LINK".as_slice(),
    ] {
        assert!(
            saved.windows(needle.len()).any(|window| window == needle),
            "missing {needle:?}"
        );
    }
    tags::probe(track_file(&dest)).unwrap();
}

// --- Recycle-bin expiry briefs: only a copy a row names, as it was binned,
// in a bin set now, with nothing holding it, is ever deleted. ---

/// The expiry passes' clock: a fixed point well after every fixture.
const EXPIRY_NOW_MS: i64 = 4_000_000_000_000;
const RETENTION_DAYS: i64 = 30;
/// A copy recycled 31 days before [`EXPIRY_NOW_MS`], due to expire.
const RECYCLED_OLD: f64 = (EXPIRY_NOW_MS / 1000 - 31 * 86_400) as f64;
/// A copy recycled 29 days before it, still kept.
const RECYCLED_YOUNG: f64 = (EXPIRY_NOW_MS / 1000 - 29 * 86_400) as f64;

/// Remove `track-a` and `track-b` into the fixture's bin, and answer each
/// track's copy there.
fn recycle_two(fix: &Fixture) -> BTreeMap<String, PathBuf> {
    write_source(fix, "music", "staging/a.flac", b"first removed file");
    write_source(fix, "music", "staging/b.flac", b"second removed file");
    let bundle = removal_bundle(
        fix,
        &fix.sandbox,
        "music",
        &[("track-a", "staging/a.flac"), ("track-b", "staging/b.flac")],
    );
    let (sealed, live) = seal(&bundle);
    let outcome = open_publisher(fix)
        .publish(&sealed, &live, &BTreeMap::new())
        .unwrap();
    assert_eq!(outcome, PublishOutcome::Committed);
    let conn = open_db(fix);
    let mut statement = conn
        .prepare("SELECT replaced_track_id, recycle_to FROM library_publish_replacements")
        .unwrap();
    let copies: BTreeMap<String, PathBuf> = statement
        .query_map([], |row| {
            Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?)))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(copies.len(), 2);
    assert!(copies.values().all(|copy| copy.is_file()));
    copies
}

/// Say `track`'s copy reached the bin at `secs`.
fn recycled_at(fix: &Fixture, track: &str, secs: f64) {
    open_db(fix)
        .execute(
            "UPDATE library_publish_replacements SET recycled_at = ?2 \
             WHERE replaced_track_id = ?1",
            rusqlite::params![track, (secs * 1000.0) as i64],
        )
        .unwrap();
}

/// When `track`'s copy was expired, if it was.
fn expired_at(fix: &Fixture, track: &str) -> Option<i64> {
    open_db(fix)
        .query_row(
            "SELECT expired_at FROM library_publish_replacements WHERE replaced_track_id = ?1",
            [track],
            |row| row.get(0),
        )
        .unwrap()
}

/// One expiry pass over `sandbox`'s bins, reading `page` rows at a time.
fn run_expiry(fix: &Fixture, sandbox: &Sandbox, page: usize) -> publish::expiry::ExpiryReport {
    expire_with(
        fix,
        sandbox,
        publish::expiry::ExpiryPass {
            retention_days: RETENTION_DAYS,
            now_ms: EXPIRY_NOW_MS,
            page,
            due_before_ms: None,
        },
        || (),
    )
    .unwrap()
}

fn expire_with(
    fix: &Fixture,
    sandbox: &Sandbox,
    pass: publish::expiry::ExpiryPass,
    before_lock: impl Fn(),
) -> Result<publish::expiry::ExpiryReport, PublishError> {
    publish::expiry::expire(
        &restart(fix),
        &pass,
        &publish::expiry::ExpiryMemory::default(),
        &|| Some(sandbox.clone()),
        before_lock,
        &|| true,
    )
}

/// Recycle-bin expiry lifecycle and safety rules: retention cutoff, deleted
/// entries, unmounted-bin protection (including racing before lock and
/// deleting the last other entry), pre-bin and post-bin edits, Empty confirm
/// racing in-flight removals, crash before marking expired_at, outside-bin
/// and symlink safety, active put-back hold, untracked legacy entry pruning,
/// and v2 bin marker gating.
#[test]
fn recycle_bin_expiry_lifecycle_and_safety_matrix() {
    // 1. Expired copy goes with its entry folder, young stays, user-deleted copy marked gone.
    {
        let case = "expired_goes_young_stays_and_deleted_marked_gone";
        let fix = fixture("expiry-age");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        recycled_at(&fix, "track-b", RECYCLED_YOUNG);

        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.deleted, 1, "{case}");
        assert!(!copies["track-a"].parent().unwrap().exists(), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), Some(EXPIRY_NOW_MS), "{case}");
        assert!(copies["track-b"].is_file(), "{case}");
        assert_eq!(expired_at(&fix, "track-b"), None, "{case}");

        std::fs::remove_file(&copies["track-b"]).unwrap();
        recycled_at(&fix, "track-b", RECYCLED_OLD);
        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.gone, 1, "{case}");
        assert_eq!(expired_at(&fix, "track-b"), Some(EXPIRY_NOW_MS), "{case}");
        assert!(!copies["track-b"].parent().unwrap().exists(), "{case}");
    }

    // 2. Unmounted-bin guard: empty bin waits until another entry shows, re-checks under lock,
    //    and records proof before deleting the last other entry.
    {
        let case = "unmounted_bin_every_entry_gone";
        let fix = fixture("expiry-unmounted");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        recycled_at(&fix, "track-b", RECYCLED_OLD);
        for copy in copies.values() {
            std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
        }
        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.waited, 2, "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
        assert_eq!(expired_at(&fix, "track-b"), None, "{case}");

        let case = "unmounted_bin_other_entry_shows";
        std::fs::create_dir_all(fix.dir.join("bin/29990101T000000-0a0b0c0d")).unwrap();
        run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(expired_at(&fix, "track-a"), Some(EXPIRY_NOW_MS), "{case}");
        assert_eq!(expired_at(&fix, "track-b"), Some(EXPIRY_NOW_MS), "{case}");

        let case = "unmounted_bin_other_goes_before_lock";
        let fix = fixture("expiry-unmounted-late");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        recycled_at(&fix, "track-b", RECYCLED_YOUNG);
        std::fs::remove_dir_all(copies["track-a"].parent().unwrap()).unwrap();
        let other = copies["track-b"].parent().unwrap().to_path_buf();
        let aside = fix.dir.join("aside");
        let report = expire_with(
            &fix,
            &fix.sandbox,
            publish::expiry::ExpiryPass {
                retention_days: RETENTION_DAYS,
                now_ms: EXPIRY_NOW_MS,
                page: 200,
                due_before_ms: None,
            },
            || {
                let _ = std::fs::rename(&other, &aside);
            },
        )
        .unwrap();
        assert_eq!((report.waited, report.gone), (1, 0), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");

        let case = "unmounted_bin_deletes_last_other_entry";
        let fix = fixture("expiry-gone-and-due");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        recycled_at(&fix, "track-b", RECYCLED_OLD + 10.0);
        std::fs::remove_dir_all(copies["track-b"].parent().unwrap()).unwrap();
        let report = expire_with(
            &fix,
            &fix.sandbox,
            publish::expiry::ExpiryPass {
                retention_days: 0,
                now_ms: EXPIRY_NOW_MS,
                page: 200,
                due_before_ms: Some(EXPIRY_NOW_MS),
            },
            || (),
        )
        .unwrap();
        assert_eq!((report.deleted, report.gone), (1, 1), "{case}");
        assert!(!copies["track-a"].exists(), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), Some(EXPIRY_NOW_MS), "{case}");
        assert_eq!(expired_at(&fix, "track-b"), Some(EXPIRY_NOW_MS), "{case}");
    }

    // 3. A removed file edited in place before reaching the bin expires cleanly once due.
    {
        let case = "edited_before_bin_expires_when_due";
        let fix = fixture("expiry-edited-before-bin");
        write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let bundle = removal_bundle(
            &fix,
            &fix.sandbox,
            "music",
            &[("track-a", "staging/a.flac")],
        );
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
        assert!(
            matches!(
                publisher.publish(&sealed, &live, &BTreeMap::new()),
                Err(PublishError::InjectedCrash(_))
            ),
            "{case}"
        );
        drop(publisher);
        let hidden = hidden_leftovers(&fix.dir.join("music"));
        assert_eq!(hidden.len(), 1, "{case}");
        edit_keeping_size_and_mtime(&hidden[0]);
        reconcile(&restart(&fix), &fix.sandbox).unwrap();
        let binned = files_under(&fix.dir.join("bin"));
        assert_eq!(binned.len(), 1, "{case}: the edited file is in the bin");
        recycled_at(&fix, "track-a", RECYCLED_OLD);

        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!((report.deleted, report.changed), (1, 0), "{case}");
        assert!(!binned[0].exists(), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), Some(EXPIRY_NOW_MS), "{case}");
    }

    // 4. Empty confirmed while a removal is in flight keeps files stamped after confirmation.
    {
        let case = "empty_confirm_keeps_in_flight_removal";
        let fix = fixture("empty-in-flight");
        write_source(&fix, "music", "staging/a.flac", b"removed while confirming");
        let bundle = removal_bundle(
            &fix,
            &fix.sandbox,
            "music",
            &[("track-a", "staging/a.flac")],
        );
        let (sealed, live) = seal(&bundle);
        let clock = ManualClock::at(DAY_50_MS);
        let mut publisher = Publisher::new(
            fix.sandbox.clone(),
            restart(&fix),
            FixedSpace(u64::MAX),
            jobs(&restart(&fix)),
            std::sync::Arc::new(clock.clone()),
            blobs(&fix),
        );
        let confirmed = DAY_50_MS + 1_000;
        let landing = clock.clone();
        publisher.set_before_set_aside(Some(Box::new(move |_| landing.set(DAY_50_MS + 2_000))));
        assert_eq!(
            publisher.publish(&sealed, &live, &BTreeMap::new()).unwrap(),
            PublishOutcome::Committed,
            "{case}"
        );
        let binned = files_under(&fix.dir.join("bin"));
        assert_eq!(binned.len(), 1, "{case}");

        let report = expire_with(
            &fix,
            &fix.sandbox,
            publish::expiry::ExpiryPass {
                retention_days: 0,
                now_ms: DAY_50_MS + 3_000,
                page: 200,
                due_before_ms: Some(confirmed),
            },
            || (),
        )
        .unwrap();
        assert_eq!(report.deleted, 0, "{case}");
        assert!(binned[0].is_file(), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
    }

    // 5. Copies deleted before a crash leave entry folders and are marked gone on the next pass.
    {
        let case = "crash_before_mark_marked_on_next_pass";
        let fix = fixture("expiry-crash-before-mark");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        recycled_at(&fix, "track-b", RECYCLED_OLD);
        open_db(&fix)
            .execute_batch(
                "CREATE TRIGGER no_marks BEFORE UPDATE OF expired_at \
                 ON library_publish_replacements BEGIN SELECT RAISE(ABORT, 'no marks'); END;",
            )
            .unwrap();
        let first = expire_with(
            &fix,
            &fix.sandbox,
            publish::expiry::ExpiryPass {
                retention_days: RETENTION_DAYS,
                now_ms: EXPIRY_NOW_MS,
                page: 200,
                due_before_ms: None,
            },
            || (),
        );
        assert!(first.is_err(), "{case}: the marks were not written");
        assert!(copies.values().all(|copy| !copy.exists()), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
        open_db(&fix)
            .execute_batch("DROP TRIGGER no_marks")
            .unwrap();

        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.gone, 2, "{case}");
        assert_eq!(expired_at(&fix, "track-a"), Some(EXPIRY_NOW_MS), "{case}");
        assert_eq!(expired_at(&fix, "track-b"), Some(EXPIRY_NOW_MS), "{case}");
        assert!(
            copies.values().all(|copy| !copy.parent().unwrap().exists()),
            "{case}"
        );
    }

    // 6. A copy edited in the bin after landing (keeping size and mtime) is kept.
    {
        let case = "edited_in_bin_after_landing_is_kept";
        let fix = fixture("expiry-edited-in-bin");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        edit_keeping_size_and_mtime(&copies["track-a"]);
        let edited = std::fs::read(&copies["track-a"]).unwrap();

        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.changed, 1, "{case}");
        assert_eq!(std::fs::read(&copies["track-a"]).unwrap(), edited, "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
        assert!(
            !copies["track-b"].exists(),
            "{case}: the unchanged copy goes"
        );
    }

    // 7. Copies in an old bin or behind a symlink stay untouched without stalling later due copies.
    {
        let case = "outside_current_bin_is_kept";
        let fix = fixture("expiry-old-bin");
        let copies = recycle_two(&fix);
        let entry = copies["track-a"].parent().unwrap();
        let moved = fix.dir.join("old-bin").join(entry.file_name().unwrap());
        std::fs::create_dir_all(fix.dir.join("old-bin")).unwrap();
        std::fs::rename(entry, &moved).unwrap();
        let moved_copy = moved.join(copies["track-a"].file_name().unwrap());
        open_db(&fix)
            .execute(
                "UPDATE library_publish_replacements SET recycle_to = ?1 \
                 WHERE replaced_track_id = 'track-a'",
                [moved_copy.to_string_lossy()],
            )
            .unwrap();
        recycled_at(&fix, "track-a", RECYCLED_OLD - 10.0);
        recycled_at(&fix, "track-b", RECYCLED_OLD);

        run_expiry(&fix, &fix.sandbox, 1);
        assert!(moved_copy.is_file(), "{case}: old bin left alone");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
        assert!(
            !copies["track-b"].exists(),
            "{case}: due copy behind it goes"
        );

        let case = "symlink_entry_is_kept";
        let fix = fixture("expiry-link");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        let entry = copies["track-a"].parent().unwrap();
        let elsewhere = fix.dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let target = elsewhere.join(copies["track-a"].file_name().unwrap());
        std::fs::rename(&copies["track-a"], &target).unwrap();
        std::fs::remove_dir(entry).unwrap();
        std::os::unix::fs::symlink(&elsewhere, entry).unwrap();

        run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"first removed file",
            "{case}"
        );
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");
    }

    // 8. A copy held by an active put-back stays until the journal reaches cleaned.
    {
        let case = "put_back_held_copy_kept_until_cleaned";
        let fix = fixture("expiry-put-back");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_OLD);
        open_db(&fix)
            .execute_batch(
                "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel, \
                 staged, staged_sha256, track_id, state) VALUES ('pb-putback-000', 'pb', \
                 'put_back', 'music', 'staging/a.flac', '.dn-pb', 'x', 'track-a', 'staged')",
            )
            .unwrap();

        run_expiry(&fix, &fix.sandbox, 200);
        assert!(copies["track-a"].is_file(), "{case}");
        assert_eq!(expired_at(&fix, "track-a"), None, "{case}");

        open_db(&fix)
            .execute_batch(
                "UPDATE library_publish_journal SET state = 'cleaned' WHERE id = 'pb-putback-000'",
            )
            .unwrap();
        run_expiry(&fix, &fix.sandbox, 200);
        assert!(!copies["track-a"].exists(), "{case}");
    }

    // 9. Untracked legacy entries prune only old plain-file folders matching our naming shape.
    {
        let case = "untracked_legacy_entries_prune_only_old_plain_files";
        let fix = fixture("expiry-legacy");
        let copies = recycle_two(&fix);
        recycled_at(&fix, "track-a", RECYCLED_YOUNG);
        recycled_at(&fix, "track-b", RECYCLED_YOUNG);
        let bin = fix.dir.join("bin");
        let plain = bin.join("20200101T000000-0a1b2c3d");
        let nested = bin.join("20200101T000000-1a2b3c4d");
        let foreign = bin.join("20200101T000000-notours");
        let young = bin.join("20960920T000000-2a2b2c2d");
        for dir in [&plain, &nested.join("sub"), &foreign, &young] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(plain.join("old.flac"), b"old").unwrap();
        std::fs::write(nested.join("sub/old.flac"), b"old").unwrap();
        std::fs::write(foreign.join("old.flac"), b"old").unwrap();
        std::fs::write(young.join("young.flac"), b"young").unwrap();

        let report = run_expiry(&fix, &fix.sandbox, 200);
        assert_eq!(report.legacy_deleted, 1, "{case}");
        assert!(!plain.exists(), "{case}");
        assert!(nested.join("sub/old.flac").is_file(), "{case}");
        assert!(foreign.join("old.flac").is_file(), "{case}");
        assert!(young.join("young.flac").is_file(), "{case}");
        assert!(copies.values().all(|copy| copy.is_file()), "{case}");
    }

    // 10. A v2 bin keeps old entries until first use marks it with BIN_MARKER.
    {
        use droppedneedle_library::scan::models::EffectivePolicy;
        use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
        use publish::bin::{BIN_MARKER, record_v2_path};

        let case = "v2_bin_waits_for_marker_before_pruning";
        let fix = fixture("bin-v2-expiry");
        let vault = fix.dir.join("vault");
        std::fs::create_dir_all(vault.join("bin")).unwrap();
        let bin = std::fs::canonicalize(vault.join("bin")).unwrap();
        let configured = bin.display().to_string();
        let old = bin.join("20200101T000000-0a1b2c3d");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("old.flac"), b"v2-binned-file").unwrap();
        let db = restart(&fix);
        let mut conn = open_db(&fix);
        let tx = conn.transaction().unwrap();
        record_v2_path(&tx, &configured, 1).unwrap();
        tx.commit().unwrap();
        let (_runtime, _platform, bins) = bin_source(&fix, &db, &configured);
        let (library, resolved) = fixture_roots(&fix);
        let registry = RootRegistry::new(
            library
                .iter()
                .map(|root| {
                    LibraryRoot::new(&root.id, root.dir.clone(), EffectivePolicy::Automatic)
                })
                .collect(),
            true,
            "rev-1",
        );
        let pruned = || {
            let mut roots = library.clone();
            roots.extend(bins.for_expiry(&registry).unwrap().0);
            Sandbox::new(roots).unwrap()
        };

        let report = run_expiry(&fix, &pruned(), 200);
        assert_eq!(report.legacy_deleted, 0, "{case}");
        assert!(old.join("old.flac").is_file(), "{case}: old entry stays");
        assert!(
            !bin.join(BIN_MARKER).exists(),
            "{case}: expiry marks nothing"
        );

        assert!(
            bins.current_over(&resolved).is_ok(),
            "{case}: first use marks"
        );
        let report = run_expiry(&fix, &pruned(), 200);
        assert_eq!(report.legacy_deleted, 1, "{case}");
        assert!(!old.exists(), "{case}");
    }
}

/// Expiry and recycle-bin selection guards: refuses `/`, download folders,
/// library roots (including `.recycle`), and slskd downloads/incomplete trees.
#[test]
fn recycle_bin_path_overlap_guards() {
    // 1. expiry_guard keeps only bins beside or strictly inside downloads.
    {
        let case = "expiry_guard_over_downloads_or_library";
        let scratch = ScratchDir::new("expiry-guard");
        let dir = scratch.to_path_buf();
        let music = dir.join("music");
        let staging = music.join(".recycle/staging");
        let complete = dir.join("downloads/complete");
        for folder in [&staging, &complete, &dir.join("bin")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let bins = vec![
            Root::bin("root", "/"),
            Root::bin("staging", staging.clone()),
            Root::bin("holds-downloads", dir.join("downloads")),
            Root::bin("holds-library", dir.clone()),
            Root::recycle_of("music", &music),
            Root::bin("inside-downloads", complete.join("bin")),
            Root::bin("beside", dir.join("bin")),
        ];
        let (kept, dropped) = publish::bin::expiry_guard(
            bins,
            &[Root::library("music", music.clone())],
            &[staging, complete],
            &[],
        );
        let kept: Vec<&str> = kept.iter().map(|bin| bin.id.as_str()).collect();
        assert_eq!(kept, ["inside-downloads", "beside"], "{case}");
        assert_eq!(dropped.len(), 5, "{case}");
    }

    // 2. Configured bins inside slskd's downloads or incomplete folders are refused.
    {
        use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
        use publish::bin::BinRefusal;

        let case = "bin_inside_slskd_folders";
        let scratch = ScratchDir::new("bin-slskd");
        let dir = scratch.to_path_buf();
        let (music, downloads, incomplete) = (
            dir.join("music"),
            dir.join("slskd/downloads"),
            dir.join("slskd/incomplete"),
        );
        for folder in [&music, &downloads, &incomplete] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let store = crate::common::config_store(&dir);
        store
            .save_secret_blocking(SlskdConnection {
                url: "http://slskd.invalid:5030".to_owned(),
                slskd_incomplete_mount: incomplete.to_string_lossy().into_owned(),
                ..SlskdConnection::default()
            })
            .unwrap();
        let guard = droppedneedle_acquire::wiring::recycle_guard(
            &store,
            dir.join("imports"),
            downloads.clone(),
            dir.join("plugins"),
        );
        let trees = guard().expect("the download settings read");
        let library = [Root::library("music", music)];

        for bin in [incomplete.join("bin"), downloads.join("bin")] {
            let choice = choose_bins(&bin.to_string_lossy(), &library, &trees).unwrap();
            assert_eq!(
                choice.refused,
                Some(BinRefusal::OverlapsDownloads),
                "{case}: {}",
                bin.display()
            );
        }
    }
}

// --- A file a plugin adds, and its undo. ---

/// A bundle that adds `bytes` at `rel` under the music root for the
/// plugin `toy`.
fn plugin_add(id: &str, rel: &str, bytes: &[u8]) -> PlanBundle {
    PlanBundle {
        id: id.to_string(),
        items: Vec::new(),
        profile_revision: 1,
        naming_revision: 1,
        policy_revision: 5,
        put_back: None,
        added: Some(Added {
            origin: Origin::Plugin("toy".to_string()),
            file: AddedFile {
                root_id: "music".to_string(),
                relative_path: rel.to_string(),
                sha256: sha256_hex(bytes),
                size: bytes.len() as u64,
            },
            undoes: None,
        }),
        removal: None,
        from_match: false,
        commit_as_undone: false,
    }
}

/// The states of a bundle's rows.
fn row_states(fix: &Fixture, bundle_id: &str) -> Vec<JournalState> {
    JournalStore::new(&open_db(fix))
        .bundle(bundle_id)
        .unwrap()
        .iter()
        .map(|row| row.state)
        .collect()
}

/// A crash at any step of a plugin's add leaves, after recovery, the file
/// placed whole with its change recorded under the plugin's name, or no
/// file at all; never a hidden temp. A crash while the temp was still
/// being written (a part copy) unwinds too.
#[test]
fn a_plugin_file_lands_whole_or_not_at_all_after_a_crash() {
    let bytes = b"bytes a plugin wrote".as_slice();
    let mut cases: Vec<(CrashPoint, bool)> = CrashPoint::all()
        .into_iter()
        .map(|point| (point, false))
        .collect();
    cases.push((CrashPoint::AfterTempWritten, false));
    cases.push((CrashPoint::AfterTempWritten, true));
    for (point, part_written) in cases {
        let case = format!("{point:?} part_written={part_written}");
        let fix = fixture("plugin-add-crash");
        let bundle = plugin_add("add-1", "notes/one.txt", bytes);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        assert!(
            matches!(
                publisher.publish_add(&sealed, &live, bytes.to_vec()),
                Err(PublishError::InjectedCrash(_))
            ),
            "{case}"
        );
        drop(publisher);
        if part_written {
            let temps = hidden_leftovers(&fix.dir);
            assert_eq!(temps.len(), 1, "{case}");
            std::fs::write(&temps[0], &bytes[..5]).unwrap();
        }
        let db = restart(&fix);
        reconcile(&db, &fix.sandbox).unwrap();
        let dest = fix.sandbox.resolve("music", "notes/one.txt").unwrap();
        if point == CrashPoint::AfterTempWritten {
            assert!(dest.symlink_metadata().is_err(), "{case}: nothing placed");
            assert_eq!(
                row_states(&fix, "add-1"),
                [JournalState::Compensated],
                "{case}"
            );
        } else {
            assert_eq!(std::fs::read(&dest).unwrap(), bytes, "{case}");
            assert_eq!(row_states(&fix, "add-1"), [JournalState::Cleaned], "{case}");
            let recorded = publish::operations::load_operation(&open_db(&fix), "add-1")
                .unwrap()
                .unwrap();
            assert_eq!(
                recorded.added.unwrap().origin.to_string(),
                "plugin:toy",
                "{case}"
            );
        }
        assert!(hidden_leftovers(&fix.dir).is_empty(), "{case}");
    }
}

/// A plugin's add never replaces a file: one already there, one that turns
/// up just before placement, and a folder that can only check and then
/// rename all refuse it, with the other file and the folder as they were.
#[test]
fn a_plugin_file_never_replaces_one() {
    let bytes = b"bytes a plugin wrote".as_slice();
    let theirs = b"a file that was there".as_slice();

    let fix = fixture("plugin-add-taken");
    let dest = fix.sandbox.resolve("music", "notes/one.txt").unwrap();
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, theirs).unwrap();
    let (sealed, live) = seal(&plugin_add("add-1", "notes/one.txt", bytes));
    let publisher = open_publisher(&fix);
    assert!(matches!(
        publisher.publish_add(&sealed, &live, bytes.to_vec()),
        Err(PublishError::Collision(_))
    ));
    assert_eq!(std::fs::read(&dest).unwrap(), theirs);
    assert!(hidden_leftovers(&fix.dir).is_empty());

    let fix = fixture("plugin-add-late");
    let dest = fix.sandbox.resolve("music", "notes/one.txt").unwrap();
    let (sealed, live) = seal(&plugin_add("add-1", "notes/one.txt", bytes));
    let mut publisher = open_publisher(&fix);
    publisher.set_before_place(Some(Box::new(move |dest| {
        std::fs::write(dest, b"a file that was there").unwrap();
    })));
    assert!(matches!(
        publisher.publish_add(&sealed, &live, bytes.to_vec()),
        Err(PublishError::Collision(_))
    ));
    assert_eq!(std::fs::read(&dest).unwrap(), theirs);
    assert_eq!(row_states(&fix, "add-1"), [JournalState::Compensated]);
    assert!(hidden_leftovers(&fix.dir).is_empty());

    let fix = fixture("plugin-add-check");
    fix.sandbox
        .set_placement_mode("music", PlacementMode::Check);
    let dest = fix.sandbox.resolve("music", "notes/one.txt").unwrap();
    let (sealed, live) = seal(&plugin_add("add-1", "notes/one.txt", bytes));
    let mut publisher = open_publisher(&fix);
    publisher.set_place_seams(Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    });
    assert!(matches!(
        publisher.publish_add(&sealed, &live, bytes.to_vec()),
        Err(PublishError::NoSafePlacement(_))
    ));
    assert!(dest.symlink_metadata().is_err(), "nothing was placed");
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A plugin's landed files are listed under its name, page by page; one
/// that never landed is not. Undo of an add takes the file away while it
/// still holds the bytes written, once, and the undo is not listed as a
/// file of its own. A file changed since stays and the undo says so; an
/// add that never landed, and the undo itself, cannot be undone.
#[test]
fn a_plugin_file_is_listed_and_taken_back_only_while_unchanged() {
    let bytes = b"bytes a plugin wrote".as_slice();
    let fix = fixture("plugin-files");
    let mut publisher = open_publisher(&fix);
    for (id, rel) in [("add-1", "notes/one.txt"), ("add-2", "notes/two.txt")] {
        let (sealed, live) = seal(&plugin_add(id, rel, bytes));
        assert_eq!(
            publisher
                .publish_add(&sealed, &live, bytes.to_vec())
                .unwrap(),
            PublishOutcome::Committed,
            "{id}"
        );
    }
    let (sealed, live) = seal(&plugin_add("add-3", "notes/three.txt", bytes));
    publisher.set_crash_point(Some(CrashPoint::AfterTempWritten));
    publisher
        .publish_add(&sealed, &live, bytes.to_vec())
        .unwrap_err();
    publisher.set_crash_point(None);
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    let listed = |plugin: &str| {
        let mut files = publish::add::plugin_files(&open_db(&fix), plugin, None, 10).unwrap();
        files.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
        files
            .into_iter()
            .map(|file| (file.bundle_id, file.file.relative_path, file.taken_back))
            .collect::<Vec<_>>()
    };
    let row = |id: &str, rel: &str, taken_back: bool| (id.to_string(), rel.to_string(), taken_back);
    assert_eq!(
        listed("toy"),
        [
            row("add-1", "notes/one.txt", false),
            row("add-2", "notes/two.txt", false)
        ],
        "a landed file is listed; one that never landed is not"
    );
    assert!(listed("other").is_empty());

    let take_back = |publisher: &mut Publisher<FixedSpace>, id: &str, undo: &str| {
        let added = publish::add::plan_take_back(&open_db(&fix), id).unwrap()?;
        publish::add::check_take_back(&fix.sandbox, &added.file)?;
        let bundle = PlanBundle {
            added: Some(added),
            ..plugin_add(undo, "unused", b"")
        };
        let (sealed, live) = seal(&bundle);
        publisher
            .publish_as(&sealed, &live, &BTreeMap::new(), None)
            .unwrap();
        Ok::<(), TakeBackRefusal>(())
    };

    let one = fix.sandbox.resolve("music", "notes/one.txt").unwrap();
    take_back(&mut publisher, "add-1", "undo-1").unwrap();
    assert!(one.symlink_metadata().is_err(), "the plugin's file is gone");
    assert_eq!(
        listed("toy"),
        [
            row("add-1", "notes/one.txt", true),
            row("add-2", "notes/two.txt", false)
        ],
        "the undo is not listed as a file of its own"
    );

    let first = publish::add::plugin_files(&open_db(&fix), "toy", None, 1).unwrap();
    let rest = publish::add::plugin_files(
        &open_db(&fix),
        "toy",
        Some((first[0].added_at, &first[0].bundle_id)),
        10,
    )
    .unwrap();
    assert_eq!(first.len() + rest.len(), 2, "two pages hold both files");
    assert_ne!(first[0].bundle_id, rest[0].bundle_id);

    assert_eq!(
        take_back(&mut publisher, "add-1", "undo-1b"),
        Err(TakeBackRefusal::AlreadyTakenBack)
    );
    assert_eq!(
        take_back(&mut publisher, "undo-1", "undo-1c"),
        Err(TakeBackRefusal::IsATakeBack)
    );

    let two = fix.sandbox.resolve("music", "notes/two.txt").unwrap();
    std::fs::write(&two, b"a person's edit").unwrap();
    assert_eq!(
        take_back(&mut publisher, "add-2", "undo-2"),
        Err(TakeBackRefusal::Changed("notes/two.txt".to_string()))
    );
    assert_eq!(std::fs::read(&two).unwrap(), b"a person's edit");

    assert_eq!(
        take_back(&mut publisher, "add-3", "undo-3"),
        Err(TakeBackRefusal::NotLanded)
    );
    assert!(hidden_leftovers(&fix.dir).is_empty());
}

/// A library folder whose `.recycle` is a link the bin checks refuse has
/// no bin, so its removals wait; Library Management's settings say so,
/// naming the folder, as they do for a refused configured bin.
#[tokio::test]
async fn a_refused_recycle_link_shows_in_the_settings() {
    use axum::http::StatusCode;

    let app = crate::common::TestApp::start("recycle-link-warning").await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(music.join("kept")).unwrap();
    let flac = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    std::fs::write(music.join("kept/01.flac"), &flac).unwrap();
    std::os::unix::fs::symlink(
        app.config.root_app_dir.join("nowhere"),
        music.join(".recycle"),
    )
    .unwrap();
    app.add_library_folder("music", &music).await;

    let (status, body) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let warning = body["recycle_bin_warning"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        warning.contains(&*music.to_string_lossy()) && warning.contains(".recycle"),
        "{warning:?}"
    );
    app.stop().await;
}

/// A plugin's file the scan made into a track goes missing once its add
/// is undone, with no scan asked for: the undo marks the folder for the
/// scan. Undo then answers 409 with the reason for an add already taken
/// back, for the take-back itself, and for a file changed or gone since.
#[tokio::test]
async fn a_taken_back_plugin_file_leaves_the_library() {
    use axum::http::StatusCode;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let app = crate::common::TestApp::start("plugin-take-back").await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    // A folder the walk finds empty reads as unmounted and keeps its
    // tracks, so another file stays beside the plugin's.
    let music = app.config.root_app_dir.join("music");
    let flac = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    std::fs::create_dir_all(music.join("kept")).unwrap();
    std::fs::write(music.join("kept/01.flac"), &flac).unwrap();
    app.add_library_folder("music", &music).await;
    let core = app.state().library.core.clone();
    let add = |rel: &'static str, bytes: Vec<u8>| {
        let core = core.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                core.add_plugin_file(
                    "toy",
                    rel,
                    bytes,
                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                    &Arc::new(AtomicBool::new(false)),
                    &|_: &Connection, _: i64| Ok(true),
                    &|_: &Connection, _: &str, _: i64| Ok(()),
                )
            })
            .await
            .unwrap()
            .unwrap()
            .bundle_id
        }
    };
    let availability = |rel: &str| -> Option<String> {
        app.db()
            .query_row(
                "SELECT availability FROM local_tracks \
                 WHERE root_id = 'music' AND relative_path = ?1",
                [rel],
                |row| row.get(0),
            )
            .ok()
    };
    let undo = |bundle: String| {
        app.call(
            "POST",
            "/api/v3/library/manage/undo",
            &headers,
            Some(serde_json::json!({"bundle_id": bundle})),
        )
    };
    let refused = |body: &serde_json::Value, why: &str| {
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.starts_with("Undo blocked: ") && message.contains(why),
            "{body}"
        );
    };

    let added = add("album/01.flac", flac).await;
    app.until("the scan indexes the plugin's file", || async {
        (availability("album/01.flac").as_deref() == Some("indexed")).then_some(())
    })
    .await;
    let (status, body) = undo(added.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let take_back = body["bundle_id"].as_str().unwrap().to_owned();
    assert!(!music.join("album/01.flac").exists());
    app.until("the scan finds the track gone", || async {
        (availability("album/01.flac").as_deref() == Some("missing")).then_some(())
    })
    .await;

    let (status, body) = undo(added).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    refused(&body, "already taken away");
    let (status, body) = undo(take_back).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    refused(&body, "can't be undone");

    let changed = add("notes/two.txt", b"plugin".to_vec()).await;
    std::fs::write(music.join("notes/two.txt"), b"a person's edit").unwrap();
    let (status, body) = undo(changed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    refused(&body, "notes/two.txt changed since the plugin wrote it");
    assert_eq!(
        std::fs::read(music.join("notes/two.txt")).unwrap(),
        b"a person's edit"
    );

    let gone = add("notes/three.txt", b"plugin".to_vec()).await;
    std::fs::remove_file(music.join("notes/three.txt")).unwrap();
    let (status, body) = undo(gone).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    refused(&body, "notes/three.txt is no longer there");
    app.stop().await;
}

// --- Folders: a write removes only the folders it made, and prunes the
// sources it moved away from. ---

/// A move whose cleanup a crash interrupted is finished by recovery, and
/// recovery prunes the source folders the move left empty, as a publish
/// that finishes by itself does. The library folder itself stays.
#[test]
fn recovery_of_an_interrupted_move_prunes_its_empty_source_folders() {
    for point in [CrashPoint::AfterCatalogCommit, CrashPoint::DuringCleanup] {
        let fix = fixture(&format!("prune-{}", point.as_str()));
        let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
        drop(publisher);

        let db = restart(&fix);
        reconcile(&db, &fix.sandbox).unwrap();
        let staging = fix.dir.join("music/staging");
        assert!(
            staging.symlink_metadata().is_err(),
            "{point:?}: staging/ pruned"
        );
        assert!(
            fix.dir.join("music/organized/a.flac").is_file(),
            "{point:?}"
        );
        assert!(fix.dir.join("music").is_dir(), "{point:?}");
    }
}

/// A move bound for a new folder, `new/artist/`, and for `kept/`, which
/// was there before, empty.
fn folder_bundle(fix: &Fixture) -> (PlanBundle, BTreeMap<String, TagDocument>) {
    let (mut bundle, docs) = two_track_bundle(fix, PlanKind::Move);
    bundle.items[0].dest_rel = "new/artist/a.flac".to_string();
    bundle.items[0].sidecars[0].dest_rel = "new/artist/cover.jpg".to_string();
    bundle.items[1].dest_rel = "kept/b.flac".to_string();
    std::fs::create_dir_all(fix.dir.join("music/kept")).unwrap();
    (bundle, docs)
}

fn no_safe_step() -> Seams {
    Seams {
        skip_rename: true,
        link_errno: Some(libc::EPERM),
        ..Seams::default()
    }
}

fn assert_sources_home(fix: &Fixture) {
    let original = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    for rel in ["staging/a.flac", "staging/b.flac"] {
        let source = fix.sandbox.resolve("music", rel).unwrap();
        assert_eq!(std::fs::read(source).unwrap(), original, "{rel} is home");
    }
}

/// How the unwind of a [`folder_bundle`] happens.
#[derive(Debug, Clone, Copy)]
enum FolderUnwind {
    /// The publish itself unwinds: no step can place the files.
    ByThePublish,
    /// A crash while staging; recovery unwinds.
    CrashWhileStaging(CrashPoint),
    /// The publish's unwind stopped before removing the folders it made,
    /// and another program then wrote into one of them; recovery finishes.
    StoppedFolderRemoval,
}

/// An unwind removes the folders the publish made for its files, and never
/// a folder that was there before, even an empty one, or one that now
/// holds another program's file. Whether the publish unwinds or recovery
/// does after a crash or a stopped folder removal, the sources are home
/// and nothing is left for a later pass.
#[test]
fn an_unwind_removes_only_the_folders_it_made() {
    for case in [
        FolderUnwind::ByThePublish,
        FolderUnwind::CrashWhileStaging(CrashPoint::AfterFirstFileStaged),
        FolderUnwind::CrashWhileStaging(CrashPoint::AfterTempWritten),
        FolderUnwind::StoppedFolderRemoval,
    ] {
        let fix = fixture("unwind-folders");
        let (mut bundle, docs) = folder_bundle(&fix);
        if let FolderUnwind::StoppedFolderRemoval = case {
            bundle.items[1].dest_rel = "other/b.flac".to_string();
        }
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        match case {
            FolderUnwind::ByThePublish => publisher.set_place_seams(no_safe_step()),
            FolderUnwind::CrashWhileStaging(point) => publisher.set_crash_point(Some(point)),
            FolderUnwind::StoppedFolderRemoval => {
                publisher.set_place_seams(no_safe_step());
                publisher.set_crash_point(Some(CrashPoint::BeforeFolderRemoval));
            }
        }
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        drop(publisher);

        let stray = fix.dir.join("music/other/notes.txt");
        if let FolderUnwind::ByThePublish = case {
            assert!(
                matches!(err, PublishError::NoSafePlacement(_)),
                "{case:?}: got {err:?}"
            );
        } else {
            assert!(
                matches!(err, PublishError::InjectedCrash(_)),
                "{case:?}: got {err:?}"
            );
            assert!(fix.dir.join("music/new/artist").is_dir(), "{case:?}");
            if let FolderUnwind::StoppedFolderRemoval = case {
                std::fs::write(&stray, b"someone else's").unwrap();
            }

            let db = restart(&fix);
            let results = reconcile(&db, &fix.sandbox).unwrap();
            if let FolderUnwind::StoppedFolderRemoval = case {
                assert_eq!(results.len(), 1, "{case:?}: {results:?}");
                assert_eq!(
                    std::fs::read(&stray).unwrap(),
                    b"someone else's",
                    "{case:?}: the other program's file stays"
                );
            } else {
                assert_eq!(
                    results[0].action,
                    publish::RecoveryAction::Compensated,
                    "{case:?}"
                );
                assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
            }
            let again = reconcile(&db, &fix.sandbox).unwrap();
            assert!(again.is_empty(), "{case:?}: nothing left to do: {again:?}");
        }

        assert!(
            fix.dir.join("music/new").symlink_metadata().is_err(),
            "{case:?}: new/ removed"
        );
        assert!(fix.dir.join("music/kept").is_dir(), "{case:?}: kept/ stays");
        assert_sources_home(&fix);
        if let FolderUnwind::ByThePublish = case {
            assert!(hidden_leftovers(&fix.dir).is_empty(), "{case:?}");
        }
    }
}

/// A placed row whose copy an unwind took off, while its staged temp is
/// still there, was half unwound. Recovery finishes the unwind and never
/// commits a catalog row for a file that is not in place.
#[test]
fn a_half_unwound_placed_row_unwinds() {
    let fix = fixture("half-unwound");
    let (bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(err, PublishError::InjectedCrash(_)), "got {err:?}");
    drop(publisher);
    let journals = JournalStore::new(&open_db(&fix))
        .bundle("bundle-1")
        .unwrap();
    let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    std::fs::copy(&dest, &journals[0].staged).unwrap();
    std::fs::remove_file(&dest).unwrap();

    let db = restart(&fix);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    assert_eq!(read_revision(&open_db(&fix)).unwrap(), start_revision());
    assert_eq!(
        track_row(&open_db(&fix), "track-a").0,
        "staging/a.flac",
        "the catalog still names the file where it is"
    );
}

/// A moved file's source is deleted only once it is read: an edit made
/// while the move ran, which kept the file's size and put its modified
/// time back (a tagger set to keep timestamps), is kept, not deleted.
#[test]
fn an_edit_that_kept_size_and_time_is_never_deleted() {
    let fix = fixture("kept-edit");
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    bundle.items.truncate(1);
    bundle.items[0].managed_updates = TagUpdates::new();
    let (sealed, live) = seal(&bundle);
    let source = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let original = std::fs::read(&source).unwrap();
    let mut edited = original.clone();
    let last = edited.len() - 1;
    edited[last] ^= 0xff;
    let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    let mut publisher = open_publisher(&fix);
    let (path, bytes) = (source.clone(), edited.clone());
    publisher.set_before_place(Some(Box::new(move |_| {
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, &bytes).unwrap();
        file.set_modified(modified).unwrap();
    })));
    publisher.publish(&sealed, &live, &docs).unwrap();

    let dest = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), original);
    assert_eq!(std::fs::read(&source).unwrap(), edited, "the edit is kept");
}

/// The scan fence moves for every journal write a scan must not judge
/// past, and only for those: a write that names a track or removes files,
/// when it is written and when its state changes, and every such row of a
/// bundle marked handled, once. A plugin's added file and a write that
/// keeps its state move nothing.
#[test]
fn the_scan_fence_moves_for_the_writes_a_scan_must_not_judge() {
    let fix = fixture("scan-fence");
    let conn = open_db(&fix);
    let fence = || -> i64 {
        conn.query_row(
            "SELECT revision FROM library_scan_fences WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let stamp = |id: &str| -> Option<i64> {
        conn.query_row(
            "SELECT fence_revision FROM library_publish_journal WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let write = |id: &str, bundle: &str, kind: &str, track: Option<&str>| {
        conn.execute(
            "INSERT INTO library_publish_journal (id, bundle_id, kind, dest_root, dest_rel, \
             staged, staged_sha256, track_id, state) \
             VALUES (?1, ?2, ?3, 'music', ?1, 'staged', 'sha', ?4, 'prepared')",
            rusqlite::params![id, bundle, kind, track],
        )
        .unwrap();
    };
    let start = fence();

    write("audio", "b1", "audio", Some("track-a"));
    assert_eq!((fence(), stamp("audio")), (start + 1, Some(start + 1)));
    write("removal", "b1", "remove", None);
    assert_eq!((fence(), stamp("removal")), (start + 2, Some(start + 2)));
    write("added", "b2", "add", None);
    assert_eq!(
        (fence(), stamp("added")),
        (start + 2, None),
        "an add moves nothing"
    );

    conn.execute(
        "UPDATE library_publish_journal SET state = 'prepared', seq = 1 WHERE id = 'audio'",
        [],
    )
    .unwrap();
    assert_eq!(fence(), start + 2, "a write that keeps its state");
    conn.execute(
        "UPDATE library_publish_journal SET state = 'staged' WHERE id = 'audio'",
        [],
    )
    .unwrap();
    assert_eq!((fence(), stamp("audio")), (start + 3, Some(start + 3)));

    let handle = |bundle: &str| {
        conn.execute(
            "INSERT OR IGNORE INTO library_publish_resolutions (bundle_id, verified_files, \
             resolved_at) VALUES (?1, 0, 1)",
            [bundle],
        )
        .unwrap();
    };
    handle("b2");
    assert_eq!(fence(), start + 3, "handling an add-only bundle");
    handle("b1");
    assert_eq!(fence(), start + 4, "handling moves the fence once");
    assert_eq!(
        (stamp("audio"), stamp("removal"), stamp("added")),
        (Some(start + 4), Some(start + 4), None)
    );
    handle("b1");
    assert_eq!(fence(), start + 4, "marking it handled again");
}

// --- Stored shapes across the typed seams. ---

/// Bundles and before-states stored before tag updates, formats and
/// management states were typed. The publisher wrote them at 1e0545d1,
/// from the library journeys, except `before_v2.json`, built by hand in
/// the version 2 shape.
fn stored(name: &str) -> String {
    let path = fixtures_dir().join("publish").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// Every stored bundle and before-state reads back as typed values and
/// writes out byte for byte as it was stored. Names, formats, output kinds
/// and picture records that do not read are refused.
#[test]
fn stored_bundles_and_before_states_read_back_unchanged() {
    for name in [
        "bundle_management.json",
        "bundle_undo.json",
        "bundle_spellings.json",
        "bundle_import.json",
    ] {
        let text = stored(name);
        let bundle: PlanBundle =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(serde_json::to_string(&bundle).unwrap(), text, "{name}");
    }
    for name in [
        "before_v6.json",
        "before_v6_spellings.json",
        "before_v2.json",
    ] {
        let text = stored(name);
        let before =
            BeforeState::from_bytes(text.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(before.to_bytes().unwrap(), text.as_bytes(), "{name}");
    }

    let management: PlanBundle = serde_json::from_str(&stored("bundle_management.json")).unwrap();
    let item = &management.items[0];
    assert_eq!(
        (item.kind, item.format),
        (PlanKind::Move, AudioFormat::Flac)
    );
    assert_eq!(
        item.managed_updates
            .get(&TagTarget::Native("vorbis:MOOD".to_owned())),
        Some(&Vec::new()),
        "a scrubbed native item"
    );
    let pictures = item.managed_updates.pictures().expect("a pictures update");
    assert_eq!(
        (pictures[0].kind, pictures[0].mime.as_str()),
        (3, "image/jpeg")
    );
    let kinds: Vec<OutputKind> = item.outputs.iter().map(|output| output.kind).collect();
    assert_eq!(kinds, [OutputKind::Lyrics, OutputKind::Artwork]);

    let undo: PlanBundle = serde_json::from_str(&stored("bundle_undo.json")).unwrap();
    let kinds: Vec<OutputKind> = undo.items[0]
        .removals
        .iter()
        .map(|output| output.kind)
        .collect();
    assert_eq!(kinds, [OutputKind::Lyrics, OutputKind::Artwork]);
    assert!(undo.items[0].managed_updates.pictures().is_some());

    let spellings: PlanBundle = serde_json::from_str(&stored("bundle_spellings.json")).unwrap();
    assert_eq!(
        spellings.items[0]
            .managed_updates
            .get(&TagTarget::Spelling(TagField::TrackTotal, "TRACKTOTAL")),
        Some(&vec!["09".to_owned()])
    );

    let import: PlanBundle = serde_json::from_str(&stored("bundle_import.json")).unwrap();
    assert!(import.items[0].adopt.is_some());

    let v2 = BeforeState::from_bytes(stored("before_v2.json").as_bytes()).unwrap();
    assert_eq!((v2.doc.version, v2.doc.pictures.is_none()), (2, true));
    assert_eq!(
        v2.doc
            .managed
            .get(&TagTarget::Spelling(TagField::TrackTotal, "TRACKTOTAL")),
        Some(&vec!["09".to_owned()])
    );

    let refused = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value =
            serde_json::from_str(&stored("bundle_management.json")).unwrap();
        edit(&mut value["items"][0]);
        serde_json::from_value::<PlanBundle>(value).is_err()
    };
    assert!(refused(&|item| item["format"] = "wma".into()));
    assert!(refused(&|item| item["outputs"][0]["kind"] = "video".into()));
    assert!(refused(
        &|item| item["managed_updates"]["not_a_field"] = serde_json::json!(["x"])
    ));
    assert!(refused(
        &|item| item["managed_updates"]["title:TITLE_NOT"] = serde_json::json!(["x"])
    ));
    assert!(refused(
        &|item| item["managed_updates"]["pictures"] = serde_json::json!(["3\timage/jpeg"])
    ));
}

/// The rows the publisher keeps for generated files equal the rule worked
/// out from the journal and the bundles. Returns how many there are.
fn outputs_follow_the_rule(conn: &Connection) -> usize {
    type Row = (
        String,
        String,
        i64,
        i64,
        String,
        String,
        String,
        String,
        i64,
        String,
    );
    let read = |sql: &str| -> Vec<Row> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let columns = "journal_id, bundle_id, item_index, output_index, track_id, dest_root, \
                   dest_rel, sha256, size, kind";
    let kept = read(&format!(
        "SELECT {columns} FROM library_publish_outputs ORDER BY journal_id"
    ));
    let rule = read(&format!(
        "SELECT {columns} FROM library_publish_outputs_rule ORDER BY journal_id"
    ));
    assert_eq!(kept, rule, "the kept outputs follow the rule");
    kept.len()
}

/// A real Undo of a move that generated an `.lrc` puts the file back and
/// takes the generated file away.
#[test]
fn undo_takes_away_the_lyrics_a_move_generated() {
    let fix = fixture("undo-lyrics");
    let lyrics = b"[00:01.00]generated".to_vec();
    let sha = undo_put(&fix, &lyrics);
    let fp = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    let mut item = plan_item(
        "track-b",
        "staging/b.flac",
        "organized/b.flac",
        fp,
        PlanKind::Move,
    );
    // No override row stands behind the track, so the undo pins none.
    item.override_revision = 0;
    item.outputs.push(publish::GeneratedOutput {
        dest_root: "music".to_string(),
        dest_rel: "organized/b.lrc".to_string(),
        sha256: sha,
        size: lyrics.len() as u64,
        kind: OutputKind::Lyrics,
        replaces: None,
        put_back: false,
    });
    let bundle = plan_bundle("bundle-move", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-b".to_string(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    open_publisher(&fix).publish(&sealed, &live, &docs).unwrap();
    let moved = fix.sandbox.resolve("music", "organized/b.flac").unwrap();
    let generated = fix.sandbox.resolve("music", "organized/b.lrc").unwrap();
    assert!(moved.is_file());
    assert_eq!(std::fs::read(&generated).unwrap(), lyrics);

    let db = restart(&fix);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (_platform, library) = fixture_library(&fix, &db).await;
        crate::common::library::services(&library)
            .management
            .undo_bundle("bundle-move", None)
            .expect("undo publishes");
    });
    assert!(
        fix.sandbox
            .resolve("music", "staging/b.flac")
            .unwrap()
            .is_file()
    );
    assert!(!moved.exists());
    assert!(
        !generated.exists(),
        "the generated lyrics went with the undo"
    );
    assert_eq!(track_row(&open_db(&fix), "track-b").0, "staging/b.flac");
}

/// A read-only (`0444` / `0400`) audio file can still be retagged cleanly:
/// staging keeps the temp writable until tag save + verification finish,
/// then restores the original permission bits before placement.
#[test]
fn readonly_0444_file_retags_and_preserves_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let fix = fixture("readonly-0444");
    write_fixture_source(&fix, "music", "staging/s.flac", "management_full.flac");
    let dest = fix.sandbox.resolve("music", "staging/s.flac").unwrap();
    let publisher = open_publisher(&fix);
    for bits in [0o444_u32, 0o400_u32] {
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(bits)).unwrap();
        let title = format!("Retagged readonly {bits:o}");
        let (bundle, docs) = retag_bundle(
            &fix,
            &format!("bundle-ro-{bits:o}"),
            "staging/s.flac",
            &title,
        );
        let (sealed, live) = seal(&bundle);
        publisher.publish(&sealed, &live, &docs).unwrap();

        let tag = tags::read::read_tag_only(track_file(&dest), tags::AudioFormat::Flac).unwrap();
        assert_eq!(tag.title, title);
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, bits, "mode must be preserved for {bits:o}");
    }
    // Restore writable permissions so temp dir cleanup succeeds everywhere.
    let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644));
}

/// When recovery retries post-commit cleanup and a bin failure leaves rows
/// in `CleanupPending`, recovery must NOT report `CleanupFinished`.
#[test]
fn recovery_preserves_cleanup_pending_on_bin_error() {
    use droppedneedle_library::publish::bin::{CONFIGURED_BIN_ID, fresh_entry};

    let fix = fixture("recovery-cleanup-pending");
    let bin = std::fs::canonicalize(&fix.dir)
        .unwrap()
        .join("missing-bin-dir");
    let opened_sandbox = Sandbox::new(vec![
        Root::library("music", fix.dir.join("music")),
        Root::library("incoming", fix.dir.join("incoming")),
        Root::bin(CONFIGURED_BIN_ID, bin.clone()),
    ])
    .unwrap();
    let publisher = Publisher::new(
        opened_sandbox.clone(),
        restart(&fix),
        FixedSpace(u64::MAX),
        jobs(&restart(&fix)),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
    );
    let (mut bundle, docs) = two_track_bundle(&fix, PlanKind::Move);
    let entry = fresh_entry(&bin, "a.flac", std::time::SystemTime::now()).unwrap();
    replace_into(&fix, &mut bundle, &entry);
    let (sealed, live) = seal(&bundle);
    let outcome = publisher.publish(&sealed, &live, &docs).unwrap();
    assert_eq!(outcome, PublishOutcome::CleanupPending);

    // Retry recovery while the recycle bin directory is still missing:
    // cleanup fails and rows remain CleanupPending, so reconcile must NOT
    // falsely claim CleanupFinished.
    let retry = reconcile(&restart(&fix), &opened_sandbox).unwrap();
    assert_eq!(retry.len(), 1, "{retry:?}");
    assert_eq!(
        retry[0].action,
        publish::RecoveryAction::CleanupPending,
        "recovery must report CleanupPending while rows remain CleanupPending"
    );
    let conn = open_db(&fix);
    assert!(
        JournalStore::new(&conn)
            .bundle(&bundle.id)
            .unwrap()
            .iter()
            .any(|row| row.state == JournalState::CleanupPending),
        "journal row must stay CleanupPending"
    );

    // Once the bin directory exists, the next recovery pass completes cleanup.
    std::fs::create_dir(&bin).unwrap();
    let finished = reconcile(&restart(&fix), &opened_sandbox).unwrap();
    assert_eq!(finished.len(), 1, "{finished:?}");
    assert_eq!(finished[0].action, publish::RecoveryAction::CleanupFinished);
}

#[test]
fn intra_album_two_track_swap_and_identical_bytes_swap() {
    // 1. Distinct-tag 2-track swap: staging/a.flac <-> staging/b.flac.
    let fix = fixture("swap-two-track");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    let mut item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp_a.clone(),
        PlanKind::Move,
    );
    let mut item_b = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/a.flac",
        fp_b.clone(),
        PlanKind::Move,
    );
    // Give each track distinct new titles so we can verify exact byte placement.
    item_a.managed_updates = TagUpdates::new();
    item_a.managed_updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Now At B".to_owned()],
    );
    item_b.managed_updates = TagUpdates::new();
    item_b.managed_updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Now At A".to_owned()],
    );
    let bundle = plan_bundle("bundle-swap", vec![item_a, item_b]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    docs.insert("track-b".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    let outcome = publisher.publish(&sealed, &live, &docs).unwrap();
    assert_eq!(outcome, PublishOutcome::Committed);
    let path_a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_b = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    assert_eq!(
        tags::read::read_tag_only(track_file(&path_a), AudioFormat::Flac)
            .unwrap()
            .title,
        "Now At A"
    );
    assert_eq!(
        tags::read::read_tag_only(track_file(&path_b), AudioFormat::Flac)
            .unwrap()
            .title,
        "Now At B"
    );
    let conn = open_db(&fix);
    assert_eq!(track_row(&conn, "track-a").0, "staging/b.flac");
    assert_eq!(track_row(&conn, "track-b").0, "staging/a.flac");
    // No leftover hidden files.
    let roots = [Root::library("music", fix.dir.join("music"))];
    let leftovers = publish::recovery::find_leftovers(
        &restart(&fix),
        &roots,
        &BTreeMap::new(),
        std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
        &|| false,
    )
    .unwrap()
    .unwrap();
    assert!(
        leftovers.iter().all(|r| r.count == 0),
        "leftovers: {leftovers:?}"
    );

    // 2. Identical-byte swap with NO tag changes: cleanup MUST NOT delete either live file.
    let fix2 = fixture("swap-identical-bytes");
    let fp1 = write_fixture_source(&fix2, "music", "staging/a.flac", "management_full.flac");
    let fp2 = write_fixture_source(&fix2, "music", "staging/b.flac", "management_full.flac");
    assert_eq!(fp1.sha256, fp2.sha256);
    let mut it1 = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp1,
        PlanKind::Move,
    );
    let mut it2 = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/a.flac",
        fp2,
        PlanKind::Move,
    );
    it1.managed_updates = TagUpdates::new();
    it2.managed_updates = TagUpdates::new();
    let bundle2 = plan_bundle("bundle-swap-same", vec![it1, it2]);
    let (sealed2, live2) = seal(&bundle2);
    let pub2 = open_publisher(&fix2);
    assert_eq!(
        pub2.publish(&sealed2, &live2, &docs).unwrap(),
        PublishOutcome::Committed
    );
    assert!(
        fix2.sandbox
            .resolve("music", "staging/a.flac")
            .unwrap()
            .exists(),
        "a.flac must survive identical-byte swap"
    );
    assert!(
        fix2.sandbox
            .resolve("music", "staging/b.flac")
            .unwrap()
            .exists(),
        "b.flac must survive identical-byte swap"
    );
    let conn2 = open_db(&fix2);
    assert_eq!(track_row(&conn2, "track-a").0, "staging/b.flac");
    assert_eq!(track_row(&conn2, "track-b").0, "staging/a.flac");
}

#[test]
fn intra_album_shift_chain_with_replace_and_duplicate_dest_still_blocked() {
    use droppedneedle_library::publish::bin::fresh_entry;

    let fix = fixture("shift-chain-replace");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    // External file sitting at staging/c.flac that track-b replaces.
    let fp_c = write_source(&fix, "music", "staging/c.flac", b"old-external-c");
    let bin_dir = fix.sandbox.bin_for("music").unwrap().dir.clone();
    std::fs::create_dir_all(&bin_dir).unwrap();
    let recycle_c = fresh_entry(&bin_dir, "c.flac", std::time::SystemTime::now()).unwrap();

    // Shift chain: a -> b, b -> c (replaces external c).
    let item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp_a.clone(),
        PlanKind::Move,
    );
    let mut item_b = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/c.flac",
        fp_b.clone(),
        PlanKind::Move,
    );
    item_b.replaces = Some(publish::Replacement {
        sha256: fp_c.sha256.clone(),
        track_id: None,
        recycle_to: recycle_c.to_string_lossy().into_owned(),
    });
    let bundle = plan_bundle("bundle-shift", vec![item_a, item_b]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    docs.insert("track-b".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    assert_eq!(
        publisher.publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );
    assert!(
        !fix.sandbox
            .resolve("music", "staging/a.flac")
            .unwrap()
            .exists()
    );
    assert!(
        fix.sandbox
            .resolve("music", "staging/b.flac")
            .unwrap()
            .exists()
    );
    assert!(
        fix.sandbox
            .resolve("music", "staging/c.flac")
            .unwrap()
            .exists()
    );
    assert_eq!(std::fs::read(&recycle_c).unwrap(), b"old-external-c");
    let conn = open_db(&fix);
    assert_eq!(track_row(&conn, "track-a").0, "staging/b.flac");
    assert_eq!(track_row(&conn, "track-b").0, "staging/c.flac");

    // Duplicate destination regression: two items both targeting staging/b.flac MUST still fail.
    let fix_dup = fixture("dup-dest-regression");
    let fp1 = write_fixture_source(&fix_dup, "music", "staging/a.flac", "management_full.flac");
    let fp2 = write_fixture_source(&fix_dup, "music", "staging/b.flac", "management_full.flac");
    let dup_bundle = plan_bundle(
        "bundle-dup",
        vec![
            plan_item(
                "track-a",
                "staging/a.flac",
                "staging/b.flac",
                fp1,
                PlanKind::Move,
            ),
            plan_item(
                "track-b",
                "staging/b.flac",
                "staging/b.flac",
                fp2,
                PlanKind::Move,
            ),
        ],
    );
    assert!(matches!(
        CollisionGate::check_bundle(&fix_dup.sandbox, &dup_bundle),
        Err(PublishError::Collision(_))
    ));
}

#[test]
fn swap_crash_point_matrix_recovers_and_unwinds_cleanly() {
    let crash_points = [
        CrashPoint::AfterStage,
        CrashPoint::AfterSwapBackupJournaled,
        CrashPoint::AfterFirstSwapSetAside,
        CrashPoint::AfterAllSwapSetAsides,
        CrashPoint::AfterFirstRename,
        CrashPoint::BeforeCatalogCommit,
        CrashPoint::AfterCatalogCommit,
        CrashPoint::DuringCleanup,
    ];
    for point in crash_points {
        let fix = fixture(&format!("swap-crash-{}", point.as_str()));
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
        let mut item_a = plan_item(
            "track-a",
            "staging/a.flac",
            "staging/b.flac",
            fp_a,
            PlanKind::Move,
        );
        let mut item_b = plan_item(
            "track-b",
            "staging/b.flac",
            "staging/a.flac",
            fp_b,
            PlanKind::Move,
        );
        item_a.managed_updates = TagUpdates::new();
        item_a
            .managed_updates
            .insert(TagTarget::Field(TagField::Title), vec!["Swap B".to_owned()]);
        item_b.managed_updates = TagUpdates::new();
        item_b
            .managed_updates
            .insert(TagTarget::Field(TagField::Title), vec!["Swap A".to_owned()]);
        let bundle = PlanBundle {
            id: format!("bundle-swap-{}", point.as_str()),
            items: vec![item_a, item_b],
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        let mut docs = BTreeMap::new();
        docs.insert("track-a".to_owned(), TagDocument::empty());
        docs.insert("track-b".to_owned(), TagDocument::empty());
        let (sealed, live) = seal(&bundle);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(point));
        let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
        assert!(
            matches!(err, PublishError::InjectedCrash(p) if p == point),
            "{point}: {err:?}"
        );
        drop(publisher);

        let db = restart(&fix);
        let results = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(results.len(), 1, "{point}: {results:?}");
        assert!(
            matches!(
                results[0].action,
                publish::RecoveryAction::ResumedCommitted
                    | publish::RecoveryAction::CleanupFinished
            ),
            "{point}: unexpected recovery action {:?}",
            results[0].action
        );
        let path_a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let path_b = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
        assert_eq!(
            tags::read::read_tag_only(track_file(&path_a), AudioFormat::Flac)
                .unwrap()
                .title,
            "Swap A",
            "{point}"
        );
        assert_eq!(
            tags::read::read_tag_only(track_file(&path_b), AudioFormat::Flac)
                .unwrap()
                .title,
            "Swap B",
            "{point}"
        );
        let conn = open_db(&fix);
        assert_eq!(track_row(&conn, "track-a").0, "staging/b.flac", "{point}");
        assert_eq!(track_row(&conn, "track-b").0, "staging/a.flac", "{point}");
        let roots = [Root::library("music", fix.dir.join("music"))];
        let leftovers = publish::recovery::find_leftovers(
            &db,
            &roots,
            &BTreeMap::new(),
            std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
            &|| false,
        )
        .unwrap()
        .unwrap();
        assert!(
            leftovers.iter().all(|r| r.count == 0),
            "{point}: leftovers {leftovers:?}"
        );
    }

    // 2-pass unwind + AfterFirstUnwind on a failed catalog commit of a
    // distinct-byte swap: both original files must be restored intact with
    // zero leftovers.
    let fix = fixture("swap-crash-after-first-unwind");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    let path_b = fix.sandbox.resolve("music", "staging/b.flac").unwrap();
    droppedneedle_library::test_support::save_tags(
        &path_b,
        &[tags::save::TagEdit::verbatim(
            TagField::Title,
            vec!["Distinct Swap Track B".to_owned()],
        )],
    )
    .expect("make staging/b.flac byte-distinct from staging/a.flac");
    let hashed_b = publish::paths::hash_regular_file(&path_b).unwrap();
    let fp_b = FileFingerprint {
        size: hashed_b.size,
        sha256: hashed_b.sha256,
        stat: None,
    };
    let orig_a = std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap();
    let orig_b = std::fs::read(&path_b).unwrap();
    assert_ne!(orig_a, orig_b, "swap sources must have distinct bytes");
    let item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp_a,
        PlanKind::Move,
    );
    let item_b = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/a.flac",
        fp_b,
        PlanKind::Move,
    );
    let bundle = plan_bundle("bundle-swap-unwind", vec![item_a, item_b]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    docs.insert("track-b".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix);
    let db_path = fix.db_path.clone();
    let target_a = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    publisher.set_before_place(Some(Box::new(move |dest| {
        if dest == target_a {
            let conn = droppedneedle_kernel::db::open_connection(&db_path).unwrap();
            conn.execute(
                "UPDATE local_tracks SET stat_revision = '9:9' WHERE id = 'track-b'",
                [],
            )
            .unwrap();
        }
    })));
    publisher.set_crash_point(Some(CrashPoint::AfterFirstUnwind));
    let err = publisher.publish(&sealed, &live, &docs).unwrap_err();
    assert!(matches!(
        err,
        PublishError::InjectedCrash(CrashPoint::AfterFirstUnwind)
    ));
    drop(publisher);

    let db = restart(&fix);
    let results = reconcile(&db, &fix.sandbox).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].action, publish::RecoveryAction::Compensated);
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/a.flac").unwrap()).unwrap(),
        orig_a
    );
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/b.flac").unwrap()).unwrap(),
        orig_b
    );
    let roots = [Root::library("music", fix.dir.join("music"))];
    let leftovers = publish::recovery::find_leftovers(
        &db,
        &roots,
        &BTreeMap::new(),
        std::time::SystemTime::now() + std::time::Duration::from_secs(7200),
        &|| false,
    )
    .unwrap()
    .unwrap();
    assert!(
        leftovers.iter().all(|r| r.count == 0),
        "leftovers: {leftovers:?}"
    );

    // Distinct-byte pre-transition crash: Row A is still `Published` with its
    // `source_backup` already restored to `a.flac` and gone, while Row B is
    // `Published` with `sb_b` still on disk (no recorded operation so recovery
    // unwinds). Must compensate cleanly instead of stranding `b.flac`.
    use droppedneedle_library::publish::journal::{FileJournal, JournalKind, JournalWriter};
    let fix_pre = fixture("swap-distinct-pre-transition-crash");
    let fp_pa = write_fixture_source(&fix_pre, "music", "staging/a.flac", "management_full.flac");
    write_fixture_source(&fix_pre, "music", "staging/b.flac", "management_full.flac");
    let path_pa = fix_pre.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_pb = fix_pre.sandbox.resolve("music", "staging/b.flac").unwrap();
    droppedneedle_library::test_support::save_tags(
        &path_pb,
        &[tags::save::TagEdit::verbatim(
            TagField::Title,
            vec!["Distinct Pre-Transition B".to_owned()],
        )],
    )
    .unwrap();
    let hashed_pb = publish::paths::hash_regular_file(&path_pb).unwrap();
    let fp_pb = FileFingerprint {
        size: hashed_pb.size,
        sha256: hashed_pb.sha256,
        stat: None,
    };
    let orig_pa = std::fs::read(&path_pa).unwrap();
    let orig_pb = std::fs::read(&path_pb).unwrap();
    assert_ne!(orig_pa, orig_pb);
    let staged_pa = fix_pre
        .sandbox
        .temp_path_for(&path_pb, "bundle-pre-000-audio")
        .unwrap();
    let staged_pb = fix_pre
        .sandbox
        .temp_path_for(&path_pa, "bundle-pre-001-audio")
        .unwrap();
    let sb_pa = fix_pre
        .sandbox
        .backup_path_for(&path_pa, "bundle-pre-000-audio-src")
        .unwrap();
    let sb_pb = fix_pre
        .sandbox
        .backup_path_for(&path_pb, "bundle-pre-001-audio-src")
        .unwrap();
    std::fs::rename(&path_pb, &sb_pb).unwrap();
    let db_pre = restart(&fix_pre);
    db_pre
        .write_durable(
            DurableLane::Foreground,
            "test.seed_distinct_pre_transition",
            |tx| -> Result<(), PublishError> {
                let writer = JournalWriter::new(tx);
                for (id, src, dst, staged, sb, track_id, fp) in [
                    (
                        "bundle-pre-000-audio",
                        "staging/a.flac",
                        "staging/b.flac",
                        &staged_pa,
                        &sb_pa,
                        "track-a",
                        &fp_pa,
                    ),
                    (
                        "bundle-pre-001-audio",
                        "staging/b.flac",
                        "staging/a.flac",
                        &staged_pb,
                        &sb_pb,
                        "track-b",
                        &fp_pb,
                    ),
                ] {
                    writer.insert(&FileJournal {
                        id: id.to_owned(),
                        bundle_id: "bundle-pre".to_owned(),
                        kind: JournalKind::Audio,
                        source: Some(("music".to_owned(), src.to_owned())),
                        dest_root: "music".to_owned(),
                        dest_rel: dst.to_owned(),
                        staged: staged.to_string_lossy().into_owned(),
                        backup: None,
                        source_backup: None,
                        source_sha256: Some(fp.sha256.clone()),
                        staged_sha256: fp.sha256.clone(),
                        track_id: Some(track_id.to_owned()),
                        commit_as: Some(publish::journal::MgmtState::Managed),
                        state: JournalState::Prepared,
                        seq: 0,
                        replaces: None,
                    })?;
                    writer.advance(id, JournalState::Prepared, JournalState::Staged)?;
                    writer.set_source_backup(id, &sb.to_string_lossy())?;
                    writer.advance(id, JournalState::Staged, JournalState::Published)?;
                }
                Ok(())
            },
        )
        .unwrap();
    let res_pre = reconcile(&db_pre, &fix_pre.sandbox).unwrap();
    assert_eq!(res_pre.len(), 1);
    assert_eq!(
        res_pre[0].action,
        publish::RecoveryAction::Compensated,
        "distinct-byte pre-transition crash must compensate cleanly: {res_pre:?}"
    );
    assert_eq!(std::fs::read(&path_pa).unwrap(), orig_pa);
    assert_eq!(std::fs::read(&path_pb).unwrap(), orig_pb);
}

#[test]
fn case_only_sidecar_and_ancestor_fold_sibling_checks() {
    // 1. Sidecar case-only rename (`Cover.jpg -> cover.jpg`) succeeds.
    let fix = fixture("sidecar-case-rename");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let fp_cover = write_source(&fix, "music", "staging/Cover.jpg", b"cover-bytes");
    let mut item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp_a,
        PlanKind::SamePath,
    );
    item_a.sidecars.push(sidecar_plan(
        "staging/Cover.jpg",
        "staging/cover.jpg",
        fp_cover,
    ));
    let bundle = plan_bundle("bundle-sidecar-case", vec![item_a]);
    CollisionGate::check_bundle(&fix.sandbox, &bundle).unwrap();
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    assert_eq!(
        publisher.publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );
    assert!(
        fix.sandbox
            .resolve("music", "staging/cover.jpg")
            .unwrap()
            .exists()
    );

    // 2. Linux ancestor fold-sibling: allowed when `artist/` is completely
    //    emptied by the bundle; refused when `artist/other/01.flac` stays behind.
    let fix2 = fixture("ancestor-fold-sibling");
    let fp_only = write_fixture_source(
        &fix2,
        "music",
        "artist/album/01.flac",
        "management_full.flac",
    );
    let move_bundle = plan_bundle(
        "bundle-anc",
        vec![plan_item(
            "track-a",
            "artist/album/01.flac",
            "Artist/album/01.flac",
            fp_only,
            PlanKind::Move,
        )],
    );
    CollisionGate::check_bundle(&fix2.sandbox, &move_bundle)
        .expect("ancestor fold-sibling allowed when old ancestor is completely emptied");
    // Now add an unrelated staying file under `artist/other/02.flac` -> MUST refuse!
    write_source(&fix2, "music", "artist/other/02.flac", b"staying");
    match CollisionGate::check_bundle(&fix2.sandbox, &move_bundle) {
        Err(PublishError::Collision(detail)) => assert_eq!(
            detail.folder_case.as_deref(),
            Some(&publish::FolderCase {
                wanted: "Artist".to_owned(),
                existing: "artist".to_owned(),
            })
        ),
        _ => {
            panic!("ancestor fold-sibling must refuse when unrelated files stay under old ancestor")
        }
    }

    // 3. Folded ancestor sibling must ALSO refuse when the incoming track comes
    //    from an unrelated folder (`beta/01.flac -> Artist/album/01.flac` while
    //    `artist/other/02.flac` is still on disk).
    let fp_beta = write_fixture_source(&fix2, "music", "beta/01.flac", "management_full.flac");
    let cross_folder_bundle = plan_bundle(
        "bundle-anc-cross",
        vec![plan_item(
            "track-b",
            "beta/01.flac",
            "Artist/album/01.flac",
            fp_beta,
            PlanKind::Move,
        )],
    );
    assert!(
        matches!(
            CollisionGate::check_bundle(&fix2.sandbox, &cross_folder_bundle),
            Err(PublishError::Collision(_))
        ),
        "ancestor fold-sibling must refuse regardless of where the moving file originated"
    );

    // 4. Case-sensitive FS distinct-case file collision: when both `01.lrc` and
    //    an unrelated `01.LRC` exist on disk, moving `01.lrc -> 01.LRC` must
    //    refuse instead of masking `01.LRC` behind `01.lrc`'s folded freed key.
    let fix3 = fixture("sidecar-distinct-case-collision");
    let fp_x = write_fixture_source(&fix3, "music", "staging/a.flac", "management_full.flac");
    let fp_lrc_lower = write_source(&fix3, "music", "staging/01.lrc", b"lower-lrc");
    let fp_lrc_upper = write_source(&fix3, "music", "staging/01.LRC", b"upper-lrc");
    if !publish::paths::same_file(
        &fix3.sandbox.resolve("music", "staging/01.lrc").unwrap(),
        &fix3.sandbox.resolve("music", "staging/01.LRC").unwrap(),
    ) {
        let _ = fp_lrc_upper;
        let mut item_x = plan_item(
            "track-a",
            "staging/a.flac",
            "staging/a.flac",
            fp_x,
            PlanKind::SamePath,
        );
        item_x.sidecars.push(sidecar_plan(
            "staging/01.lrc",
            "staging/01.LRC",
            fp_lrc_lower,
        ));
        let clash_bundle = plan_bundle("bundle-distinct-case", vec![item_x]);
        assert!(
            matches!(
                CollisionGate::check_bundle(&fix3.sandbox, &clash_bundle),
                Err(PublishError::Collision(_))
            ),
            "distinct-case occupant on case-sensitive FS must not be masked by folded freed key"
        );
    }
}

#[test]
fn two_hop_dir_rename_crash_and_unwind() {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_library::publish::journal::{FileJournal, JournalKind, JournalWriter};

    // 1. Single-level `artist/01.flac -> Artist/01.flac` with real Audio row
    //    (`Published`) and DirRename parked at Hop 1 (`Staged`): recovery must
    //    resume forward and commit `Artist/01.flac` instead of unwinding.
    let fix = fixture("dir-rename-resume-single");
    let fp1 = write_fixture_source(&fix, "music", "artist/01.flac", "management_full.flac");
    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'artist/01.flac', file_path = ?1 WHERE id = 'track-a'",
            [fix.dir.join("music/artist/01.flac").to_string_lossy().as_ref()],
        )
        .unwrap();
    let old_dir = fix.dir.join("music/artist");
    let new_dir = fix.dir.join("music/Artist");
    let temp_dir = fix
        .sandbox
        .dir_case_temp_path_for(&old_dir, "bundle-dir1-dir-000")
        .unwrap();
    let item1 = plan_item(
        "track-a",
        "artist/01.flac",
        "Artist/01.flac",
        fp1.clone(),
        PlanKind::Move,
    );
    let bundle1 = plan_bundle("bundle-dir1", vec![item1]);
    let (sealed1, _) = seal(&bundle1);
    std::fs::rename(&old_dir, &temp_dir).unwrap();
    let db1 = restart(&fix);
    let bundle1_json = serde_json::to_string(&sealed1.bundle).unwrap();
    db1.write_durable(
        DurableLane::Foreground,
        "test.seed_dir_rename_single",
        |tx| -> Result<(), PublishError> {
            tx.execute(
                "INSERT INTO library_publish_operations (bundle_id, bundle_json, applied_by_user_id, created_at) VALUES (?1, ?2, NULL, ?3)",
                rusqlite::params![sealed1.bundle.id, bundle1_json, DAY_50_MS],
            )?;
            let audio_id = format!("{}-000-audio", sealed1.bundle.id);
            let audio_tmp = fix
                .sandbox
                .temp_path_for(&new_dir.join("01.flac"), &audio_id)?;
            let writer = JournalWriter::new(tx);
            writer.insert(&FileJournal {
                id: audio_id.clone(),
                bundle_id: sealed1.bundle.id.clone(),
                kind: JournalKind::Audio,
                source: Some(("music".to_owned(), "artist/01.flac".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist/01.flac".to_owned(),
                staged: audio_tmp.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(fp1.sha256.clone()),
                staged_sha256: fp1.sha256.clone(),
                track_id: Some("track-a".to_owned()),
                commit_as: Some(publish::journal::MgmtState::Managed),
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(&audio_id, JournalState::Prepared, JournalState::Staged)?;
            writer.advance(&audio_id, JournalState::Staged, JournalState::Published)?;
            writer.insert(&FileJournal {
                id: "bundle-dir1-dir-000".to_owned(),
                bundle_id: sealed1.bundle.id.clone(),
                kind: JournalKind::DirRename,
                source: Some(("music".to_owned(), "artist".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist".to_owned(),
                staged: temp_dir.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-dir1-dir-000",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            Ok(())
        },
    )
    .unwrap();
    let results1 = reconcile(&db1, &fix.sandbox).unwrap();
    assert_eq!(results1.len(), 1);
    assert_eq!(
        results1[0].action,
        publish::RecoveryAction::ResumedCommitted,
        "single-level parked DirRename with real audio track must resume forward: {results1:?}"
    );
    assert!(!temp_dir.exists());
    assert!(new_dir.join("01.flac").exists());

    // 2. Two-level `artist/album/01.flac -> Artist/Album/01.flac`:
    //    `dir-000` (`artist/album -> artist/Album`) is already `Published`,
    //    `dir-001` (`artist -> Artist`) crashed at Hop 1 (parked at `.dircase`).
    //    Recovery must resume forward cleanly instead of returning NeedsAttention.
    let fix2 = fixture("dir-rename-resume-two-level");
    let fp2 = write_fixture_source(
        &fix2,
        "music",
        "artist/album/01.flac",
        "management_full.flac",
    );
    open_db(&fix2)
        .execute(
            "UPDATE local_tracks SET relative_path = 'artist/album/01.flac', file_path = ?1 WHERE id = 'track-a'",
            [fix2
                .dir
                .join("music/artist/album/01.flac")
                .to_string_lossy()
                .as_ref()],
        )
        .unwrap();
    let artist_old = fix2.dir.join("music/artist");
    let artist_new = fix2.dir.join("music/Artist");
    let album_old = artist_old.join("album");
    let album_new = artist_old.join("Album");
    let temp_album = fix2
        .sandbox
        .dir_case_temp_path_for(&album_old, "bundle-dir2-dir-000")
        .unwrap();
    let temp_artist = fix2
        .sandbox
        .dir_case_temp_path_for(&artist_old, "bundle-dir2-dir-001")
        .unwrap();
    let item2 = plan_item(
        "track-a",
        "artist/album/01.flac",
        "Artist/Album/01.flac",
        fp2.clone(),
        PlanKind::Move,
    );
    let bundle2 = plan_bundle("bundle-dir2", vec![item2]);
    let (sealed2, _) = seal(&bundle2);
    // Simulate: `dir-000` finished (`artist/album -> artist/Album`), then `dir-001`
    // executed Hop 1 (`artist -> .dircase-dir-001`) and crashed.
    std::fs::rename(&album_old, &album_new).unwrap();
    std::fs::rename(&artist_old, &temp_artist).unwrap();
    let db2 = restart(&fix2);
    let bundle2_json = serde_json::to_string(&sealed2.bundle).unwrap();
    db2.write_durable(
        DurableLane::Foreground,
        "test.seed_dir_rename_two_level",
        |tx| -> Result<(), PublishError> {
            tx.execute(
                "INSERT INTO library_publish_operations (bundle_id, bundle_json, applied_by_user_id, created_at) VALUES (?1, ?2, NULL, ?3)",
                rusqlite::params![sealed2.bundle.id, bundle2_json, DAY_50_MS],
            )?;
            let audio_id = format!("{}-000-audio", sealed2.bundle.id);
            let audio_tmp = fix2
                .sandbox
                .temp_path_for(&artist_new.join("Album/01.flac"), &audio_id)?;
            let writer = JournalWriter::new(tx);
            writer.insert(&FileJournal {
                id: audio_id.clone(),
                bundle_id: sealed2.bundle.id.clone(),
                kind: JournalKind::Audio,
                source: Some(("music".to_owned(), "artist/album/01.flac".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist/Album/01.flac".to_owned(),
                staged: audio_tmp.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(fp2.sha256.clone()),
                staged_sha256: fp2.sha256.clone(),
                track_id: Some("track-a".to_owned()),
                commit_as: Some(publish::journal::MgmtState::Managed),
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(&audio_id, JournalState::Prepared, JournalState::Staged)?;
            writer.advance(&audio_id, JournalState::Staged, JournalState::Published)?;
            writer.insert(&FileJournal {
                id: "bundle-dir2-dir-000".to_owned(),
                bundle_id: sealed2.bundle.id.clone(),
                kind: JournalKind::DirRename,
                source: Some(("music".to_owned(), "artist/album".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "artist/Album".to_owned(),
                staged: temp_album.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-dir2-dir-000",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            writer.advance(
                "bundle-dir2-dir-000",
                JournalState::Staged,
                JournalState::Published,
            )?;
            writer.insert(&FileJournal {
                id: "bundle-dir2-dir-001".to_owned(),
                bundle_id: sealed2.bundle.id.clone(),
                kind: JournalKind::DirRename,
                source: Some(("music".to_owned(), "artist".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist".to_owned(),
                staged: temp_artist.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-dir2-dir-001",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            Ok(())
        },
    )
    .unwrap();
    let results2 = reconcile(&db2, &fix2.sandbox).unwrap();
    assert_eq!(results2.len(), 1);
    assert_eq!(
        results2[0].action,
        publish::RecoveryAction::ResumedCommitted,
        "two-level parked DirRename must resume forward cleanly: {results2:?}"
    );
    assert!(!temp_artist.exists());
    assert!(artist_new.join("Album/01.flac").exists());

    // 3. Two-level unwind: same parked state without recorded operation (forces
    //    unwind). Must unwind shallowest-first back to `artist/album/01.flac`
    //    with no `.dircase` leftovers.
    let fix3 = fixture("dir-rename-unwind-two-level");
    let fp3 = write_fixture_source(
        &fix3,
        "music",
        "artist/album/01.flac",
        "management_full.flac",
    );
    let artist_old3 = fix3.dir.join("music/artist");
    let album_old3 = artist_old3.join("album");
    let album_new3 = artist_old3.join("Album");
    let temp_album3 = fix3
        .sandbox
        .dir_case_temp_path_for(&album_old3, "bundle-dir3-dir-000")
        .unwrap();
    let temp_artist3 = fix3
        .sandbox
        .dir_case_temp_path_for(&artist_old3, "bundle-dir3-dir-001")
        .unwrap();
    std::fs::rename(&album_old3, &album_new3).unwrap();
    std::fs::rename(&artist_old3, &temp_artist3).unwrap();
    let db3 = restart(&fix3);
    db3.write_durable(
        DurableLane::Foreground,
        "test.seed_dir_rename_unwind_two_level",
        |tx| -> Result<(), PublishError> {
            let audio_id = "bundle-dir3-000-audio".to_owned();
            let audio_tmp = fix3
                .sandbox
                .temp_path_for(&fix3.dir.join("music/Artist/Album/01.flac"), &audio_id)?;
            let writer = JournalWriter::new(tx);
            writer.insert(&FileJournal {
                id: audio_id.clone(),
                bundle_id: "bundle-dir3".to_owned(),
                kind: JournalKind::Audio,
                source: Some(("music".to_owned(), "artist/album/01.flac".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist/Album/01.flac".to_owned(),
                staged: audio_tmp.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(fp3.sha256.clone()),
                staged_sha256: fp3.sha256.clone(),
                track_id: Some("track-a".to_owned()),
                commit_as: Some(publish::journal::MgmtState::Managed),
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(&audio_id, JournalState::Prepared, JournalState::Staged)?;
            writer.advance(&audio_id, JournalState::Staged, JournalState::Published)?;
            writer.insert(&FileJournal {
                id: "bundle-dir3-dir-000".to_owned(),
                bundle_id: "bundle-dir3".to_owned(),
                kind: JournalKind::DirRename,
                source: Some(("music".to_owned(), "artist/album".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "artist/Album".to_owned(),
                staged: temp_album3.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-dir3-dir-000",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            writer.advance(
                "bundle-dir3-dir-000",
                JournalState::Staged,
                JournalState::Published,
            )?;
            writer.insert(&FileJournal {
                id: "bundle-dir3-dir-001".to_owned(),
                bundle_id: "bundle-dir3".to_owned(),
                kind: JournalKind::DirRename,
                source: Some(("music".to_owned(), "artist".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "Artist".to_owned(),
                staged: temp_artist3.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-dir3-dir-001",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            Ok(())
        },
    )
    .unwrap();
    let results3 = reconcile(&db3, &fix3.sandbox).unwrap();
    assert_eq!(results3.len(), 1);
    assert_eq!(
        results3[0].action,
        publish::RecoveryAction::Compensated,
        "two-level parked DirRename unwind must compensate cleanly: {results3:?}"
    );
    assert!(!temp_artist3.exists());
    assert!(artist_old3.join("album/01.flac").exists());
}

#[test]
fn identical_byte_swap_unwind_preserves_files_on_phase1_refusal_and_after_first_unwind() {
    use droppedneedle_kernel::db::DurableLane;
    use droppedneedle_library::publish::journal::{FileJournal, JournalKind, JournalWriter};

    // Mode A: identical-byte swap `a.flac <-> b.flac` where Phase 1 set aside
    // `a.flac -> sb_a` while `b.flac` stayed untouched (no `source_backup`),
    // both staged temps still exist, and unwind runs. Neither file may be lost.
    let fix_a = fixture("swap-identical-phase1-unwind");
    let fp_a = write_fixture_source(&fix_a, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(&fix_a, "music", "staging/b.flac", "management_full.flac");
    assert_eq!(fp_a.sha256, fp_b.sha256);
    let path_a = fix_a.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_b = fix_a.sandbox.resolve("music", "staging/b.flac").unwrap();
    let staged_a = fix_a
        .sandbox
        .temp_path_for(&path_b, "bundle-id-a-000")
        .unwrap();
    let staged_b = fix_a
        .sandbox
        .temp_path_for(&path_a, "bundle-id-a-001")
        .unwrap();
    std::fs::copy(&path_a, &staged_a).unwrap();
    std::fs::copy(&path_b, &staged_b).unwrap();
    let sb_a = fix_a
        .sandbox
        .backup_path_for(&path_a, "bundle-id-a-000-src")
        .unwrap();
    std::fs::rename(&path_a, &sb_a).unwrap();
    let db_a = restart(&fix_a);
    db_a.write_durable(
        DurableLane::Foreground,
        "test.seed_identical_phase1",
        |tx| -> Result<(), PublishError> {
            let writer = JournalWriter::new(tx);
            writer.insert(&FileJournal {
                id: "bundle-id-a-000".to_owned(),
                bundle_id: "bundle-id-a".to_owned(),
                kind: JournalKind::Audio,
                source: Some(("music".to_owned(), "staging/a.flac".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "staging/b.flac".to_owned(),
                staged: staged_a.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(fp_a.sha256.clone()),
                staged_sha256: fp_a.sha256.clone(),
                track_id: Some("track-a".to_owned()),
                commit_as: Some(publish::journal::MgmtState::Managed),
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-id-a-000",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            writer.set_source_backup("bundle-id-a-000", &sb_a.to_string_lossy())?;
            writer.insert(&FileJournal {
                id: "bundle-id-a-001".to_owned(),
                bundle_id: "bundle-id-a".to_owned(),
                kind: JournalKind::Audio,
                source: Some(("music".to_owned(), "staging/b.flac".to_owned())),
                dest_root: "music".to_owned(),
                dest_rel: "staging/a.flac".to_owned(),
                staged: staged_b.to_string_lossy().into_owned(),
                backup: None,
                source_backup: None,
                source_sha256: Some(fp_b.sha256.clone()),
                staged_sha256: fp_b.sha256.clone(),
                track_id: Some("track-b".to_owned()),
                commit_as: Some(publish::journal::MgmtState::Managed),
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            })?;
            writer.advance(
                "bundle-id-a-001",
                JournalState::Prepared,
                JournalState::Staged,
            )?;
            Ok(())
        },
    )
    .unwrap();
    let res_a = reconcile(&db_a, &fix_a.sandbox).unwrap();
    assert_eq!(res_a.len(), 1);
    assert_eq!(res_a[0].action, publish::RecoveryAction::Compensated);
    assert!(
        path_a.exists(),
        "a.flac must be restored from source_backup"
    );
    assert!(path_b.exists(), "untouched b.flac must NEVER be deleted");
    assert_eq!(
        publish::paths::hash_regular_file(&path_a).unwrap().sha256,
        fp_a.sha256
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_b).unwrap().sha256,
        fp_b.sha256
    );

    // Mode B: identical-byte swap `a.flac <-> b.flac` where both were Placed
    // (`Published`), then unwind ran with `AfterFirstUnwind` so Row A was
    // restored and marked `Compensated` before crashing, and restart unwinds Row B.
    let fix_b = fixture("swap-identical-after-first-unwind");
    let fp1 = write_fixture_source(&fix_b, "music", "staging/a.flac", "management_full.flac");
    let fp2 = write_fixture_source(&fix_b, "music", "staging/b.flac", "management_full.flac");
    assert_eq!(fp1.sha256, fp2.sha256);
    let mut item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp1.clone(),
        PlanKind::Move,
    );
    item_a.managed_updates = TagUpdates::new();
    let mut item_b = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/a.flac",
        fp2.clone(),
        PlanKind::Move,
    );
    item_b.managed_updates = TagUpdates::new();
    let bundle = plan_bundle("bundle-id-b", vec![item_a, item_b]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    docs.insert("track-b".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    let mut publisher = open_publisher(&fix_b);
    let db_path = fix_b.db_path.clone();
    let target_a = fix_b.sandbox.resolve("music", "staging/a.flac").unwrap();
    publisher.set_before_place(Some(Box::new(move |dest| {
        if dest == target_a {
            let conn = droppedneedle_kernel::db::open_connection(&db_path).unwrap();
            conn.execute(
                "UPDATE local_tracks SET stat_revision = '9:9' WHERE id = 'track-b'",
                [],
            )
            .unwrap();
        }
    })));
    publisher.set_crash_point(Some(CrashPoint::AfterFirstUnwind));
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(CrashPoint::AfterFirstUnwind))
    ));
    drop(publisher);
    let res_b = reconcile(&restart(&fix_b), &fix_b.sandbox).unwrap();
    assert_eq!(res_b.len(), 1);
    assert_eq!(res_b[0].action, publish::RecoveryAction::Compensated);
    let path_a_b = fix_b.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_b_b = fix_b.sandbox.resolve("music", "staging/b.flac").unwrap();
    assert!(
        path_a_b.exists(),
        "Row A's already-restored a.flac must NEVER be deleted by Row B unwind"
    );
    assert!(
        path_b_b.exists(),
        "Row B's b.flac must be restored from its source_backup"
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_a_b).unwrap().sha256,
        fp1.sha256
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_b_b).unwrap().sha256,
        fp2.sha256
    );

    // Mode C: normal single-pass unwind (catalog commit refusal, NO AfterFirstUnwind)
    // on an identical-byte swap after both files are placed. Row A restores a.flac
    // in Pass 2; Row B (targeting a.flac) MUST NOT delete Row A's just-restored a.flac.
    let fix_c = fixture("swap-identical-single-pass-unwind");
    let fp_c1 = write_fixture_source(&fix_c, "music", "staging/a.flac", "management_full.flac");
    let fp_c2 = write_fixture_source(&fix_c, "music", "staging/b.flac", "management_full.flac");
    assert_eq!(fp_c1.sha256, fp_c2.sha256);
    let mut item_c_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/b.flac",
        fp_c1.clone(),
        PlanKind::Move,
    );
    item_c_a.managed_updates = TagUpdates::new();
    let mut item_c_b = plan_item(
        "track-b",
        "staging/b.flac",
        "staging/a.flac",
        fp_c2.clone(),
        PlanKind::Move,
    );
    item_c_b.managed_updates = TagUpdates::new();
    let bundle_c = plan_bundle("bundle-id-c", vec![item_c_a, item_c_b]);
    let (sealed_c, live_c) = seal(&bundle_c);
    let mut pub_c = open_publisher(&fix_c);
    let db_path_c = fix_c.db_path.clone();
    let target_c_a = fix_c.sandbox.resolve("music", "staging/a.flac").unwrap();
    pub_c.set_before_place(Some(Box::new(move |dest| {
        if dest == target_c_a {
            let conn = droppedneedle_kernel::db::open_connection(&db_path_c).unwrap();
            conn.execute(
                "UPDATE local_tracks SET stat_revision = '9:9' WHERE id = 'track-b'",
                [],
            )
            .unwrap();
        }
    })));
    assert!(
        pub_c.publish(&sealed_c, &live_c, &docs).is_err(),
        "catalog commit must fail and unwind in a single pass"
    );
    let path_c_a = fix_c.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_c_b = fix_c.sandbox.resolve("music", "staging/b.flac").unwrap();
    assert!(
        path_c_a.exists(),
        "single-pass unwind must NOT delete Row A's just-restored a.flac"
    );
    assert!(
        path_c_b.exists(),
        "single-pass unwind must restore Row B's b.flac"
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_c_a).unwrap().sha256,
        fp_c1.sha256
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_c_b).unwrap().sha256,
        fp_c2.sha256
    );

    // Mode D: pre-transition crash where Row A is still `Published` with `sb_A`
    // already restored onto `a.flac` and gone from disk while Row B is `Published`
    // with `sb_B` still on disk (no recorded operation so recovery unwinds).
    let fix_d = fixture("swap-identical-pre-transition-crash");
    let fp_d1 = write_fixture_source(&fix_d, "music", "staging/a.flac", "management_full.flac");
    let fp_d2 = write_fixture_source(&fix_d, "music", "staging/b.flac", "management_full.flac");
    assert_eq!(fp_d1.sha256, fp_d2.sha256);
    let path_d_a = fix_d.sandbox.resolve("music", "staging/a.flac").unwrap();
    let path_d_b = fix_d.sandbox.resolve("music", "staging/b.flac").unwrap();
    let staged_d_a = fix_d
        .sandbox
        .temp_path_for(&path_d_b, "bundle-id-d-000-audio")
        .unwrap();
    let staged_d_b = fix_d
        .sandbox
        .temp_path_for(&path_d_a, "bundle-id-d-001-audio")
        .unwrap();
    let sb_d_a = fix_d
        .sandbox
        .backup_path_for(&path_d_a, "bundle-id-d-000-audio-src")
        .unwrap();
    let sb_d_b = fix_d
        .sandbox
        .backup_path_for(&path_d_b, "bundle-id-d-001-audio-src")
        .unwrap();
    // Disk state right after Pass 1 cleared destinations and Pass 2 restored
    // sb_d_a -> a.flac, crashing before Row A transitioned to Compensated:
    // a.flac exists (restored), b.flac is missing, sb_d_a is gone, sb_d_b exists.
    std::fs::rename(&path_d_b, &sb_d_b).unwrap();
    let db_d = restart(&fix_d);
    db_d.write_durable(
        DurableLane::Foreground,
        "test.seed_pre_transition_crash",
        |tx| -> Result<(), PublishError> {
            let writer = JournalWriter::new(tx);
            for (id, src, dst, staged, sb, track_id, fp) in [
                (
                    "bundle-id-d-000-audio",
                    "staging/a.flac",
                    "staging/b.flac",
                    &staged_d_a,
                    &sb_d_a,
                    "track-a",
                    &fp_d1,
                ),
                (
                    "bundle-id-d-001-audio",
                    "staging/b.flac",
                    "staging/a.flac",
                    &staged_d_b,
                    &sb_d_b,
                    "track-b",
                    &fp_d2,
                ),
            ] {
                writer.insert(&FileJournal {
                    id: id.to_owned(),
                    bundle_id: "bundle-id-d".to_owned(),
                    kind: JournalKind::Audio,
                    source: Some(("music".to_owned(), src.to_owned())),
                    dest_root: "music".to_owned(),
                    dest_rel: dst.to_owned(),
                    staged: staged.to_string_lossy().into_owned(),
                    backup: None,
                    source_backup: None,
                    source_sha256: Some(fp.sha256.clone()),
                    staged_sha256: fp.sha256.clone(),
                    track_id: Some(track_id.to_owned()),
                    commit_as: Some(publish::journal::MgmtState::Managed),
                    state: JournalState::Prepared,
                    seq: 0,
                    replaces: None,
                })?;
                writer.advance(id, JournalState::Prepared, JournalState::Staged)?;
                writer.set_source_backup(id, &sb.to_string_lossy())?;
                writer.advance(id, JournalState::Staged, JournalState::Published)?;
            }
            Ok(())
        },
    )
    .unwrap();
    let res_d = reconcile(&db_d, &fix_d.sandbox).unwrap();
    assert_eq!(res_d.len(), 1);
    assert_eq!(res_d[0].action, publish::RecoveryAction::Compensated);
    assert!(
        path_d_a.exists(),
        "pre-transition crash restart must NOT delete Row A's restored a.flac"
    );
    assert!(
        path_d_b.exists(),
        "pre-transition crash restart must restore Row B's b.flac"
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_d_a).unwrap().sha256,
        fp_d1.sha256
    );
    assert_eq!(
        publish::paths::hash_regular_file(&path_d_b).unwrap().sha256,
        fp_d2.sha256
    );
}

#[test]
fn sidecar_baselines_survive_swaps_unwinds_verbatim_then_rewrite_and_undo() {
    // 1. Pre-commit unwind must leave `library_publish_sidecar_baselines` empty.
    let fix = fixture("sidecar-baselines-atomic");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    let fp_lrc_a = write_source(&fix, "music", "staging/a.lrc", b"[00:01.00]A\n");
    let fp_lrc_b = write_source(&fix, "music", "staging/b.lrc", b"[00:01.00]B\n");
    let mut item_unwound = plan_item(
        "track-a",
        "staging/a.flac",
        "org/a.flac",
        fp_a.clone(),
        PlanKind::Move,
    );
    item_unwound
        .sidecars
        .push(sidecar_plan("staging/a.lrc", "org/a.lrc", fp_lrc_a.clone()));
    let unwind_bundle = plan_bundle("bundle-sc-unwind", vec![item_unwound]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    docs.insert("track-b".to_owned(), TagDocument::empty());
    let (sealed_u, live_u) = seal(&unwind_bundle);
    let mut publisher = open_publisher(&fix);
    publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    assert!(matches!(
        publisher.publish(&sealed_u, &live_u, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(publisher);
    open_db(&fix)
        .execute(
            "DELETE FROM library_publish_operations WHERE bundle_id = 'bundle-sc-unwind'",
            [],
        )
        .unwrap();
    reconcile(&restart(&fix), &fix.sandbox).unwrap();
    let count_after_unwind: i64 = open_db(&fix)
        .query_row(
            "SELECT COUNT(*) FROM library_publish_sidecar_baselines",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        count_after_unwind, 0,
        "pre-commit unwind must not leave any rows in library_publish_sidecar_baselines"
    );

    // 2. Move two sidecars (`staging/a.lrc -> mid/a.lrc`, `staging/b.lrc -> mid/b.lrc`),
    //    then SWAP them (`mid/a.lrc -> mid/b.lrc`, `mid/b.lrc -> mid/a.lrc`).
    let mut item_a1 = plan_item(
        "track-a",
        "staging/a.flac",
        "mid/a.flac",
        fp_a,
        PlanKind::Move,
    );
    item_a1
        .sidecars
        .push(sidecar_plan("staging/a.lrc", "mid/a.lrc", fp_lrc_a.clone()));
    let mut item_b1 = plan_item(
        "track-b",
        "staging/b.flac",
        "mid/b.flac",
        fp_b,
        PlanKind::Move,
    );
    item_b1
        .sidecars
        .push(sidecar_plan("staging/b.lrc", "mid/b.lrc", fp_lrc_b.clone()));
    let b1 = plan_bundle("bundle-sc-1", vec![item_a1, item_b1]);
    let (s1, l1) = seal(&b1);
    assert_eq!(
        open_publisher(&fix).publish(&s1, &l1, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let fp_mid_a =
        publish::paths::hash_regular_file(&fix.sandbox.resolve("music", "mid/a.flac").unwrap())
            .unwrap();
    let fp_mid_b =
        publish::paths::hash_regular_file(&fix.sandbox.resolve("music", "mid/b.flac").unwrap())
            .unwrap();
    let mut item_a2 = plan_item(
        "track-a",
        "mid/a.flac",
        "mid/a.flac",
        FileFingerprint {
            size: fp_mid_a.size,
            sha256: fp_mid_a.sha256,
            stat: None,
        },
        PlanKind::SamePath,
    );
    item_a2.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    item_a2
        .sidecars
        .push(sidecar_plan("mid/a.lrc", "mid/b.lrc", fp_lrc_a.clone()));
    let mut item_b2 = plan_item(
        "track-b",
        "mid/b.flac",
        "mid/b.flac",
        FileFingerprint {
            size: fp_mid_b.size,
            sha256: fp_mid_b.sha256,
            stat: None,
        },
        PlanKind::SamePath,
    );
    item_b2.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-b");
    item_b2
        .sidecars
        .push(sidecar_plan("mid/b.lrc", "mid/a.lrc", fp_lrc_b.clone()));
    let b2 = plan_bundle("bundle-sc-swap", vec![item_a2, item_b2]);
    let (s2, l2) = seal(&b2);
    assert_eq!(
        open_publisher(&fix).publish(&s2, &l2, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let conn = open_db(&fix);
    let cur_a: String = conn
        .query_row(
            "SELECT current_rel FROM library_publish_sidecar_baselines WHERE track_id = 'track-a' AND original_rel = 'staging/a.lrc'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let cur_b: String = conn
        .query_row(
            "SELECT current_rel FROM library_publish_sidecar_baselines WHERE track_id = 'track-b' AND original_rel = 'staging/b.lrc'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        cur_a, "mid/b.lrc",
        "swap must advance track-a baseline to mid/b.lrc"
    );
    assert_eq!(
        cur_b, "mid/a.lrc",
        "swap must advance track-b baseline to mid/a.lrc"
    );

    let current_stat_rev = || -> String {
        open_db(&fix)
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // 3. Undo (`commit_as_undone = true`) must advance `current_rel` back without
    //    inserting a new row; subsequent re-apply advances it again.
    let fp_mid_a2 =
        publish::paths::hash_regular_file(&fix.sandbox.resolve("music", "mid/a.flac").unwrap())
            .unwrap();
    let mut undo_a = plan_item(
        "track-a",
        "mid/a.flac",
        "staging/a.flac",
        FileFingerprint {
            size: fp_mid_a2.size,
            sha256: fp_mid_a2.sha256,
            stat: None,
        },
        PlanKind::Move,
    );
    undo_a.sealed.as_mut().unwrap().stat_revision = current_stat_rev();
    undo_a
        .sidecars
        .push(sidecar_plan("mid/b.lrc", "staging/a.lrc", fp_lrc_a.clone()));
    let b_undo = PlanBundle {
        id: "bundle-sc-undo".to_owned(),
        items: vec![undo_a],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: false,
        commit_as_undone: true,
    };
    let (su, lu) = seal(&b_undo);
    assert_eq!(
        open_publisher(&fix).publish(&su, &lu, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let cur_a_undone: String = open_db(&fix)
        .query_row(
            "SELECT current_rel FROM library_publish_sidecar_baselines WHERE track_id = 'track-a' AND original_rel = 'staging/a.lrc'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        cur_a_undone, "staging/a.lrc",
        "Undo must advance existing sidecar baseline current_rel back to staging/a.lrc"
    );

    // 4. Verbatim move followed by rewrite must backfill `blob_sha256` and add
    //    a `baseline` blob ref while keeping `original_rel`.
    let orig_m3u = b"#EXTM3U\n01.flac\n";
    let fp_m3u = write_source(&fix, "music", "staging/album.m3u8", orig_m3u);
    let fp_a_raw =
        publish::paths::hash_regular_file(&fix.sandbox.resolve("music", "staging/a.flac").unwrap())
            .unwrap();
    let mut item_v = plan_item(
        "track-a",
        "staging/a.flac",
        "v1/a.flac",
        FileFingerprint {
            size: fp_a_raw.size,
            sha256: fp_a_raw.sha256,
            stat: None,
        },
        PlanKind::Move,
    );
    item_v.sealed.as_mut().unwrap().stat_revision = current_stat_rev();
    item_v.sidecars.push(sidecar_plan(
        "staging/album.m3u8",
        "v1/album.m3u8",
        fp_m3u.clone(),
    ));
    let bv = plan_bundle("bundle-m3u-verbatim", vec![item_v]);
    let (sv, lv) = seal(&bv);
    assert_eq!(
        open_publisher(&fix).publish(&sv, &lv, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let rewritten_m3u = b"#EXTM3U\na.flac\n";
    let rewritten_sha = sha256_hex(rewritten_m3u);
    blobs(&fix)
        .keep(
            &restart(&fix),
            droppedneedle_kernel::db::Lane::Background,
            "test.m3u_rewritten",
            &[rewritten_m3u.as_slice()],
            |tx, _| {
                publish::snapshots::SnapshotStore::new(tx).add_ref(
                    &rewritten_sha,
                    publish::snapshots::BlobOwner::Preview,
                    "plan-m3u",
                )?;
                Ok(())
            },
        )
        .unwrap();
    let fp_a_v1 =
        publish::paths::hash_regular_file(&fix.sandbox.resolve("music", "v1/a.flac").unwrap())
            .unwrap();
    let mut item_rw = plan_item(
        "track-a",
        "v1/a.flac",
        "v2/a.flac",
        FileFingerprint {
            size: fp_a_v1.size,
            sha256: fp_a_v1.sha256,
            stat: None,
        },
        PlanKind::Move,
    );
    item_rw.sealed.as_mut().unwrap().stat_revision = current_stat_rev();
    item_rw.sidecars.push(SidecarPlan {
        source_root: "music".to_owned(),
        source_rel: "v1/album.m3u8".to_owned(),
        dest_root: "music".to_owned(),
        dest_rel: "v2/album.m3u8".to_owned(),
        fingerprint: fp_m3u.clone(),
        rewritten: Some(FileFingerprint {
            size: rewritten_m3u.len() as u64,
            sha256: rewritten_sha,
            stat: None,
        }),
    });
    let brw = plan_bundle("bundle-m3u-rewrite", vec![item_rw]);
    let (srw, lrw) = seal(&brw);
    assert_eq!(
        open_publisher(&fix).publish(&srw, &lrw, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let (m3u_cur, m3u_blob): (String, Option<String>) = open_db(&fix)
        .query_row(
            "SELECT current_rel, blob_sha256 FROM library_publish_sidecar_baselines WHERE track_id = 'track-a' AND original_rel = 'staging/album.m3u8'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(m3u_cur, "v2/album.m3u8");
    assert_eq!(
        m3u_blob.as_deref(),
        Some(fp_m3u.sha256.as_str()),
        "verbatim-then-rewrite must backfill original blob_sha256"
    );
    let baseline_ref_count: i64 = open_db(&fix)
        .query_row(
            "SELECT COUNT(*) FROM library_publish_blob_refs WHERE owner_kind = 'baseline' AND owner_id = 'track-a' AND sha256 = ?1",
            [&fp_m3u.sha256],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        baseline_ref_count, 1,
        "must hold a baseline blob ref for original m3u8"
    );
}

#[test]
fn delete_generated_output_frees_destination_before_placement_and_unwinds_after() {
    let fix = fixture("delete-before-place");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let old_lrc = b"[00:01.00]old generated\n";
    let fp_old_lrc = write_source(&fix, "music", "staging/target.lrc", old_lrc);
    let new_lrc = b"[00:01.00]sidecar replacement\n";
    let fp_new_lrc = write_source(&fix, "music", "staging/source.lrc", new_lrc);
    let mut item_a = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp_a.clone(),
        PlanKind::SamePath,
    );
    item_a.removals.push(publish::planner::GeneratedOutput {
        kind: publish::planner::OutputKind::Lyrics,
        dest_root: "music".to_owned(),
        dest_rel: "staging/target.lrc".to_owned(),
        size: fp_old_lrc.size,
        sha256: fp_old_lrc.sha256.clone(),
        replaces: None,
        put_back: false,
    });
    item_a.sidecars.push(sidecar_plan(
        "staging/source.lrc",
        "staging/target.lrc",
        fp_new_lrc.clone(),
    ));
    let bundle = plan_bundle("bundle-del-place", vec![item_a]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());

    // First verify pre-commit unwind puts back the deleted generated file AFTER
    // removing the placed sidecar.
    let (sealed_u, live_u) = seal(&bundle);
    let mut pub_u = open_publisher(&fix);
    pub_u.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
    assert!(matches!(
        pub_u.publish(&sealed_u, &live_u, &docs),
        Err(PublishError::InjectedCrash(_))
    ));
    drop(pub_u);
    open_db(&fix)
        .execute(
            "DELETE FROM library_publish_operations WHERE bundle_id = 'bundle-del-place'",
            [],
        )
        .unwrap();
    let unwound = reconcile(&restart(&fix), &fix.sandbox).unwrap();
    assert_eq!(unwound[0].action, publish::RecoveryAction::Compensated);
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/target.lrc").unwrap()).unwrap(),
        old_lrc,
        "deleted generated file must be restored cleanly after placed sidecar is removed"
    );
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/source.lrc").unwrap()).unwrap(),
        new_lrc
    );

    // Now verify forward publish succeeds cleanly!
    let mut bundle_ok = bundle;
    bundle_ok.id = "bundle-del-place-ok".to_owned();
    let (sealed_ok, live_ok) = seal(&bundle_ok);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_ok, &live_ok, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    assert_eq!(
        std::fs::read(fix.sandbox.resolve("music", "staging/target.lrc").unwrap()).unwrap(),
        new_lrc
    );
    assert!(
        !fix.sandbox
            .resolve("music", "staging/source.lrc")
            .unwrap()
            .exists()
    );
}

#[test]
fn undo_and_baseline_restore_skip_sidecar_when_distinct_case_file_occupies_old_path() {
    let run_case = |label: &str, use_baseline: bool| {
        let fix = fixture(label);
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let orig_lrc = b"[00:01.00]original sidecar\n";
        let fp_lrc = write_source(&fix, "music", "staging/01.lrc", orig_lrc);
        let mut item = plan_item(
            "track-a",
            "staging/a.flac",
            "staging/a.flac",
            fp_a,
            PlanKind::SamePath,
        );
        item.override_revision = 0;
        item.sidecars
            .push(sidecar_plan("staging/01.lrc", "staging/01.LRC", fp_lrc));
        let bundle = plan_bundle(format!("bundle-{label}"), vec![item]);
        let mut docs = BTreeMap::new();
        docs.insert("track-a".to_owned(), TagDocument::empty());
        let (sealed, live) = seal(&bundle);
        assert_eq!(
            open_publisher(&fix).publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );
        let upper_path = fix.sandbox.resolve("music", "staging/01.LRC").unwrap();
        let lower_path = fix.sandbox.resolve("music", "staging/01.lrc").unwrap();
        assert!(upper_path.exists());
        // Only meaningful on a case-sensitive filesystem where 01.lrc and 01.LRC
        // are distinct files.
        let intruder = b"[00:02.00]new distinct file at old casing\n";
        std::fs::write(&lower_path, intruder).unwrap();
        if publish::paths::same_file(&lower_path, &upper_path) {
            return;
        }
        let db = restart(&fix);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            if use_baseline {
                library
                    .publishing
                    .baseline_restore(&["track-a".to_owned()])
                    .expect(
                        "baseline restore must skip colliding sidecar instead of 409 collision",
                    );
            } else {
                crate::common::library::services(&library)
                    .management
                    .undo_bundle(&bundle.id, None)
                    .expect("undo must skip colliding sidecar instead of 409 collision");
            }
        });
        assert_eq!(
            std::fs::read(&lower_path).unwrap(),
            intruder,
            "{label}: distinct file at old casing must stay untouched"
        );
        assert_eq!(
            std::fs::read(&upper_path).unwrap(),
            orig_lrc,
            "{label}: sidecar at new casing must be left in place"
        );
    };

    run_case("undo-case-sidecar-distinct", false);
    run_case("baseline-case-sidecar-distinct", true);
}

#[test]
fn inline_refresh_and_zero_trigger_storm_on_pure_move_and_tag_edits() {
    let fix = fixture("inline-refresh-triggers");
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");

    // Seed initial genre and install temporary audit triggers so any stray
    // genre or child-table churn shows up immediately.
    let conn = open_db(&fix);
    conn.execute(
        "UPDATE local_tracks SET genre = 'Rock', genre_folded = 'rock', \
         title = 'Original', title_folded = 'original' WHERE id = 'track-a'",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TABLE _test_trigger_audit (kind TEXT NOT NULL);
         CREATE TRIGGER _trg_test_artist_del AFTER DELETE ON local_track_artists BEGIN
             INSERT INTO _test_trigger_audit VALUES ('artist_del');
         END;
         CREATE TRIGGER _trg_test_artist_ins AFTER INSERT ON local_track_artists BEGIN
             INSERT INTO _test_trigger_audit VALUES ('artist_ins');
         END;
         CREATE TRIGGER _trg_test_genre_del AFTER DELETE ON local_track_genres BEGIN
             INSERT INTO _test_trigger_audit VALUES ('genre_del');
         END;
         CREATE TRIGGER _trg_test_genre_ins AFTER INSERT ON local_track_genres BEGIN
             INSERT INTO _test_trigger_audit VALUES ('genre_ins');
         END;",
    )
    .unwrap();
    conn.execute("DELETE FROM catalog_genre_artwork_revisions", [])
        .unwrap();
    conn.execute("DELETE FROM _test_trigger_audit", []).unwrap();

    // 1) Pure move: updates path + exact stat_revision inline, fires 0 genre/credit triggers.
    let initial_rev = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
    let mut move_item = plan_item(
        "track-a",
        "staging/a.flac",
        "organized/a.flac",
        fp,
        PlanKind::Move,
    );
    move_item.managed_updates = TagUpdates::new();
    move_item.capabilities = vec![Capability::SameRootMove];
    move_item.sealed.as_mut().unwrap().stat_revision = initial_rev;
    let move_bundle = plan_bundle("bundle-pure-move", vec![move_item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&move_bundle);
    assert_eq!(
        open_publisher(&fix).publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );

    let (rel_path, size_bytes, stat_rev, stat_kind): (String, i64, String, String) = conn
        .query_row(
            "SELECT relative_path, file_size_bytes, stat_revision, stat_revision_kind \
             FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let moved_path = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    let moved_stat = publish::paths::FileStat::read(&moved_path).unwrap();
    assert_eq!(rel_path, "organized/a.flac");
    assert_eq!(size_bytes, moved_stat.size as i64);
    assert_eq!(
        stat_rev,
        droppedneedle_library::scan::exact_stat_revision(moved_stat.size, moved_stat.mtime_ns)
    );
    assert_eq!(stat_kind, "exact");

    let genre_revs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM catalog_genre_artwork_revisions",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let child_churn: i64 = conn
        .query_row("SELECT COUNT(*) FROM _test_trigger_audit", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        genre_revs, 0,
        "pure move must not fire genre artwork trigger"
    );
    assert_eq!(
        child_churn, 0,
        "pure move must not touch local_track_artists or local_track_genres"
    );

    // 2) Tag edit changing only title (keeping genre/artist identical).
    // First run one baseline tag edit so existing local_track_artists/genres match file tags,
    // then clear refresh counters and run a title-only edit.
    let fp_moved = FileFingerprint {
        size: moved_stat.size,
        sha256: sha256_hex(&std::fs::read(&moved_path).unwrap()),
        stat: None,
    };
    let mut seed_updates = TagUpdates::new();
    seed_updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Seed Title".to_owned()],
    );
    seed_updates.insert(TagTarget::Field(TagField::Genre), vec!["Rock".to_owned()]);
    let mut seed_item = plan_item(
        "track-a",
        "organized/a.flac",
        "organized/a.flac",
        fp_moved,
        PlanKind::SamePath,
    );
    seed_item.capabilities = vec![Capability::Metadata];
    seed_item.managed_updates = seed_updates;
    seed_item.sealed.as_mut().unwrap().stat_revision = stat_rev;
    let seed_bundle = PlanBundle {
        id: "bundle-tag-seed".to_owned(),
        items: vec![seed_item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let (sealed_seed, live_seed) = seal(&seed_bundle);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_seed, &live_seed, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    conn.execute("DELETE FROM catalog_genre_artwork_revisions", [])
        .unwrap();
    conn.execute("DELETE FROM _test_trigger_audit", []).unwrap();

    let stat_after_seed = publish::paths::FileStat::read(&moved_path).unwrap();
    let rev_after_seed = droppedneedle_library::scan::exact_stat_revision(
        stat_after_seed.size,
        stat_after_seed.mtime_ns,
    );
    let fp_after_seed = FileFingerprint {
        size: stat_after_seed.size,
        sha256: sha256_hex(&std::fs::read(&moved_path).unwrap()),
        stat: None,
    };
    let mut title_updates = TagUpdates::new();
    title_updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Inline Refreshed Title".to_owned()],
    );
    let mut title_item = plan_item(
        "track-a",
        "organized/a.flac",
        "organized/a.flac",
        fp_after_seed,
        PlanKind::SamePath,
    );
    title_item.capabilities = vec![Capability::Metadata];
    title_item.managed_updates = title_updates;
    title_item.sealed.as_mut().unwrap().stat_revision = rev_after_seed;
    let title_bundle = PlanBundle {
        id: "bundle-title-only".to_owned(),
        items: vec![title_item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let (sealed_title, live_title) = seal(&title_bundle);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_title, &live_title, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    let (refreshed_title, rev_after_title): (String, String) = conn
        .query_row(
            "SELECT title, stat_revision FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(refreshed_title, "Inline Refreshed Title");
    let genre_revs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM catalog_genre_artwork_revisions",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let child_churn: i64 = conn
        .query_row("SELECT COUNT(*) FROM _test_trigger_audit", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        genre_revs, 0,
        "title-only tag edit must not fire genre artwork trigger"
    );
    assert_eq!(
        child_churn, 0,
        "title-only tag edit must not rewrite identical track artist/genre rows"
    );

    // 3) Genre edit MUST update genre and bump catalog_genre_artwork_revisions.
    let stat_before_genre = publish::paths::FileStat::read(&moved_path).unwrap();
    let fp_before_genre = FileFingerprint {
        size: stat_before_genre.size,
        sha256: sha256_hex(&std::fs::read(&moved_path).unwrap()),
        stat: None,
    };
    let mut genre_updates = TagUpdates::new();
    genre_updates.insert(TagTarget::Field(TagField::Genre), vec!["Jazz".to_owned()]);
    let mut genre_item = plan_item(
        "track-a",
        "organized/a.flac",
        "organized/a.flac",
        fp_before_genre,
        PlanKind::SamePath,
    );
    genre_item.capabilities = vec![Capability::Metadata];
    genre_item.managed_updates = genre_updates;
    genre_item.sealed.as_mut().unwrap().stat_revision = rev_after_title;
    let genre_bundle = PlanBundle {
        id: "bundle-genre-edit".to_owned(),
        items: vec![genre_item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let (sealed_genre, live_genre) = seal(&genre_bundle);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_genre, &live_genre, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    let new_genre: Option<String> = conn
        .query_row(
            "SELECT genre FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(new_genre.as_deref(), Some("Jazz"));
    let genre_revs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM catalog_genre_artwork_revisions",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        genre_revs > 0,
        "genre edit must bump catalog_genre_artwork_revisions"
    );
}

#[test]
fn loudness_and_sound_analyses_carry_forward_on_audio_preserving_publish() {
    let fix = fixture("carry-forward-analyses");
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let conn = open_db(&fix);

    // Seed exact initial stat_revision and matching loudness + sound analyses.
    let src_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let initial_stat = publish::paths::FileStat::read(&src_path).unwrap();
    let initial_rev =
        droppedneedle_library::scan::exact_stat_revision(initial_stat.size, initial_stat.mtime_ns);
    conn.execute(
        "UPDATE local_tracks SET stat_revision = ?1, file_size_bytes = ?2, file_mtime_ns = ?3 \
         WHERE id = 'track-a'",
        rusqlite::params![initial_rev, initial_stat.size as i64, initial_stat.mtime_ns],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO library_loudness_measurements \
         (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version) \
         VALUES ('track-a', ?1, 'measured', 0.5, X'00', 1000, ?2)",
        rusqlite::params![
            initial_rev,
            droppedneedle_library::loudness::MEASURE_VERSION
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO library_sound_analyses \
         (local_track_id, analysis_version, stat_revision, model, outcome, \
          vector, tags, analysed_seconds, analysed_at) \
         VALUES ('track-a', 1, ?1, 'test-model', 'analysed', \
                 zeroblob(800), zeroblob(50), 180.0, 1000)",
        rusqlite::params![initial_rev],
    )
    .unwrap();

    // 1) Pure move carries both stat_revisions forward.
    let mut move_item = plan_item(
        "track-a",
        "staging/a.flac",
        "moved/a.flac",
        fp,
        PlanKind::Move,
    );
    move_item.managed_updates = TagUpdates::new();
    move_item.capabilities = vec![Capability::SameRootMove];
    move_item.sealed.as_mut().unwrap().stat_revision = initial_rev;
    let move_bundle = plan_bundle("bundle-cf-move", vec![move_item]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&move_bundle);
    assert_eq!(
        open_publisher(&fix).publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let rev_after_move: String = conn
        .query_row(
            "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let loud_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sound_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(loud_rev, rev_after_move);
    assert_eq!(sound_rev, rev_after_move);

    // 2) Verified tag edit carries both stat_revisions forward to the new stat_revision.
    let moved_path = fix.sandbox.resolve("music", "moved/a.flac").unwrap();
    let stat_now = publish::paths::FileStat::read(&moved_path).unwrap();
    let fp_now = FileFingerprint {
        size: stat_now.size,
        sha256: sha256_hex(&std::fs::read(&moved_path).unwrap()),
        stat: None,
    };
    let mut updates = TagUpdates::new();
    updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Tag Edit Preserving Audio Digest".to_owned()],
    );
    let mut edit_item = plan_item(
        "track-a",
        "moved/a.flac",
        "moved/a.flac",
        fp_now,
        PlanKind::SamePath,
    );
    edit_item.capabilities = vec![Capability::Metadata];
    edit_item.managed_updates = updates;
    edit_item.sealed.as_mut().unwrap().stat_revision = rev_after_move.clone();
    let edit_bundle = PlanBundle {
        id: "bundle-cf-tag".to_owned(),
        items: vec![edit_item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let (sealed_edit, live_edit) = seal(&edit_bundle);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_edit, &live_edit, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    let rev_after_tag: String = conn
        .query_row(
            "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(
        rev_after_tag, rev_after_move,
        "tag edit changed file size/mtime stat_revision"
    );
    let loud_rev_after_tag: String = conn
        .query_row(
            "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sound_rev_after_tag: String = conn
        .query_row(
            "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(loud_rev_after_tag, rev_after_tag);
    assert_eq!(sound_rev_after_tag, rev_after_tag);

    // 3) Stale analysis stat_revision must NOT be carried forward on a subsequent move.
    conn.execute(
        "UPDATE library_loudness_measurements SET stat_revision = 'stale-rev' \
         WHERE local_track_id = 'track-a'",
        [],
    )
    .unwrap();
    let stat_before_final = publish::paths::FileStat::read(&moved_path).unwrap();
    let fp_before_final = FileFingerprint {
        size: stat_before_final.size,
        sha256: sha256_hex(&std::fs::read(&moved_path).unwrap()),
        stat: None,
    };
    let mut final_item = plan_item(
        "track-a",
        "moved/a.flac",
        "final/a.flac",
        fp_before_final,
        PlanKind::Move,
    );
    final_item.managed_updates = TagUpdates::new();
    final_item.capabilities = vec![Capability::SameRootMove];
    final_item.sealed.as_mut().unwrap().stat_revision = rev_after_tag;
    let final_bundle = plan_bundle("bundle-cf-stale", vec![final_item]);
    let (sealed_final, live_final) = seal(&final_bundle);
    assert_eq!(
        open_publisher(&fix)
            .publish(&sealed_final, &live_final, &docs)
            .unwrap(),
        PublishOutcome::Committed
    );
    let loud_rev_stale: String = conn
        .query_row(
            "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        loud_rev_stale, "stale-rev",
        "stale analysis row must never be carried forward"
    );
}

#[test]
fn post_cleanup_watcher_sync_and_empty_root_baseline_guard() {
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::walk::FolderRecord;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};
    use std::collections::HashMap;

    let fix = fixture("watcher-sync-guard");
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let conn = open_db(&fix);
    let initial_rev = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
    let db = restart(&fix);
    let watcher_sync = WatcherSync::new();

    // 1) Empty-root baseline guard: before any baseline exists in
    // `library_folder_digests`, a clean publish must NOT seed the table.
    let publisher = Publisher::new_synced(
        fix.sandbox.clone(),
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
        watcher_sync.clone(),
        std::sync::Arc::new(NoopTrackRetargeter),
    );
    let mut item1 = plan_item(
        "track-a",
        "staging/a.flac",
        "dir1/a.flac",
        fp,
        PlanKind::Move,
    );
    item1.managed_updates = TagUpdates::new();
    item1.capabilities = vec![Capability::SameRootMove];
    item1.sealed.as_mut().unwrap().stat_revision = initial_rev;
    let move1 = plan_bundle("bundle-ws-empty", vec![item1]);
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    let (sealed1, live1) = seal(&move1);
    assert_eq!(
        publisher.publish(&sealed1, &live1, &docs).unwrap(),
        PublishOutcome::Committed
    );
    let digest_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM library_folder_digests", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        digest_rows, 0,
        "empty root baseline must not be seeded by a publish"
    );

    // 2) Establish watcher baseline via poll_once, then publish a move + tag edit
    // and verify the very next poll_once reports Idle (no rediscovered changes!).
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let music_dir = fix.dir.join("music");
    let registry = RootRegistry::new(
        vec![LibraryRoot {
            id: "music".to_owned(),
            path: music_dir.clone(),
            policy: EffectivePolicy::Automatic,
            rules: Vec::new(),
        }],
        true,
        "rev-1",
    );
    let scan_store = std::sync::Arc::new(SqliteScanStore::new(
        db.clone(),
        std::sync::Arc::new(SystemClock),
    ));
    let pool = BlockingPool::new(1);
    let root_activity = RootActivityGate::new();
    let mut watcher_state = WatcherState::new();
    let settings = WatcherSettings {
        enabled: true,
        poll_interval_seconds: 1.0,
        batch_window_seconds: 0.0,
    };
    let mut root_dirs: HashMap<String, PathBuf> = HashMap::new();
    root_dirs.insert("music".to_owned(), music_dir.clone());
    let stop = droppedneedle_kernel::jobs::CancellationToken::new();

    runtime.block_on(async {
        let first = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(
            matches!(first, WatcherAction::Idle { .. }),
            "initial poll establishes baseline, got {first:?}"
        );
    });

    let dir1_path = fix.sandbox.resolve("music", "dir1/a.flac").unwrap();
    let stat_dir1 = publish::paths::FileStat::read(&dir1_path).unwrap();
    let rev_dir1 =
        droppedneedle_library::scan::exact_stat_revision(stat_dir1.size, stat_dir1.mtime_ns);
    let fp_dir1 = FileFingerprint {
        size: stat_dir1.size,
        sha256: sha256_hex(&std::fs::read(&dir1_path).unwrap()),
        stat: None,
    };
    let mut updates = TagUpdates::new();
    updates.insert(TagTarget::Field(TagField::Title), vec!["Synced".to_owned()]);
    let mut item2 = plan_item(
        "track-a",
        "dir1/a.flac",
        "dir2/a.flac",
        fp_dir1,
        PlanKind::Move,
    );
    item2.capabilities = vec![Capability::Metadata, Capability::SameRootMove];
    item2.managed_updates = updates;
    item2.sealed.as_mut().unwrap().stat_revision = rev_dir1;
    let move2 = PlanBundle {
        id: "bundle-ws-settled".to_owned(),
        items: vec![item2],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let (sealed2, live2) = seal(&move2);
    assert_eq!(
        publisher.publish(&sealed2, &live2, &docs).unwrap(),
        PublishOutcome::Committed
    );

    runtime.block_on(async {
        let after_publish = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(after_publish, WatcherAction::Idle { .. }),
            "watcher must see zero changes after a cleanly settled publish, got {after_publish:?}"
        );
    });

    // 3) RootActivityGate skips polling a root while publishing is active on it.
    let _pub_guard = root_activity.enter_publish(["music".to_owned()]);
    std::fs::write(music_dir.join("external_while_publishing.flac"), b"data").unwrap();
    runtime.block_on(async {
        let skipped = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            110.0,
            &stop,
        )
        .await;
        assert!(
            matches!(skipped, WatcherAction::Idle { .. }),
            "watcher must skip roots currently publishing, got {skipped:?}"
        );
    });
    drop(_pub_guard);

    // 4) FolderRecord::invalidate_dirs preserves `starts` baseline and unrelated
    // sibling directories while clearing the targeted dir and its ancestor chain.
    std::fs::create_dir_all(music_dir.join("sibling")).unwrap();
    std::fs::write(music_dir.join("sibling/b.flac"), b"sibling-audio").unwrap();
    let mut record = FolderRecord::default()
        .pass(&music_dir, &[String::new()], 1.0e12, &|| false)
        .unwrap();
    assert!(!record.starts().is_empty());
    assert!(record.digests().contains_key("dir2"));
    assert!(record.digests().contains_key("sibling"));
    record.invalidate_dirs(&["dir2".to_owned()]);
    assert!(
        !record.starts().is_empty(),
        "starts must be preserved by invalidate_dirs"
    );
    assert!(
        !record.digests().contains_key("dir2"),
        "targeted dir2 must be removed from FolderRecord"
    );
    assert!(
        record.digests().contains_key("sibling"),
        "unrelated sibling directory digest must survive invalidate_dirs"
    );
}

#[test]
fn concurrency_inflight_registry_parallel_publishes_and_tag_edit_buffer() {
    use droppedneedle_library::publish::paths::{
        TAG_EDIT_BUFFER_CAP, collision_key, copy_hashed_for_tag_edit,
    };
    use droppedneedle_library::wiring::{InFlightRegistry, RootActivityGate};

    // 1) RootActivityGate isolates roots.
    let gate = RootActivityGate::new();
    {
        let _scan_a = gate.enter_scan(["root-a".to_owned()]);
        assert!(gate.is_scanning_any(&["root-a".to_owned()]));
        assert!(!gate.is_scanning_any(&["root-b".to_owned()]));
        assert!(gate.is_scanning_any(&["root-b".to_owned(), "root-a".to_owned()]));
    }
    assert!(!gate.is_scanning_any(&["root-a".to_owned()]));

    // 2) InFlightRegistry rejects overlapping track or path and allows disjoint claims.
    let inflight = InFlightRegistry::new();
    let guard_a = inflight
        .try_claim(
            ["t1".to_owned()],
            [collision_key("music", "a/1.flac")],
            [collision_key("music", "b/1.flac")],
        )
        .expect("first claim succeeds");
    assert!(
        matches!(
            inflight.try_claim(["t1".to_owned()], [], []),
            Err(PublishError::Collision(_))
        ),
        "same track id must conflict"
    );
    assert!(
        matches!(
            inflight.try_claim(
                ["t2".to_owned()],
                [collision_key("music", "b/1.flac")],
                [collision_key("music", "c/2.flac")]
            ),
            Err(PublishError::Collision(_))
        ),
        "source overlapping active dest must conflict"
    );
    let guard_b = inflight
        .try_claim(
            ["t2".to_owned()],
            [collision_key("music", "x/2.flac")],
            [collision_key("music", "y/2.flac")],
        )
        .expect("disjoint claim succeeds concurrently");
    drop(guard_a);
    drop(guard_b);

    // 3) Disjoint bundles publish concurrently through shared `&Publisher` on two threads.
    let fix = fixture("parallel-publishes");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
    let publisher = std::sync::Arc::new(open_publisher(&fix));
    let bundle_a = plan_bundle(
        "bundle-par-a",
        vec![plan_item(
            "track-a",
            "staging/a.flac",
            "par/a.flac",
            fp_a,
            PlanKind::Move,
        )],
    );
    let bundle_b = plan_bundle(
        "bundle-par-b",
        vec![plan_item(
            "track-b",
            "staging/b.flac",
            "par/b.flac",
            fp_b,
            PlanKind::Move,
        )],
    );
    let (sealed_a, live_a) = seal(&bundle_a);
    let (sealed_b, live_b) = seal(&bundle_b);
    let mut docs_a = BTreeMap::new();
    docs_a.insert("track-a".to_owned(), TagDocument::empty());
    let mut docs_b = BTreeMap::new();
    docs_b.insert("track-b".to_owned(), TagDocument::empty());
    let pub_a = std::sync::Arc::clone(&publisher);
    let pub_b = std::sync::Arc::clone(&publisher);
    let t1 = std::thread::spawn(move || pub_a.publish(&sealed_a, &live_a, &docs_a));
    let t2 = std::thread::spawn(move || pub_b.publish(&sealed_b, &live_b, &docs_b));
    assert_eq!(t1.join().unwrap().unwrap(), PublishOutcome::Committed);
    assert_eq!(t2.join().unwrap().unwrap(), PublishOutcome::Committed);
    assert!(fix.sandbox.resolve("music", "par/a.flac").unwrap().exists());
    assert!(fix.sandbox.resolve("music", "par/b.flac").unwrap().exists());

    // 4) copy_hashed_for_tag_edit captures buffer when <= cap and returns None above cap.
    let src = fix.sandbox.resolve("music", "par/a.flac").unwrap();
    let dst = fix.dir.join("copy_buf.flac");
    let (copied, buf) = copy_hashed_for_tag_edit(&src, &dst, None, TAG_EDIT_BUFFER_CAP).unwrap();
    let expected = std::fs::read(&src).unwrap();
    assert_eq!(copied.size, expected.len() as u64);
    assert_eq!(copied.sha256, sha256_hex(&expected));
    assert_eq!(buf.as_deref(), Some(expected.as_slice()));
    let dst_nocap = fix.dir.join("copy_nocap.flac");
    let (copied2, buf2) = copy_hashed_for_tag_edit(&src, &dst_nocap, None, 16).unwrap();
    assert_eq!(copied2.sha256, copied.sha256);
    assert_eq!(copied2.size, copied.size);
    assert!(
        buf2.is_none(),
        "files above cap must stream without buffering"
    );
}

#[test]
fn pure_move_wakes_sweep_and_non_from_match_tag_edit_marks_dirty() {
    use droppedneedle_library::jobs::SWEEP_WAKEUP;
    use droppedneedle_library::publish::session::PreviewItemInput;

    let fix = fixture("sweep-and-dirty-wakeups");
    let _fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    sync_track_disk_stat(&fix, &open_db(&fix), "track-a", "staging/a.flac");
    let db = restart(&fix);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (_platform, library) = fixture_library(&fix, &db).await;

        // Clear initial root-add dirty mark and snapshot wakeup revisions.
        library.dirty.clear(&["music".to_owned()]);
        let sweep_before = library.wakeups.revision(SWEEP_WAKEUP);

        // 1) Pure move without sidecars: wakes SWEEP_WAKEUP (folder art / sidecar lyrics),
        //    leaves dirty empty (no rescan needed).
        let move_preview = library
            .publishing
            .plan_preview(
                PlanKind::Move,
                "album",
                vec![PreviewItemInput {
                    root_id: "music".to_owned(),
                    rel_path: "staging/a.flac".to_owned(),
                    dest_rel: Some("moved/a.flac".to_owned()),
                    managed_updates: BTreeMap::new(),
                }],
            )
            .expect("move preview");
        let moved = library
            .publishing
            .apply_preview(&move_preview.token, None)
            .expect("move applies");
        assert_eq!(moved.outcome, PublishOutcome::Committed);
        assert!(
            library.wakeups.revision(SWEEP_WAKEUP) > sweep_before,
            "pure move must wake SWEEP_WAKEUP so folder artwork and sidecar lyrics stay fresh"
        );
        assert!(
            library.dirty.is_empty(),
            "clean pure move must not mark roots dirty"
        );

        // 2) Same-path text-only tag edit (from_match == false):
        //    does NOT wake SWEEP_WAKEUP, DOES mark root dirty and wake "scan".
        let sweep_before_tag = library.wakeups.revision(SWEEP_WAKEUP);
        let scan_before_tag = library.wakeups.revision("scan");
        let mut updates = BTreeMap::new();
        updates.insert("title".to_owned(), vec!["Text Only Edit".to_owned()]);
        let tag_preview = library
            .publishing
            .plan_preview(
                PlanKind::SamePath,
                "album",
                vec![PreviewItemInput {
                    root_id: "music".to_owned(),
                    rel_path: "moved/a.flac".to_owned(),
                    dest_rel: None,
                    managed_updates: updates,
                }],
            )
            .expect("tag preview");
        let tagged = library
            .publishing
            .apply_preview(&tag_preview.token, None)
            .expect("tag edit applies");
        assert_eq!(tagged.outcome, PublishOutcome::Committed);
        assert_eq!(
            library.wakeups.revision(SWEEP_WAKEUP),
            sweep_before_tag,
            "same-path text-only tag edit must not wake SWEEP_WAKEUP"
        );
        assert!(
            library.dirty.list().contains(&"music".to_owned()),
            "non-from_match tag edit must mark its root dirty"
        );
        assert!(
            library.wakeups.revision("scan") > scan_before_tag,
            "non-from_match tag edit must wake scan"
        );

        // 3) Undo (publish_restoration, from_match == false) of that tag edit
        //    also marks its root dirty and wakes "scan".
        library.dirty.clear(&["music".to_owned()]);
        let scan_before_undo = library.wakeups.revision("scan");
        let undone = library
            .publishing
            .undo_bundle(&tagged.bundle_id, None)
            .expect("undo applies");
        assert_eq!(undone.outcome, PublishOutcome::Committed);
        assert!(
            library.dirty.list().contains(&"music".to_owned()),
            "undo tag restoration must mark its root dirty"
        );
        assert!(
            library.wakeups.revision("scan") > scan_before_undo,
            "undo tag restoration must wake scan"
        );
    });
}

#[test]
fn sync_watcher_skips_plugin_add_and_recovered_unknown_plan_tag_edits() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    let fix = fixture("watcher-skip-add-and-unknown-plan");
    let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let music_dir = fix.dir.join("music");

    let db = restart(&fix);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pool = BlockingPool::new(1);
    let scan_store = std::sync::Arc::new(SqliteScanStore::new(
        db.clone(),
        std::sync::Arc::new(SystemClock),
    ));
    let root_activity = RootActivityGate::new();
    let stop = CancellationToken::new();
    let settings = WatcherSettings {
        enabled: true,
        poll_interval_seconds: 1.0,
        batch_window_seconds: 0.0,
    };
    let registry = RootRegistry::new(
        vec![LibraryRoot {
            id: "music".to_owned(),
            path: music_dir.clone(),
            policy: EffectivePolicy::Automatic,
            rules: Vec::new(),
        }],
        true,
        "rev-1",
    );
    let mut root_dirs = std::collections::HashMap::new();
    root_dirs.insert("music".to_owned(), music_dir.clone());

    // 1) Recovered tag-changing audio bundle with `plan = None` (operation row removed):
    //    must fail closed and NOT suppress the watcher.
    let watcher_sync = WatcherSync::new();
    let mut watcher_state = WatcherState::new();
    runtime.block_on(async {
        let first = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(first, WatcherAction::Idle { .. }));
    });

    let mut publisher = Publisher::new_synced(
        fix.sandbox.clone(),
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
        watcher_sync.clone(),
        std::sync::Arc::new(NoopTrackRetargeter),
    );
    publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
    let mut updates = TagUpdates::new();
    updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Recovered Unknown Plan".to_owned()],
    );
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp_a,
        PlanKind::SamePath,
    );
    item.capabilities = vec![Capability::Metadata];
    item.managed_updates = updates;
    let bundle = PlanBundle {
        id: "bundle-unknown-plan".to_owned(),
        items: vec![item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let mut docs = BTreeMap::new();
    docs.insert("track-a".to_owned(), TagDocument::empty());
    let (sealed, live) = seal(&bundle);
    assert!(matches!(
        publisher.publish(&sealed, &live, &docs),
        Err(PublishError::InjectedCrash(CrashPoint::AfterCatalogCommit))
    ));
    // Remove the recorded operation JSON so recovery completes cleanup with `plan = None`.
    open_db(&fix)
        .execute(
            "DELETE FROM library_publish_operations WHERE bundle_id = 'bundle-unknown-plan'",
            [],
        )
        .unwrap();
    let clock = ManualClock::at(100_000);
    let recovered = publish::recovery::reconcile_synced(
        &db,
        &fix.sandbox,
        &jobs(&db),
        &clock,
        &watcher_sync,
        &NoopTrackRetargeter,
    )
    .unwrap();
    assert_eq!(recovered.len(), 1);

    runtime.block_on(async {
        let after_recover = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(
                after_recover,
                WatcherAction::Due | WatcherAction::Batching { .. }
            ),
            "recovery with plan = None on tag-changed audio must not suppress watcher, got {after_recover:?}"
        );
    });

    // 2) Plugin `add_plugin_file` (`JournalKind::Add`) must NOT push a WatcherSync patch.
    open_db(&fix)
        .execute("DELETE FROM library_folder_digests", [])
        .unwrap();
    runtime.block_on(async {
        let (_platform, library) = fixture_library(&fix, &db).await;

        let mut plugin_watcher_state = WatcherState::new();
        let baseline = poll_once(
            &mut plugin_watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            library.core.watcher_sync(),
            &root_activity,
            200.0,
            &stop,
        )
        .await;
        assert!(matches!(baseline, WatcherAction::Idle { .. }));

        let flac_bytes = std::fs::read(music_dir.join("staging/a.flac")).unwrap();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        library
            .core
            .add_plugin_file(
                "test-plugin",
                "plugin/added.flac",
                flac_bytes,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                &cancelled,
                &|_, _| Ok(true),
                &|_, _, _| Ok(()),
            )
            .expect("plugin add succeeds");

        let after_add = poll_once(
            &mut plugin_watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            library.core.watcher_sync(),
            &root_activity,
            205.0,
            &stop,
        )
        .await;
        assert!(
            matches!(
                after_add,
                WatcherAction::Due | WatcherAction::Batching { .. }
            ),
            "plugin JournalKind::Add must not be absorbed by WatcherSync, got {after_add:?}"
        );
    });
}

#[test]
fn poll_once_reconciles_mid_walk_watcher_sync_patch() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::walk::digest_folder;
    use droppedneedle_library::scan::watcher::{
        FolderDigestPatch, WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::RootActivityGate;

    let fix = fixture("mid-walk-watcher-sync");
    let _fp = write_fixture_source(&fix, "music", "dir1/a.flac", "management_full.flac");
    let music_dir = fix.dir.join("music");

    let db = restart(&fix);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // Single-worker BlockingPool lets us pause the walk deterministically
    // strictly after poll_once's pre-walk drain and before the walk reads disk.
    let pool = BlockingPool::new(1);
    let scan_store = std::sync::Arc::new(SqliteScanStore::new(
        db.clone(),
        std::sync::Arc::new(SystemClock),
    ));
    let watcher_sync = WatcherSync::new();
    let root_activity = RootActivityGate::new();
    let stop = CancellationToken::new();
    let settings = WatcherSettings {
        enabled: true,
        poll_interval_seconds: 1.0,
        batch_window_seconds: 0.0,
    };
    let registry = RootRegistry::new(
        vec![LibraryRoot {
            id: "music".to_owned(),
            path: music_dir.clone(),
            policy: EffectivePolicy::Automatic,
            rules: Vec::new(),
        }],
        true,
        "rev-1",
    );
    let mut root_dirs = std::collections::HashMap::new();
    root_dirs.insert("music".to_owned(), music_dir.clone());

    let mut watcher_state = WatcherState::new();
    runtime.block_on(async {
        let initial = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(initial, WatcherAction::Idle { .. }));

        // Hold the single worker thread so poll_once runs its pre-walk
        // `watcher_sync.apply_to(state)` (seeing nothing) and then waits in the
        // pool queue before walking disk.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let blocker_pool = pool.clone();
        let blocker = tokio::spawn(async move {
            let _ = blocker_pool
                .run(move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                })
                .await;
        });
        entered_rx.await.expect("worker entered barrier");

        let mut poll_fut = std::pin::pin!(poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        ));
        // Drive poll_once past the pre-walk `watcher_sync.apply_to` and onto
        // the blocked worker pool.
        let mut poll_result = None;
        for _ in 0..4 {
            let step = tokio::time::timeout(
                std::time::Duration::from_millis(15),
                poll_fut.as_mut(),
            )
            .await;
            if let Ok(action) = step {
                poll_result = Some(action);
                break;
            }
        }
        assert!(
            poll_result.is_none(),
            "poll_once should be waiting on the walk barrier"
        );

        // Simulate a publish finishing cleanup mid-walk: mutate disk and push
        // its post-cleanup FolderDigestPatch while poll_once is blocked.
        std::fs::write(music_dir.join("dir1/a.flac"), b"post-publish-bytes-longer").unwrap();
        let updates = vec![
            (String::new(), digest_folder(&music_dir, "").unwrap()),
            ("dir1".to_owned(), digest_folder(&music_dir, "dir1").unwrap()),
        ];
        watcher_sync.push(FolderDigestPatch {
            root_id: "music".to_owned(),
            updates,
        });

        // Release the worker so the walk reads the post-publish bytes and
        // poll_once finishes with its post-walk WatcherSync drain.
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        let action = poll_fut.await;
        assert!(
            matches!(action, WatcherAction::Idle { .. }),
            "mid-walk WatcherSync patch must reconcile recorded/seen/pending_since before returning, got {action:?}"
        );
    });
}

/// Publishing with `normalize_tags: true` heals a FLAC carrying a leading ID3v2
/// header while saving a raw header undo blob; both Undo and Baseline Restore
/// reconstruct the exact original bytes bit-for-bit.
#[test]
fn normalize_tags_heals_flac_and_undo_and_baseline_restore_exact_bytes() {
    let fix = fixture("normalize-heal");
    let flac_bytes = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    // Prepend a minimal valid ID3v2.3 header (10-byte header + 14-byte TIT2 frame).
    let mut id3_prefix = Vec::new();
    let frame_body = b"\x00Legacy";
    let frame_len = frame_body.len() as u32;
    let tag_size = 10 + frame_len;
    id3_prefix.extend_from_slice(b"ID3\x03\x00\x00");
    id3_prefix.push(((tag_size >> 21) & 0x7f) as u8);
    id3_prefix.push(((tag_size >> 14) & 0x7f) as u8);
    id3_prefix.push(((tag_size >> 7) & 0x7f) as u8);
    id3_prefix.push((tag_size & 0x7f) as u8);
    id3_prefix.extend_from_slice(b"TIT2");
    id3_prefix.extend_from_slice(&frame_len.to_be_bytes());
    id3_prefix.extend_from_slice(&[0, 0]);
    id3_prefix.extend_from_slice(frame_body);

    let mut original_bytes = Vec::with_capacity(id3_prefix.len() + flac_bytes.len());
    original_bytes.extend_from_slice(&id3_prefix);
    original_bytes.extend_from_slice(&flac_bytes);
    let orig_sha = sha256_hex(&original_bytes);

    let fp = write_source(&fix, "music", "staging/a.flac", &original_bytes);
    let file_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.normalize_tags = true;
    item.managed_updates = TagUpdates::from_fields(BTreeMap::from([(
        "title".to_owned(),
        vec!["Healed Title".to_owned()],
    )]))
    .unwrap();
    let bundle = plan_bundle("bundle-heal-1", vec![item]);
    let mut docs = BTreeMap::new();
    docs.insert(
        "track-a".to_owned(),
        publish::staging::document_for_write(
            track_file(&file_path),
            &bundle.items[0].managed_updates,
            true,
        )
        .unwrap(),
    );
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    // Healed file on disk starts with `fLaC` (leading ID3v2 stripped) and holds new title.
    let healed_bytes = std::fs::read(&file_path).unwrap();
    assert!(healed_bytes.starts_with(b"fLaC"), "ID3v2 prefix stripped");
    assert_ne!(sha256_hex(&healed_bytes), orig_sha);
    let healed_doc = tags::read_document(track_file(&file_path)).unwrap();
    assert_eq!(
        healed_doc.values.get(&TagField::Title),
        Some(&vec!["Healed Title".to_owned()])
    );

    // Snapshot before-state recorded the raw header blob.
    let conn = open_db(&fix);
    let snap = SnapshotStore::new(&conn)
        .get("bundle-heal-1-track-a")
        .unwrap()
        .expect("snapshot recorded");
    let before_bytes = blobs(&fix).get(&conn, &snap.1).unwrap();
    let before: BeforeState = serde_json::from_slice(&before_bytes).unwrap();
    assert!(
        before.raw_header_blob.is_some(),
        "raw header blob must be recorded when normalize_tags heals a file"
    );

    // Undo plans with `raw_header_blob` and restores the exact original bytes bit-for-bit.
    let healed_fp = FileFingerprint {
        size: healed_bytes.len() as u64,
        sha256: sha256_hex(&healed_bytes),
        stat: None,
    };
    let undo_plan = plan_undo(
        "bundle-heal-1",
        &[UndoInput {
            track_id: "track-a".to_owned(),
            before: before.clone(),
            published: healed_fp.clone(),
            published_root: "music".to_owned(),
            published_rel: "staging/a.flac".to_owned(),
            identity: test_identity(),
            override_revision: 2,
            expires_day: 140,
        }],
        &UndoLive {
            fingerprints: BTreeMap::from([("track-a".to_owned(), healed_fp.clone())]),
            locations: BTreeMap::from([(
                "track-a".to_owned(),
                ("music".to_owned(), "staging/a.flac".to_owned()),
            )]),
            identities: BTreeMap::from([("track-a".to_owned(), test_identity())]),
            overrides: BTreeMap::from([("track-a".to_owned(), 2)]),
            today_day: 50,
        },
        &|_, _| false,
    );
    assert!(undo_plan.writable(), "{:?}", undo_plan.blocked);
    let undo_raw = undo_plan.eligible[0]
        .raw_header_blob
        .clone()
        .expect("undo item carries raw_header_blob");
    let mut undo_item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        healed_fp,
        PlanKind::SamePath,
    );
    undo_item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    undo_item.managed_updates = TagUpdates::new();
    undo_item.raw_header_restore = Some(publish::planner::RawHeaderRestore {
        snapshot: undo_raw,
        expected_source_sha256: undo_plan.eligible[0].source_sha256.clone(),
    });
    let undo_bundle = plan_bundle("bundle-heal-undo", vec![undo_item]);
    let (sealed_undo, live_undo) = seal(&undo_bundle);
    publisher.publish(&sealed_undo, &live_undo, &docs).unwrap();
    let after_undo_bytes = std::fs::read(&file_path).unwrap();
    assert_eq!(
        sha256_hex(&after_undo_bytes),
        orig_sha,
        "Undo must reconstruct the exact original bytes bit-for-bit"
    );

    // Re-heal, then verify Baseline Restore also reconstructs the exact original bytes.
    let fp2 = FileFingerprint {
        size: after_undo_bytes.len() as u64,
        sha256: orig_sha.clone(),
        stat: None,
    };
    let mut item2 = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp2,
        PlanKind::SamePath,
    );
    item2.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    item2.normalize_tags = true;
    item2.managed_updates = TagUpdates::from_fields(BTreeMap::from([(
        "title".to_owned(),
        vec!["Healed Again".to_owned()],
    )]))
    .unwrap();
    let bundle2 = plan_bundle("bundle-heal-2", vec![item2]);
    let docs2 = BTreeMap::from([(
        "track-a".to_owned(),
        publish::staging::document_for_write(
            track_file(&file_path),
            &bundle2.items[0].managed_updates,
            true,
        )
        .unwrap(),
    )]);
    let (sealed2, live2) = seal(&bundle2);
    publisher.publish(&sealed2, &live2, &docs2).unwrap();
    let healed2_bytes = std::fs::read(&file_path).unwrap();
    assert!(healed2_bytes.starts_with(b"fLaC"));

    let base_rec = BaselineStore::new(&conn)
        .get("track-a")
        .unwrap()
        .expect("baseline recorded");
    let base_bytes = blobs(&fix).get(&conn, &base_rec.0).unwrap();
    let base_state: BeforeState = serde_json::from_slice(&base_bytes).unwrap();
    assert!(base_state.raw_header_blob.is_some());
    let healed2_fp = FileFingerprint {
        size: healed2_bytes.len() as u64,
        sha256: sha256_hex(&healed2_bytes),
        stat: None,
    };
    let base_plan = plan_baseline_restore(
        &[BaselineInput {
            track_id: "track-a".to_owned(),
            baseline: Some(base_state),
            current: healed2_fp.clone(),
            pinned_current: healed2_fp.clone(),
            identity: test_identity(),
            pinned_identity: test_identity(),
            format: AudioFormat::Flac,
            pinned_format: AudioFormat::Flac,
        }],
        &|_, _| Some(false),
    );
    assert!(base_plan.writable(), "{:?}", base_plan.blocked);
    let base_raw = base_plan.eligible[0]
        .1
        .raw_header_blob
        .clone()
        .expect("baseline item carries raw_header_blob");
    let mut base_item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        healed2_fp,
        PlanKind::SamePath,
    );
    base_item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    base_item.managed_updates = TagUpdates::new();
    base_item.raw_header_restore = Some(publish::planner::RawHeaderRestore {
        snapshot: base_raw,
        expected_source_sha256: base_plan.eligible[0].1.source_sha256.clone(),
    });
    let base_bundle = plan_bundle("bundle-heal-base", vec![base_item]);
    let (sealed_base, live_base) = seal(&base_bundle);
    publisher.publish(&sealed_base, &live_base, &docs).unwrap();
    let after_base_bytes = std::fs::read(&file_path).unwrap();
    assert_eq!(
        sha256_hex(&after_base_bytes),
        orig_sha,
        "Baseline Restore must reconstruct the exact original bytes bit-for-bit"
    );
}

/// Editing an existing library FLAC to replace a non-UTF-8 Vorbis field with
/// `normalize_tags: false` captures a raw header Undo blob so Undo restores
/// the exact original bytes instead of deleting the replaced tag.
#[test]
fn undo_restores_exact_bytes_for_non_utf8_vorbis_edit() {
    let fix = fixture("undo-non-utf8-vorbis");
    let raw_flac = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut offset = 4;
    loop {
        let header = raw_flac[offset];
        let len = u32::from_be_bytes([
            0,
            raw_flac[offset + 1],
            raw_flac[offset + 2],
            raw_flac[offset + 3],
        ]) as usize;
        blocks.push((
            header & 0x7F,
            raw_flac[offset + 4..offset + 4 + len].to_vec(),
        ));
        offset += 4 + len;
        if header & 0x80 != 0 {
            break;
        }
    }
    let audio = &raw_flac[offset..];
    let comments = blocks.iter_mut().find(|(kind, _)| *kind == 4).unwrap();
    let mut rebuilt = Vec::new();
    let vendor = b"libFLAC test";
    let pairs: &[&[u8]] = &[b"TITLE=Coca\xEFne", b"CUSTOM_KEEP=StayPut"];
    rebuilt.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    rebuilt.extend_from_slice(vendor);
    rebuilt.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    for pair in pairs {
        rebuilt.extend_from_slice(&(pair.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(pair);
    }
    comments.1 = rebuilt;
    let mut original_bytes = b"fLaC".to_vec();
    for (index, (kind, payload)) in blocks.iter().enumerate() {
        let last = index + 1 == blocks.len();
        original_bytes.push(kind | if last { 0x80 } else { 0 });
        let len = payload.len() as u32;
        original_bytes.extend_from_slice(&len.to_be_bytes()[1..]);
        original_bytes.extend_from_slice(payload);
    }
    original_bytes.extend_from_slice(audio);
    let orig_sha = sha256_hex(&original_bytes);

    let fp = write_source(&fix, "music", "staging/a.flac", &original_bytes);
    let file_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.normalize_tags = false;
    item.managed_updates = TagUpdates::from_fields(BTreeMap::from([(
        "title".to_owned(),
        vec!["Cocaïne".to_owned()],
    )]))
    .unwrap();
    let bundle = plan_bundle("bundle-non-utf8-1", vec![item]);
    let docs = BTreeMap::from([(
        "track-a".to_owned(),
        publish::staging::document_for_write(
            track_file(&file_path),
            &bundle.items[0].managed_updates,
            false,
        )
        .unwrap(),
    )]);
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    let edited_bytes = std::fs::read(&file_path).unwrap();
    assert_ne!(sha256_hex(&edited_bytes), orig_sha);
    let edited_doc = tags::read_document(track_file(&file_path)).unwrap();
    assert_eq!(
        edited_doc.values.get(&TagField::Title),
        Some(&vec!["Cocaïne".to_owned()])
    );

    let conn = open_db(&fix);
    let snap = SnapshotStore::new(&conn)
        .get("bundle-non-utf8-1-track-a")
        .unwrap()
        .expect("snapshot recorded");
    let before_bytes = blobs(&fix).get(&conn, &snap.1).unwrap();
    let before: BeforeState = serde_json::from_slice(&before_bytes).unwrap();
    assert!(
        before.raw_header_blob.is_some(),
        "raw header blob must be captured when replacing a non-UTF-8 Vorbis field on an existing library file"
    );

    let edited_fp = FileFingerprint {
        size: edited_bytes.len() as u64,
        sha256: sha256_hex(&edited_bytes),
        stat: None,
    };
    let undo_plan = plan_undo(
        "bundle-non-utf8-1",
        &[UndoInput {
            track_id: "track-a".to_owned(),
            before,
            published: edited_fp.clone(),
            published_root: "music".to_owned(),
            published_rel: "staging/a.flac".to_owned(),
            identity: test_identity(),
            override_revision: 2,
            expires_day: 140,
        }],
        &UndoLive {
            fingerprints: BTreeMap::from([("track-a".to_owned(), edited_fp.clone())]),
            locations: BTreeMap::from([(
                "track-a".to_owned(),
                ("music".to_owned(), "staging/a.flac".to_owned()),
            )]),
            identities: BTreeMap::from([("track-a".to_owned(), test_identity())]),
            overrides: BTreeMap::from([("track-a".to_owned(), 2)]),
            today_day: 50,
        },
        &|_, _| false,
    );
    assert!(undo_plan.writable(), "{:?}", undo_plan.blocked);
    let undo_raw = undo_plan.eligible[0]
        .raw_header_blob
        .clone()
        .expect("undo item carries raw_header_blob");
    let mut undo_item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        edited_fp,
        PlanKind::SamePath,
    );
    undo_item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    undo_item.managed_updates = TagUpdates::new();
    undo_item.raw_header_restore = Some(publish::planner::RawHeaderRestore {
        snapshot: undo_raw,
        expected_source_sha256: undo_plan.eligible[0].source_sha256.clone(),
    });
    let undo_bundle = plan_bundle("bundle-non-utf8-undo", vec![undo_item]);
    let (sealed_undo, live_undo) = seal(&undo_bundle);
    publisher.publish(&sealed_undo, &live_undo, &docs).unwrap();
    let after_undo_bytes = std::fs::read(&file_path).unwrap();
    assert_eq!(
        sha256_hex(&after_undo_bytes),
        orig_sha,
        "Undo must reconstruct the exact original bytes bit-for-bit"
    );
}

/// Publishing a mixed ID3v2.3 MP3 with `normalize_tags: true` and empty
/// `managed_updates` upgrades it to ID3v2.4 (ending the healing loop), and raw
/// header restore verifies `expected_source_sha256` fail-closed before restoring
/// exact original bytes.
#[test]
fn normalize_tags_on_mixed_v23_mp3_with_empty_updates_upgrades_and_restores_exact_bytes() {
    let fix = fixture("normalize-mixed-v23");
    let orig_bytes = std::fs::read(fixtures_dir().join("management_full_v23.mp3")).unwrap();
    let orig_sha = sha256_hex(&orig_bytes);
    assert!(
        tags::save::raw_header::needs_structural_healing(AudioFormat::Mp3, &orig_bytes),
        "mixed v2.3 MP3 must need structural healing before normalization"
    );

    open_db(&fix)
        .execute(
            "UPDATE local_tracks SET relative_path = 'staging/a.mp3', file_path = 'staging/a.mp3', file_format = 'mp3' WHERE id = 'track-a'",
            [],
        )
        .unwrap();
    let fp = write_source(&fix, "music", "staging/a.mp3", &orig_bytes);
    let file_path = fix.sandbox.resolve("music", "staging/a.mp3").unwrap();
    let mut item = plan_item(
        "track-a",
        "staging/a.mp3",
        "staging/a.mp3",
        fp,
        PlanKind::SamePath,
    );
    item.format = AudioFormat::Mp3;
    item.normalize_tags = true;
    // Empty managed_updates and no pictures: healing alone must still upgrade
    // the mixed ID3v2.3 tag to ID3v2.4 rather than leaving it untouched.
    item.managed_updates = TagUpdates::new();
    let bundle = plan_bundle("bundle-mixed-heal", vec![item]);
    let docs = BTreeMap::from([(
        "track-a".to_owned(),
        publish::staging::document_for_write(
            track_file(&file_path),
            &bundle.items[0].managed_updates,
            true,
        )
        .unwrap(),
    )]);
    let (sealed, live) = seal(&bundle);
    let publisher = open_publisher(&fix);
    publisher.publish(&sealed, &live, &docs).unwrap();

    let healed_bytes = std::fs::read(&file_path).unwrap();
    assert!(
        !tags::save::raw_header::needs_structural_healing(AudioFormat::Mp3, &healed_bytes),
        "upgraded MP3 must no longer need structural healing (no infinite loop)"
    );
    assert_eq!(healed_bytes[3], 4, "mixed v2.3 upgraded to ID3v2.4");

    // Verify raw header restore refuses a mismatched expected_source_sha256.
    let conn = open_db(&fix);
    let snap = SnapshotStore::new(&conn)
        .get("bundle-mixed-heal-track-a")
        .unwrap()
        .expect("snapshot");
    let before_bytes = blobs(&fix).get(&conn, &snap.1).unwrap();
    let before: BeforeState = serde_json::from_slice(&before_bytes).unwrap();
    let raw_snap = before.raw_header_blob.clone().expect("raw_header_blob");
    let healed_fp = FileFingerprint {
        size: healed_bytes.len() as u64,
        sha256: sha256_hex(&healed_bytes),
        stat: None,
    };

    let mut bad_restore_item = plan_item(
        "track-a",
        "staging/a.mp3",
        "staging/a.mp3",
        healed_fp.clone(),
        PlanKind::SamePath,
    );
    bad_restore_item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    bad_restore_item.format = AudioFormat::Mp3;
    bad_restore_item.managed_updates = TagUpdates::new();
    bad_restore_item.raw_header_restore = Some(publish::planner::RawHeaderRestore {
        snapshot: raw_snap.clone(),
        expected_source_sha256: "0".repeat(64),
    });
    let bad_bundle = plan_bundle("bundle-mixed-bad-sha", vec![bad_restore_item]);
    let (sealed_bad, live_bad) = seal(&bad_bundle);
    let bad_err = publisher.publish(&sealed_bad, &live_bad, &docs);
    assert!(
        bad_err.is_err(),
        "raw header restore with wrong expected_source_sha256 must fail closed"
    );

    // With the real source_sha256, Undo restores exact original bytes bit-for-bit.
    let mut good_restore_item = plan_item(
        "track-a",
        "staging/a.mp3",
        "staging/a.mp3",
        healed_fp,
        PlanKind::SamePath,
    );
    good_restore_item.sealed.as_mut().unwrap().stat_revision = db_stat_rev(&fix, "track-a");
    good_restore_item.format = AudioFormat::Mp3;
    good_restore_item.managed_updates = TagUpdates::new();
    good_restore_item.raw_header_restore = Some(publish::planner::RawHeaderRestore {
        snapshot: raw_snap,
        expected_source_sha256: before.source_sha256,
    });
    let good_bundle = plan_bundle("bundle-mixed-undo", vec![good_restore_item]);
    let (sealed_good, live_good) = seal(&good_bundle);
    publisher.publish(&sealed_good, &live_good, &docs).unwrap();
    let restored_bytes = std::fs::read(&file_path).unwrap();
    assert_eq!(
        sha256_hex(&restored_bytes),
        orig_sha,
        "Undo must reconstruct exact original mixed v2.3 MP3 bytes bit-for-bit"
    );
}

struct AncestorImportHarness {
    _scratch: ScratchDir,
    setup: droppedneedle_library::wiring::LibrarySetup,
    music: PathBuf,
    incoming: PathBuf,
}

impl AncestorImportHarness {
    async fn start(tag: &str) -> Self {
        use crate::common::library::{TestSql as _, library_with};
        use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
        use droppedneedle_library::management::settings as lm;
        use std::sync::Arc;

        let scratch = ScratchDir::new(tag);
        let root = scratch.to_path_buf();
        let db_path = root.join("app.db");
        crate::common::migrated_db(&db_path);
        let config_store = Arc::new(
            ConfigStore::scratch(&root, Crypto::from_key_bytes(&[7u8; 32]).unwrap()).unwrap(),
        );
        let db = Db::open_for_tests(&db_path).unwrap();
        let mut app_config = droppedneedle_kernel::config::AppConfig::with_root(0, &root);
        app_config.library_db_path = db_path;
        let platform = crate::common::TestPlatform::on(&db, &root)
            .settings(config_store)
            .config(app_config)
            .build()
            .await;
        let setup = library_with(
            &platform,
            Arc::new(droppedneedle_library::test_support::FakeProviders::default()),
            None,
        );
        let music = root.join("music");
        let incoming = root.join("incoming");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&incoming).unwrap();
        setup
            .scans
            .add_root(
                Some("music".to_owned()),
                music.to_string_lossy().into_owned(),
                droppedneedle_library::scan::EffectivePolicy::Automatic,
            )
            .unwrap();
        Self::drain_scans(&setup).await;
        setup
            .scan_store
            .db()
            .run_sql(
                "INSERT INTO auth_users (id, display_name, role, created_at) \
                 VALUES ('admin', 'Admin', 'admin', 0)",
            )
            .unwrap();
        let mut lm_settings = lm::initial_settings();
        lm_settings
            .profiles
            .push(lm::picard_style_organizer_profile());
        setup.settings.store().save_blocking(lm_settings).unwrap();
        lm::service::LibraryManagementService::new(Arc::new(setup.settings.store().clone()))
            .get_settings()
            .unwrap();
        Self {
            _scratch: scratch,
            setup,
            music,
            incoming,
        }
    }

    async fn drain_scans(setup: &droppedneedle_library::wiring::LibrarySetup) {
        setup.scans.scan_startup_recovery().await;
        for _ in 0..100 {
            setup.scans.supervisor_tick().await;
            if setup.coordinator.current().is_empty() {
                break;
            }
        }
        assert!(
            setup.coordinator.current().is_empty(),
            "scans drain to idle"
        );
    }

    async fn rescan(&self) {
        use droppedneedle_library::scan::{ScanKind, ScanRequest, ScanTrigger};
        let registry = self.setup.core.live_registry();
        self.setup
            .coordinator
            .request_run(&ScanRequest {
                kind: ScanKind::Incremental,
                trigger: ScanTrigger::Manual,
                scopes: registry.scheduled_root_scopes(),
                requested_by_user_id: None,
                policy_revision: registry.fingerprint().to_owned(),
            })
            .unwrap();
        Self::drain_scans(&self.setup).await;
    }

    fn seed_music_fixture(&self, rel: &str, fixture_name: &str) -> PathBuf {
        let dest = self.music.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::copy(fixtures_dir().join(fixture_name), &dest).unwrap();
        dest
    }

    fn stage_incoming_fixture(&self, rel: &str, fixture_name: &str) -> PathBuf {
        let dest = self.incoming.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::copy(fixtures_dir().join(fixture_name), &dest).unwrap();
        dest
    }

    fn release(
        id: &str,
        group_id: &str,
        artist: &str,
        title: &str,
        date: &str,
        tracks: &[(&str, &str, &str)],
    ) -> droppedneedle_library::matching::Release {
        use droppedneedle_library::matching::{
            CreditedArtist, Release, ReleaseMedium, ReleaseTrack,
        };
        let credit = CreditedArtist {
            id: "11111111-1111-4111-8111-111111111111".to_owned(),
            name: artist.to_owned(),
            sort_name: Some(artist.to_owned()),
            join: String::new(),
            disambiguation: None,
        };
        Release {
            id: id.to_owned(),
            release_group_id: group_id.to_owned(),
            title: title.to_owned(),
            artists: vec![credit.clone()],
            date: Some(date.to_owned()),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("Digital Media".to_owned()),
                title: None,
                track_count: tracks.len() as u32,
            }],
            tracks: tracks
                .iter()
                .enumerate()
                .map(|(idx, (rt_id, rec_id, track_title))| ReleaseTrack {
                    id: (*rt_id).to_owned(),
                    recording_id: (*rec_id).to_owned(),
                    title: (*track_title).to_owned(),
                    artists: vec![credit.clone()],
                    disc: 1,
                    position: (idx + 1) as u32,
                    absolute_position: (idx + 1) as u32,
                    length_ms: Some(180_000),
                    ..ReleaseTrack::default()
                })
                .collect(),
            ..Release::default()
        }
    }
}

#[tokio::test]
async fn import_adopts_existing_artist_folder_casing_and_management_stays_clean() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    use droppedneedle_library::management::models::{Eligibility, Selection, SelectionKind};
    use droppedneedle_library::management::service::{Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;

    let h = AncestorImportHarness::start("ancestor-adopt-loveworm").await;
    h.seed_music_fixture(
        "beabadoobee/Fake It Flowers (2020)/01 Care.flac",
        "flac_full_01.flac",
    );
    h.rescan().await;

    let incoming = h.stage_incoming_fixture("loveworm/01 Disappear.flac", "flac_full_01.flac");
    let release = AncestorImportHarness::release(
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
        "Beabadoobee",
        "Loveworm",
        "2019-04-26",
        &[(
            "44444444-4444-4444-8444-444444444441",
            "55555555-5555-4555-8555-555555555551",
            "Disappear",
        )],
    );
    let imports = h.setup.imports.clone();
    let import_req = DownloadImport {
        task_id: "t-loveworm".to_owned(),
        origin: ImportOrigin::Download,
        staging: None,
        release,
        files: vec![ImportSource {
            path: incoming,
            track: 0,
            replaces: Vec::new(),
            set_aside: false,
        }],
        extras: Vec::new(),
        actor: Some("admin".to_owned()),
        holders: Vec::new(),
        require_tag_write: false,
    };
    let receipt =
        tokio::task::spawn_blocking(move || imports.import_download_joined(&import_req, None))
            .await
            .unwrap()
            .expect("import under existing lowercase artist folder must succeed on first try");

    assert!(receipt.skipped.is_empty(), "skipped: {:?}", receipt.skipped);
    assert!(receipt.blocked.is_empty(), "blocked: {:?}", receipt.blocked);
    assert_eq!(receipt.paths.len(), 1);
    let rel = receipt.paths[0]
        .strip_prefix(&h.music)
        .expect("inside music root")
        .to_string_lossy()
        .into_owned();
    assert!(
        rel.starts_with("beabadoobee/"),
        "expected adopted lowercase ancestor `beabadoobee/`, got `{rel}`"
    );
    assert!(
        !h.music.join("Beabadoobee").exists()
            || publish::paths::same_file(
                &h.music.join("beabadoobee"),
                &h.music.join("Beabadoobee")
            ),
        "must not create duplicate capitalized `Beabadoobee/` folder"
    );

    // Run Library Management preview for the newly imported album: zero
    // PATH_COLLISION_DIFFERENT blockers, destination stays under `beabadoobee/`.
    let management = Management::new(&h.setup);
    let settings_rev = lm::settings_revision(
        &h.setup
            .settings
            .store()
            .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
            .unwrap(),
    );
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![receipt.album_id.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: settings_rev,
                expected_policy_revision: h.setup.core.policy_revision().unwrap(),
                idempotency_key: Some("loveworm-preview".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .unwrap();
    let worker_mgmt = Management::new(&h.setup);
    let stepped = tokio::task::spawn_blocking(move || worker_mgmt.run_next("test-worker"))
        .await
        .unwrap()
        .unwrap();
    assert!(stepped, "management preview step runs");
    let items = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .unwrap()
        .items;
    assert_eq!(items.len(), 1);
    assert_ne!(
        items[0].eligibility,
        Eligibility::Blocked,
        "management must not block with collision: {:?}",
        items[0].reason()
    );
    let dest_rel = items[0].dest_rel.as_deref().unwrap_or("");
    assert!(
        dest_rel.starts_with("beabadoobee/"),
        "management destination must stay under `beabadoobee/`, got `{dest_rel}`"
    );
}

#[tokio::test]
async fn import_multitrack_upgrade_adopts_existing_artist_casing() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::import::{
        DownloadImport, ImportOrigin, ImportSource, SidecarSource,
    };
    use droppedneedle_library::management::settings as lm;

    let h = AncestorImportHarness::start("ancestor-multitrack-upgrade").await;
    // Allow `scans/*.jpg` sidecars in the root's profile so `Scans/front.jpg`
    // is moved during import and adopts the existing lowercase `scans/` folder.
    let mut lm_settings = h.setup.settings.store().get::<LibraryManagement>().unwrap();
    lm_settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
    for profile in &mut lm_settings.profiles {
        if profile.id == lm::PICARD_ORGANIZER_PROFILE_ID {
            profile
                .organization
                .sidecar_patterns
                .push("scans/*.jpg".to_owned());
        }
    }
    h.setup.settings.store().save_blocking(lm_settings).unwrap();

    h.seed_music_fixture("beabadoobee/Loveworm/01 Disappear.mp3", "mp3_full_01.mp3");
    h.seed_music_fixture("beabadoobee/Loveworm/02 1999.mp3", "mp3_full_01.mp3");
    std::fs::create_dir_all(h.music.join("beabadoobee/Loveworm/scans")).unwrap();
    h.rescan().await;

    let old_ids: Vec<String> = h
        .setup
        .db
        .read_blocking("test.old_ids", |conn| {
            let mut stmt =
                conn.prepare("SELECT id FROM local_tracks ORDER BY relative_path ASC")?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, droppedneedle_kernel::db::DbError>(rows)
        })
        .unwrap();
    assert_eq!(old_ids.len(), 2);

    let in1 = h.stage_incoming_fixture("upgrade/01 Disappear.flac", "flac_full_01.flac");
    let in2 = h.stage_incoming_fixture("upgrade/02 1999.flac", "flac_full_02.flac");
    let sidecar_path = h.incoming.join("upgrade/Scans/front.jpg");
    std::fs::create_dir_all(sidecar_path.parent().unwrap()).unwrap();
    std::fs::write(&sidecar_path, b"jpg-bytes").unwrap();

    let mut release = AncestorImportHarness::release(
        "22222222-2222-4222-8222-222222222223",
        "33333333-3333-4333-8333-333333333334",
        "Beabadoobee",
        "Loveworm",
        "2019-04-26",
        &[
            (
                "44444444-4444-4444-8444-444444444451",
                "55555555-5555-4555-8555-555555555561",
                "Disappear",
            ),
            (
                "44444444-4444-4444-8444-444444444452",
                "55555555-5555-4555-8555-555555555562",
                "1999",
            ),
        ],
    );
    release.date = None;
    let imports = h.setup.imports.clone();
    let import_req = DownloadImport {
        task_id: "t-upgrade".to_owned(),
        origin: ImportOrigin::Download,
        staging: None,
        release,
        files: vec![
            ImportSource {
                path: in1,
                track: 0,
                replaces: vec![old_ids[0].clone()],
                set_aside: false,
            },
            ImportSource {
                path: in2,
                track: 1,
                replaces: vec![old_ids[1].clone()],
                set_aside: false,
            },
        ],
        extras: Vec::new(),
        actor: Some("admin".to_owned()),
        holders: Vec::new(),
        require_tag_write: false,
    };
    let sidecars = vec![SidecarSource {
        path: sidecar_path,
        rel: "Scans/front.jpg".to_owned(),
    }];
    let receipt = tokio::task::spawn_blocking(move || {
        imports.import_with_sidecars(
            &import_req,
            None,
            &|path| std::fs::File::open(path),
            &sidecars,
        )
    })
    .await
    .unwrap()
    .expect("in-place multi-track upgrade must adopt existing lowercase artist folder");

    assert!(receipt.skipped.is_empty(), "skipped: {:?}", receipt.skipped);
    assert!(receipt.blocked.is_empty(), "blocked: {:?}", receipt.blocked);
    assert_eq!(receipt.paths.len(), 2);
    for path in &receipt.paths {
        let rel = path
            .strip_prefix(&h.music)
            .expect("inside music root")
            .to_string_lossy()
            .into_owned();
        assert!(
            rel.starts_with("beabadoobee/Loveworm/"),
            "upgraded track must adopt `beabadoobee/Loveworm/`, got `{rel}`"
        );
    }
    let adopted_sidecar = h.music.join("beabadoobee/Loveworm/scans/front.jpg");
    assert!(
        adopted_sidecar.is_file(),
        "sidecar must adopt existing lowercase `scans/` folder at {}",
        adopted_sidecar.display()
    );
    assert!(
        !h.music.join("beabadoobee/Loveworm/Scans").exists()
            || publish::paths::same_file(
                &h.music.join("beabadoobee/Loveworm/scans"),
                &h.music.join("beabadoobee/Loveworm/Scans"),
            ),
        "must not create duplicate capitalized `Scans/` folder"
    );
}

#[tokio::test]
async fn import_new_nested_artist_and_album_folders_succeed() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let h = AncestorImportHarness::start("ancestor-new-nested").await;
    let incoming = h.stage_incoming_fixture("fresh/01 First.flac", "flac_full_01.flac");
    let release = AncestorImportHarness::release(
        "22222222-2222-4222-8222-222222222224",
        "33333333-3333-4333-8333-333333333335",
        "BrandNewArtist",
        "BrandNewAlbum",
        "2024-01-01",
        &[(
            "44444444-4444-4444-8444-444444444461",
            "55555555-5555-4555-8555-555555555571",
            "First",
        )],
    );
    let imports = h.setup.imports.clone();
    let import_req = DownloadImport {
        task_id: "t-fresh".to_owned(),
        origin: ImportOrigin::Download,
        staging: None,
        release,
        files: vec![ImportSource {
            path: incoming,
            track: 0,
            replaces: Vec::new(),
            set_aside: false,
        }],
        extras: Vec::new(),
        actor: Some("admin".to_owned()),
        holders: Vec::new(),
        require_tag_write: false,
    };
    let receipt =
        tokio::task::spawn_blocking(move || imports.import_download_joined(&import_req, None))
            .await
            .unwrap()
            .expect("brand-new nested folders must import cleanly");

    assert!(receipt.skipped.is_empty(), "skipped: {:?}", receipt.skipped);
    assert_eq!(receipt.paths.len(), 1);
    let rel = receipt.paths[0]
        .strip_prefix(&h.music)
        .expect("inside music root")
        .to_string_lossy()
        .into_owned();
    assert!(
        rel.starts_with("BrandNewArtist/"),
        "expected `BrandNewArtist/`, got `{rel}`"
    );
}

#[tokio::test]
async fn import_with_ambiguous_twin_ancestors_is_held_occupied_before_staging() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let h = AncestorImportHarness::start("ancestor-ambiguous-twins").await;
    let lower = h.music.join("beabadoobee");
    let upper = h.music.join("BEABADOOBEE");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&upper).unwrap();
    if publish::paths::same_file(&lower, &upper) {
        return;
    }

    let incoming = h.stage_incoming_fixture("twins/01 Disappear.flac", "flac_full_01.flac");
    let release = AncestorImportHarness::release(
        "22222222-2222-4222-8222-222222222225",
        "33333333-3333-4333-8333-333333333336",
        "Beabadoobee",
        "Loveworm",
        "2019-04-26",
        &[(
            "44444444-4444-4444-8444-444444444471",
            "55555555-5555-4555-8555-555555555581",
            "Disappear",
        )],
    );
    let imports = h.setup.imports.clone();
    let import_req = DownloadImport {
        task_id: "t-twins".to_owned(),
        origin: ImportOrigin::Download,
        staging: None,
        release,
        files: vec![ImportSource {
            path: incoming,
            track: 0,
            replaces: Vec::new(),
            set_aside: false,
        }],
        extras: Vec::new(),
        actor: Some("admin".to_owned()),
        holders: Vec::new(),
        require_tag_write: false,
    };
    let receipt = tokio::task::spawn_blocking(move || imports.import_download_joined(&import_req, None))
        .await
        .unwrap()
        .expect("ambiguous twins must be caught before staging as skipped, not Err(Occupied/LibraryChanged)");

    assert!(receipt.paths.is_empty(), "nothing should be placed");
    assert!(
        receipt.bundle_id.is_empty(),
        "must stop before staging/publishing a bundle"
    );
    assert_eq!(
        receipt.skipped.len(),
        1,
        "track must be reported as skipped (TargetOccupied): {:?}",
        receipt.skipped
    );
}

/// Current `local_tracks.stat_revision` for `track_id` in the fixture DB.
fn db_stat_rev(fix: &Fixture, track_id: &str) -> String {
    open_db(fix)
        .query_row(
            "SELECT stat_revision FROM local_tracks WHERE id = ?1",
            [track_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// Sync a catalog track's exact `stat_revision`, `stat_revision_kind`, size,
/// and mtime to the fixture file currently on disk and return the exact revision.
fn sync_track_disk_stat(fix: &Fixture, conn: &Connection, track_id: &str, rel: &str) -> String {
    let path = fix.sandbox.resolve("music", rel).unwrap();
    let stat = publish::paths::FileStat::read(&path).unwrap();
    let rev = droppedneedle_library::scan::exact_stat_revision(stat.size, stat.mtime_ns);
    conn.execute(
        "UPDATE local_tracks SET file_size_bytes = ?2, file_mtime_ns = ?3, \
         stat_revision = ?4, stat_revision_kind = 'exact' WHERE id = ?1",
        rusqlite::params![track_id, stat.size as i64, stat.mtime_ns, rev],
    )
    .unwrap();
    rev
}

/// Seed measured loudness, ONNX sound analysis, and curated sound tags for
/// `track_id` keyed at `stat_rev`.
fn seed_loudness_and_sound_at(conn: &Connection, track_id: &str, stat_rev: &str) {
    conn.execute(
        "INSERT OR REPLACE INTO library_loudness_measurements \
         (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version) \
         VALUES (?1, ?2, 'measured', 0.5, X'00', 1000, ?3)",
        rusqlite::params![
            track_id,
            stat_rev,
            droppedneedle_library::loudness::MEASURE_VERSION
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO library_sound_analyses \
         (local_track_id, analysis_version, stat_revision, model, outcome, \
          vector, tags, analysed_seconds, analysed_at) \
         VALUES (?1, 1, ?2, 'test-model', 'analysed', \
                 zeroblob(800), zeroblob(50), 180.0, 1000)",
        rusqlite::params![track_id, stat_rev],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO library_track_sound_tags \
         (local_track_id, analysis_version, tag_slug, score, stat_revision) \
         VALUES (?1, 1, 'chill', 200, ?2)",
        rusqlite::params![track_id, stat_rev],
    )
    .unwrap();
}

#[test]
fn pure_move_over_external_edit_invalidates_stat_skips_carry_forward_and_preserves_watcher() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    let fix = fixture("pure-move-over-ext-edit");
    let _fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let conn = open_db(&fix);
    let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
    seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);

    let db = restart(&fix);
    let watcher_sync = WatcherSync::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let music_dir = fix.dir.join("music");
    let registry = RootRegistry::new(
        vec![LibraryRoot {
            id: "music".to_owned(),
            path: music_dir.clone(),
            policy: EffectivePolicy::Automatic,
            rules: Vec::new(),
        }],
        true,
        "rev-1",
    );
    let scan_store = std::sync::Arc::new(SqliteScanStore::new(
        db.clone(),
        std::sync::Arc::new(SystemClock),
    ));
    let pool = BlockingPool::new(1);
    let root_activity = RootActivityGate::new();
    let mut watcher_state = WatcherState::new();
    let settings = WatcherSettings {
        enabled: true,
        poll_interval_seconds: 1.0,
        batch_window_seconds: 0.0,
    };
    let mut root_dirs = std::collections::HashMap::new();
    root_dirs.insert("music".to_owned(), music_dir.clone());
    let stop = CancellationToken::new();

    runtime.block_on(async {
        let initial = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(initial, WatcherAction::Idle { .. }));
    });

    // External tool replaces staging/a.flac with different bytes B (S2 != S1)
    // without running a scan; DB still holds S1 and bytes-A analyses.
    let fp_b = write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac");
    let mut move_item = plan_item(
        "track-a",
        "staging/a.flac",
        "moved/a.flac",
        fp_b,
        PlanKind::Move,
    );
    move_item.managed_updates = TagUpdates::new();
    move_item.capabilities = vec![Capability::SameRootMove];
    move_item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
    let bundle = plan_bundle("bundle-move-over-ext", vec![move_item]);
    let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
    let (sealed, live) = seal(&bundle);

    let publisher = Publisher::new_synced(
        fix.sandbox.clone(),
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
        watcher_sync.clone(),
        std::sync::Arc::new(NoopTrackRetargeter),
    );
    assert_eq!(
        publisher.publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );

    let (stat_rev, stat_kind): (String, String) = conn
        .query_row(
            "SELECT stat_revision, stat_revision_kind FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        stat_rev, "",
        "pure move over externally edited source must invalidate stat_revision to empty"
    );
    assert_eq!(stat_kind, "exact");

    let loud_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sound_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let tag_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_track_sound_tags WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        loud_rev, rev_s1,
        "bytes-A loudness must NOT be carried forward onto bytes B"
    );
    assert_eq!(
        sound_rev, rev_s1,
        "bytes-A sound analysis must NOT be carried forward onto bytes B"
    );
    assert_eq!(
        tag_rev, rev_s1,
        "bytes-A curated sound tags must NOT be carried forward onto bytes B"
    );

    runtime.block_on(async {
        let after = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(after, WatcherAction::Due | WatcherAction::Batching { .. }),
            "pure move over externally edited source must NOT suppress watcher, got {after:?}"
        );
    });
}

#[test]
fn from_match_tag_edit_over_external_edit_invalidates_stat_clears_placed_stat_and_skips_carry_forward()
 {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    let fix = fixture("from-match-over-ext-edit");
    let _fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let conn = open_db(&fix);
    let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
    seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);

    let db = restart(&fix);
    let watcher_sync = WatcherSync::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let music_dir = fix.dir.join("music");
    let registry = RootRegistry::new(
        vec![LibraryRoot {
            id: "music".to_owned(),
            path: music_dir.clone(),
            policy: EffectivePolicy::Automatic,
            rules: Vec::new(),
        }],
        true,
        "rev-1",
    );
    let scan_store = std::sync::Arc::new(SqliteScanStore::new(
        db.clone(),
        std::sync::Arc::new(SystemClock),
    ));
    let pool = BlockingPool::new(1);
    let root_activity = RootActivityGate::new();
    let mut watcher_state = WatcherState::new();
    let settings = WatcherSettings {
        enabled: true,
        poll_interval_seconds: 1.0,
        batch_window_seconds: 0.0,
    };
    let mut root_dirs = std::collections::HashMap::new();
    root_dirs.insert("music".to_owned(), music_dir.clone());
    let stop = CancellationToken::new();

    runtime.block_on(async {
        let initial = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(initial, WatcherAction::Idle { .. }));
    });

    // External tool replaces staging/a.flac with bytes B (S2 != S1).
    let fp_b = write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac");
    let mut updates = TagUpdates::new();
    updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["From Match Over External Edit".to_owned()],
    );
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp_b,
        PlanKind::SamePath,
    );
    item.capabilities = vec![Capability::Metadata];
    item.managed_updates = updates;
    item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
    let bundle = PlanBundle {
        id: "bundle-fm-over-ext".to_owned(),
        items: vec![item],
        profile_revision: 7,
        naming_revision: 3,
        policy_revision: 5,
        put_back: None,
        added: None,
        removal: None,
        from_match: true,
        commit_as_undone: false,
    };
    let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
    let (sealed, live) = seal(&bundle);

    let publisher = Publisher::new_synced(
        fix.sandbox.clone(),
        db.clone(),
        FixedSpace(u64::MAX),
        jobs(&db),
        std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
        blobs(&fix),
        watcher_sync.clone(),
        std::sync::Arc::new(NoopTrackRetargeter),
    );
    assert_eq!(
        publisher.publish(&sealed, &live, &docs).unwrap(),
        PublishOutcome::Committed
    );

    let (stat_rev, stat_kind): (String, String) = conn
        .query_row(
            "SELECT stat_revision, stat_revision_kind FROM local_tracks WHERE id = 'track-a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        stat_rev, "",
        "from_match write over externally edited source must invalidate stat_revision"
    );
    assert_eq!(stat_kind, "exact");

    let written_stat: Option<String> = conn
        .query_row(
            "SELECT written_stat_revision FROM library_track_management_state \
             WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        written_stat, None,
        "from_match write over externally edited source must NOT stamp written_stat_revision"
    );

    let loud_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let sound_rev: String = conn
        .query_row(
            "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(loud_rev, rev_s1);
    assert_eq!(sound_rev, rev_s1);

    runtime.block_on(async {
        let after = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(after, WatcherAction::Due | WatcherAction::Batching { .. }),
            "from_match write over externally edited source must NOT suppress watcher, got {after:?}"
        );
    });
}

/// Set a file's mtime to exact unix nanoseconds so coarse-FS `S3 == S1`
/// collisions are deterministic across filesystems.
fn set_file_mtime_ns(path: &std::path::Path, mtime_ns: i64) {
    let target = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(mtime_ns.max(0) as u64);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(target)
        .unwrap();
}

#[test]
fn cover_only_undo_baseline_restore_manual_tag_and_adopted_freshness_invariants() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::publish::planner::GeneratedOutput;
    use droppedneedle_library::publish::session::PreviewItemInput;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1) Cover-only bundle (`SamePath`, empty `managed_updates`, `outputs` with
    //    artwork): clean source (S2 == S1) advances stat + carries forward +
    //    patches watcher; externally edited source (S2 != S1) fails closed.
    for externally_edited in [false, true] {
        let fix = fixture(if externally_edited {
            "cover-only-ext-edit"
        } else {
            "cover-only-clean"
        });
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);
        let db = restart(&fix);
        let watcher_sync = WatcherSync::new();
        let music_dir = fix.dir.join("music");
        let registry = RootRegistry::new(
            vec![LibraryRoot {
                id: "music".to_owned(),
                path: music_dir.clone(),
                policy: EffectivePolicy::Automatic,
                rules: Vec::new(),
            }],
            true,
            "rev-1",
        );
        let scan_store = std::sync::Arc::new(SqliteScanStore::new(
            db.clone(),
            std::sync::Arc::new(SystemClock),
        ));
        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let mut watcher_state = WatcherState::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let root_dirs = std::collections::HashMap::from([("music".to_owned(), music_dir.clone())]);
        let stop = CancellationToken::new();
        runtime.block_on(async {
            let init = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                &watcher_sync,
                &root_activity,
                100.0,
                &stop,
            )
            .await;
            assert!(matches!(init, WatcherAction::Idle { .. }));
        });

        let cover_bytes = b"\xff\xd8\xff\xe0test-cover-jpeg".as_slice();
        let cover_sha = sha256_hex(cover_bytes);
        blobs(&fix)
            .keep(
                &db,
                Lane::Background,
                "test.cover_blob",
                &[cover_bytes],
                |tx, _| {
                    SnapshotStore::new(tx).add_ref(&cover_sha, BlobOwner::Preview, "cover-preview")
                },
            )
            .unwrap();

        let fp_live = if externally_edited {
            write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac")
        } else {
            fp_a
        };
        let mut item = plan_item(
            "track-a",
            "staging/a.flac",
            "staging/a.flac",
            fp_live,
            PlanKind::SamePath,
        );
        item.managed_updates = TagUpdates::new();
        item.capabilities = vec![Capability::Artwork];
        item.outputs = vec![GeneratedOutput {
            dest_root: "music".to_owned(),
            dest_rel: "staging/cover.jpg".to_owned(),
            sha256: cover_sha,
            size: cover_bytes.len() as u64,
            kind: OutputKind::Artwork,
            replaces: None,
            put_back: false,
        }];
        item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
        let bundle = plan_bundle("bundle-cover-only", vec![item]);
        let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
        let (sealed, live) = seal(&bundle);
        let publisher = Publisher::new_synced(
            fix.sandbox.clone(),
            db.clone(),
            FixedSpace(u64::MAX),
            jobs(&db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            blobs(&fix),
            watcher_sync.clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        assert_eq!(
            publisher.publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        let rev_after: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let loud_rev: String = conn
            .query_row(
                "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sound_rev: String = conn
            .query_row(
                "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let tag_rev: String = conn
            .query_row(
                "SELECT stat_revision FROM library_track_sound_tags WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        let after_watcher = runtime.block_on(poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        ));
        if externally_edited {
            assert_eq!(rev_after, "");
            assert_eq!(loud_rev, rev_s1);
            assert_eq!(sound_rev, rev_s1);
            assert_eq!(tag_rev, rev_s1);
            assert!(
                matches!(
                    after_watcher,
                    WatcherAction::Due | WatcherAction::Batching { .. }
                ),
                "cover-only over edited audio must not suppress watcher, got {after_watcher:?}"
            );
        } else {
            assert!(!rev_after.is_empty());
            assert_eq!(loud_rev, rev_after);
            assert_eq!(sound_rev, rev_after);
            assert_eq!(tag_rev, rev_after);
            assert!(
                matches!(after_watcher, WatcherAction::Idle { .. }),
                "clean cover-only must patch watcher, got {after_watcher:?}"
            );
        }
    }

    // 2) Clean pure-move Undo & Baseline Restore stay fast (`dirty` empty,
    //    `stat_revision` synced); pure-move Undo / Baseline Restore over an
    //    externally edited file (`S2 != S1`) fail closed (`stat_revision = ""`,
    //    `dirty` marked, scan woken).
    {
        let fix = fixture("undo-and-baseline-freshness");
        let _fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev0 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev0);
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            library.dirty.clear(&["music".to_owned()]);

            // Clean pure move -> moved/a.flac.
            let preview = library
                .publishing
                .plan_preview(
                    PlanKind::Move,
                    "album",
                    vec![PreviewItemInput {
                        root_id: "music".to_owned(),
                        rel_path: "staging/a.flac".to_owned(),
                        dest_rel: Some("moved/a.flac".to_owned()),
                        managed_updates: BTreeMap::new(),
                    }],
                )
                .unwrap();
            let applied = library
                .publishing
                .apply_preview(&preview.token, None)
                .unwrap();
            assert_eq!(applied.outcome, PublishOutcome::Committed);
            assert!(library.dirty.is_empty());

            // Clean pure-move Undo -> staging/a.flac stays fast (dirty empty).
            let undone = library
                .publishing
                .undo_bundle(&applied.bundle_id, None)
                .unwrap();
            assert_eq!(undone.outcome, PublishOutcome::Committed);
            assert!(
                library.dirty.is_empty(),
                "clean pure-move Undo must not mark root dirty"
            );
            let rev_after_undo: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!rev_after_undo.is_empty());

            // Move again -> moved_undo_ext/a.flac, shift mtime (S2 != S1),
            // then pure-move Undo -> fails closed and wakes scan.
            let preview_u2 = library
                .publishing
                .plan_preview(
                    PlanKind::Move,
                    "album",
                    vec![PreviewItemInput {
                        root_id: "music".to_owned(),
                        rel_path: "staging/a.flac".to_owned(),
                        dest_rel: Some("moved_undo_ext/a.flac".to_owned()),
                        managed_updates: BTreeMap::new(),
                    }],
                )
                .unwrap();
            let applied_u2 = library
                .publishing
                .apply_preview(&preview_u2.token, None)
                .unwrap();
            let u2_path = fix.sandbox.resolve("music", "moved_undo_ext/a.flac").unwrap();
            let u2_stat = publish::paths::FileStat::read(&u2_path).unwrap();
            set_file_mtime_ns(&u2_path, u2_stat.mtime_ns + 5_000_000_000);
            let scan_before_u2 = library.wakeups.revision("scan");
            let undone_u2 = library
                .publishing
                .undo_bundle(&applied_u2.bundle_id, None)
                .unwrap();
            assert_eq!(undone_u2.outcome, PublishOutcome::Committed);
            let rev_after_u2_undo: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                rev_after_u2_undo, "",
                "pure-move Undo over S2 != S1 must invalidate stat_revision"
            );
            assert!(
                library.dirty.list().contains(&"music".to_owned()),
                "unsynced Undo must mark root dirty"
            );
            assert!(library.wakeups.revision("scan") > scan_before_u2);
            // Re-sync track-a to disk (emulating the woken scan) before
            // testing clean vs edited Baseline Restore.
            let resynced = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
            seed_loudness_and_sound_at(&conn, "track-a", &resynced);
            library.dirty.clear(&["music".to_owned()]);

            // Clean pure-move Baseline Restore -> staging/a.flac also stays fast.
            let preview_b = library
                .publishing
                .plan_preview(
                    PlanKind::Move,
                    "album",
                    vec![PreviewItemInput {
                        root_id: "music".to_owned(),
                        rel_path: "staging/a.flac".to_owned(),
                        dest_rel: Some("moved_clean/a.flac".to_owned()),
                        managed_updates: BTreeMap::new(),
                    }],
                )
                .unwrap();
            library
                .publishing
                .apply_preview(&preview_b.token, None)
                .unwrap();
            let clean_restored = library
                .publishing
                .baseline_restore(&["track-a".to_owned()])
                .unwrap();
            assert_eq!(clean_restored.outcome, PublishOutcome::Committed);
            assert!(
                library.dirty.is_empty(),
                "clean pure-move Baseline Restore must not mark root dirty"
            );

            // Move again -> moved2/a.flac, then shift mtime (S2 != S1) before
            // Baseline Restore runs -> fails closed and wakes scan.
            let preview2 = library
                .publishing
                .plan_preview(
                    PlanKind::Move,
                    "album",
                    vec![PreviewItemInput {
                        root_id: "music".to_owned(),
                        rel_path: "staging/a.flac".to_owned(),
                        dest_rel: Some("moved2/a.flac".to_owned()),
                        managed_updates: BTreeMap::new(),
                    }],
                )
                .unwrap();
            library
                .publishing
                .apply_preview(&preview2.token, None)
                .unwrap();
            let rev_before_ext: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let moved2_path = fix.sandbox.resolve("music", "moved2/a.flac").unwrap();
            let cur_stat = publish::paths::FileStat::read(&moved2_path).unwrap();
            set_file_mtime_ns(&moved2_path, cur_stat.mtime_ns + 5_000_000_000);
            let scan_before = library.wakeups.revision("scan");
            let restored = library
                .publishing
                .baseline_restore(&["track-a".to_owned()])
                .unwrap();
            assert_eq!(restored.outcome, PublishOutcome::Committed);
            let rev_after_restore: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                rev_after_restore, "",
                "pure-move Baseline Restore over S2 != S1 must invalidate stat_revision"
            );
            let loud_rev: String = conn
                .query_row(
                    "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(loud_rev, rev_before_ext);
            assert!(
                library.dirty.list().contains(&"music".to_owned()),
                "unsynced Baseline Restore must mark root dirty"
            );
            assert!(library.wakeups.revision("scan") > scan_before);
        });
    }

    // 3) Manual tag edit (`from_match = false`) on a clean file (`S2 == S1`,
    //    `S3 != S1`) preserves `Keep` (`stat_revision == S1`), skips carry-forward,
    //    skips watcher, and marks root dirty.
    {
        let fix = fixture("manual-tag-keep");
        let _fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            library.dirty.clear(&["music".to_owned()]);
            let preview = library
                .publishing
                .plan_preview(
                    PlanKind::SamePath,
                    "album",
                    vec![PreviewItemInput {
                        root_id: "music".to_owned(),
                        rel_path: "staging/a.flac".to_owned(),
                        dest_rel: None,
                        managed_updates: BTreeMap::from([(
                            "title".to_owned(),
                            vec!["A Much Longer Manual Title Changing File Size".to_owned()],
                        )]),
                    }],
                )
                .unwrap();
            let applied = library
                .publishing
                .apply_preview(&preview.token, None)
                .unwrap();
            assert_eq!(applied.outcome, PublishOutcome::Committed);
            let rev_after: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                rev_after, rev_s1,
                "clean manual tag edit with S3 != S1 preserves Keep (stat_revision == S1)"
            );
            assert!(library.dirty.list().contains(&"music".to_owned()));
        });
    }

    // 4) Adopted import (`MgmtState::Imported`) with tag edits indexes fresh
    //    and STILL patches watcher digests (`Idle`).
    runtime.block_on(async {
        use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
        use droppedneedle_library::scan::pool::BlockingPool;
        use droppedneedle_library::scan::watcher::{
            WatcherAction, WatcherSettings, WatcherState, poll_once,
        };
        use droppedneedle_library::wiring::RootActivityGate;

        let h = AncestorImportHarness::start("adopted-import-watcher-patch").await;
        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let stop = CancellationToken::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let registry = h.setup.core.live_registry();
        let root_dirs = registry.root_paths();
        let mut watcher_state = WatcherState::new();
        let init = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(init, WatcherAction::Idle { .. }));

        let incoming = h.stage_incoming_fixture("adopt/01 Track.flac", "flac_full_01.flac");
        let release = AncestorImportHarness::release(
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1",
            "AdoptArtist",
            "AdoptAlbum",
            "2024-01-01",
            &[(
                "cccccccc-cccc-4ccc-8ccc-ccccccccccc1",
                "dddddddd-dddd-4ddd-8ddd-ddddddddddd1",
                "Retagged Imported Title",
            )],
        );
        let imports = h.setup.imports.clone();
        let req = DownloadImport {
            task_id: "t-adopt-watcher".to_owned(),
            origin: ImportOrigin::Download,
            staging: None,
            release,
            files: vec![ImportSource {
                path: incoming,
                track: 0,
                replaces: Vec::new(),
                set_aside: false,
            }],
            extras: Vec::new(),
            actor: Some("admin".to_owned()),
            holders: Vec::new(),
            require_tag_write: true,
        };
        let receipt =
            tokio::task::spawn_blocking(move || imports.import_download_joined(&req, None))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(receipt.paths.len(), 1);
        let after = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(after, WatcherAction::Idle { .. }),
            "adopted import with tag edits must patch watcher, got {after:?}"
        );
    });
}

#[tokio::test]
async fn mixed_ten_track_bundle_syncs_clean_siblings_and_rescans_only_edited_track() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    for is_from_match_tag_edit in [false, true] {
        let tag = if is_from_match_tag_edit {
            "mixed-10-from-match"
        } else {
            "mixed-10-pure-move"
        };
        let h = AncestorImportHarness::start(tag).await;
        for idx in 1..=10 {
            h.seed_music_fixture(
                &format!("Artist/Album/{idx:02} Track.flac"),
                "management_full.flac",
            );
        }
        h.rescan().await;

        let tracks: Vec<(String, String, String, String)> = h
            .setup
            .db
            .read_blocking("test.mixed_tracks", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, local_album_id, relative_path, stat_revision \
                     FROM local_tracks ORDER BY relative_path ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(rows)
            })
            .unwrap();
        assert_eq!(tracks.len(), 10);
        let album_id = tracks[0].1.clone();

        // Seed identity + matching loudness/sound/curated tags for all 10 tracks,
        // and clear the initial scan's identify offer so we can verify the
        // post-publish rescan queues identification on the original album.
        h.setup
            .db
            .write_blocking(Lane::Background, "test.seed_mixed_10", |tx| {
                tx.execute("DELETE FROM library_identify_jobs", [])?;
                tx.execute(
                    "INSERT OR REPLACE INTO local_album_external_identities \
                     (local_album_id, provider, release_group_mbid, release_mbid, \
                      decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rg-mixed', 'rel-mixed', 'manual', 0, 9)",
                    [&album_id],
                )?;
                for (id, _, _, rev) in &tracks {
                    tx.execute(
                        "INSERT OR REPLACE INTO local_track_external_identities \
                         (local_track_id, provider, recording_mbid, release_mbid, \
                          release_track_mbid, decision_source, selected_at, row_revision) \
                         VALUES (?1, 'musicbrainz', 'rec-mixed', 'rel-mixed', 'rt-mixed', \
                                 'manual', 0, 4)",
                        [id],
                    )?;
                    seed_loudness_and_sound_at(tx, id, rev);
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();

        // Establish watcher baseline before the external edit.
        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let stop = CancellationToken::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let registry = h.setup.core.live_registry();
        let root_dirs = registry.root_paths();
        let mut watcher_state = WatcherState::new();
        let init = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(init, WatcherAction::Idle { .. }));

        // Externally replace ONLY track #10 with different bytes B (S2 != S1).
        let t10_rel = &tracks[9].2;
        std::fs::copy(
            fixtures_dir().join("flac_full_02.flac"),
            h.music.join(t10_rel),
        )
        .unwrap();

        // Build and publish a 10-track bundle (pure move or from_match tag edit).
        let mut items = Vec::with_capacity(10);
        let mut docs = BTreeMap::new();
        for (idx, (id, _, rel, rev)) in tracks.iter().enumerate() {
            let abs = h.music.join(rel);
            let bytes = std::fs::read(&abs).unwrap();
            let stat = publish::paths::FileStat::read(&abs).unwrap();
            let fp = FileFingerprint {
                size: stat.size,
                sha256: sha256_hex(&bytes),
                stat: Some(stat),
            };
            let dest_rel = if is_from_match_tag_edit {
                rel.clone()
            } else {
                format!("Moved/Album/{:02} Track.flac", idx + 1)
            };
            let mut updates = TagUpdates::new();
            let caps = if is_from_match_tag_edit {
                updates.insert(
                    TagTarget::Field(TagField::Album),
                    vec!["Synced Album Name".to_owned()],
                );
                updates.insert(
                    TagTarget::Field(TagField::AlbumArtist),
                    vec!["Alpha".to_owned()],
                );
                updates.insert(
                    TagTarget::Field(TagField::MusicBrainzReleaseId),
                    vec!["rel-mixed".to_owned()],
                );
                updates.insert(
                    TagTarget::Field(TagField::Title),
                    vec![format!("Track {:02}", idx + 1)],
                );
                vec![Capability::Metadata]
            } else {
                vec![Capability::SameRootMove]
            };
            let mut item = plan_item(
                id,
                rel,
                &dest_rel,
                fp,
                if is_from_match_tag_edit {
                    PlanKind::SamePath
                } else {
                    PlanKind::Move
                },
            );
            item.capabilities = caps;
            item.managed_updates = updates;
            item.identity = ReleaseIdentity {
                release_mbid: "rel-mixed".to_owned(),
                release_group_mbid: "rg-mixed".to_owned(),
                recording_mbid: "rec-mixed".to_owned(),
                release_track_mbid: "rt-mixed".to_owned(),
                album_identity_revision: 9,
                mapping_revision: 4,
            };
            item.sealed = Some(SealedRow {
                album_id: album_id.clone(),
                stat_revision: rev.clone(),
                album_release_group_mbid: "rg-mixed".to_owned(),
                album_release_mbid: Some("rel-mixed".to_owned()),
                recording_mbid: Some("rec-mixed".to_owned()),
                release_track_mbid: Some("rt-mixed".to_owned()),
            });
            items.push(item);
            docs.insert(id.clone(), TagDocument::empty());
        }
        let bundle = PlanBundle {
            id: format!("bundle-{tag}"),
            items,
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: is_from_match_tag_edit,
            commit_as_undone: false,
        };
        let (sealed, live) = seal(&bundle);
        let sandbox = Sandbox::new(vec![Root::library("music", h.music.clone())]).unwrap();
        let publisher = Publisher::new_synced(
            sandbox,
            h.setup.db.clone(),
            FixedSpace(u64::MAX),
            jobs(&h.setup.db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            BlobStore::new(UndoDir::new(h.music.parent().unwrap().join("undo-mixed"))),
            h.setup.core.watcher_sync().clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        assert_eq!(
            publisher.publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        // Verify t1..t9 stayed synced & carried forward; t10 invalidated & NOT carried forward.
        h.setup
            .db
            .read_blocking("test.verify_mixed_10", |conn| {
                for (idx, (id, _, _, old_rev)) in tracks.iter().enumerate() {
                    let (stat_rev, stat_kind): (String, String) = conn.query_row(
                        "SELECT stat_revision, stat_revision_kind FROM local_tracks WHERE id = ?1",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    let written_stat: Option<String> = conn.query_row(
                        "SELECT written_stat_revision FROM library_track_management_state \
                         WHERE local_track_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let loud_rev: String = conn.query_row(
                        "SELECT stat_revision FROM library_loudness_measurements \
                         WHERE local_track_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let sound_rev: String = conn.query_row(
                        "SELECT stat_revision FROM library_sound_analyses \
                         WHERE local_track_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    let tag_rev: String = conn.query_row(
                        "SELECT stat_revision FROM library_track_sound_tags \
                         WHERE local_track_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    if idx < 9 {
                        assert!(!stat_rev.is_empty(), "clean sibling #{idx} must sync stat");
                        assert_eq!(stat_kind, "exact");
                        assert_eq!(loud_rev, stat_rev);
                        assert_eq!(sound_rev, stat_rev);
                        assert_eq!(tag_rev, stat_rev);
                        if is_from_match_tag_edit {
                            assert_eq!(written_stat.as_deref(), Some(stat_rev.as_str()));
                        } else {
                            assert_eq!(written_stat, None);
                        }
                    } else {
                        assert_eq!(stat_rev, "", "externally edited #10 must invalidate stat");
                        assert_eq!(stat_kind, "exact");
                        assert_eq!(written_stat, None);
                        assert_eq!(loud_rev, *old_rev);
                        assert_eq!(sound_rev, *old_rev);
                        assert_eq!(tag_rev, *old_rev);
                    }
                }
                if is_from_match_tag_edit {
                    let (album_title, grouping_key): (String, String) = conn.query_row(
                        "SELECT title, grouping_key FROM local_albums WHERE id = ?1",
                        [&album_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    assert_eq!(
                        album_title, "Synced Album Name",
                        "from_match bundle must sync local_albums.title inline even with 1 externally edited track"
                    );
                    assert_eq!(
                        grouping_key, "mbid:rel-mixed",
                        "from_match bundle must sync local_albums.grouping_key inline so rescan does not split the album"
                    );
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();

        // Loudness & sound DUE must ignore t10 while stat_revision == "".
        assert!(
            !h.setup.loudness.files_due().unwrap(),
            "loudness::DUE must ignore invalidated stat_revision == ''"
        );
        {
            use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
            use droppedneedle_library::sound::{
                EMBEDDING, PACE, SoundEngine, Sweep as SoundSweep, TAG_COUNT, TrackSound,
                Unanalysed,
            };
            use std::time::Instant;

            struct StubEngine;
            impl SoundEngine for StubEngine {
                fn ensure_loaded(&mut self) -> Result<(), String> {
                    Ok(())
                }
                fn unload(&mut self) {}
                fn analyse_file(
                    &self,
                    _file: droppedneedle_library::tags::TrackFile<'_>,
                    _deadline: Instant,
                    _stop: &dyn Fn() -> bool,
                ) -> Result<TrackSound, Unanalysed> {
                    let mut vector = vec![0.0f32; EMBEDDING];
                    vector[0] = 1.0;
                    Ok(TrackSound {
                        vector,
                        tags: vec![10u8; TAG_COUNT],
                        patches: 1,
                        seconds: 10.0,
                    })
                }
            }

            h.setup
                .settings
                .store()
                .save_blocking(SoundAnalysisSettings {
                    sound_analysis_enabled: true,
                    sound_analysis_paused: false,
                })
                .unwrap();
            let mut sound_sweep = SoundSweep::default();
            let mut engine = StubEngine;
            let pre_scan_sound = h
                .setup
                .sound
                .pass(
                    &mut sound_sweep,
                    &mut engine,
                    &PACE,
                    &|| false,
                    &|| false,
                    &|_| true,
                )
                .unwrap();
            assert_eq!(
                pre_scan_sound.read, 0,
                "sound::DUE must ignore invalidated stat_revision == ''"
            );
            assert!(pre_scan_sound.finished);
        }

        // Watcher must NOT be patched on mixed bundle.
        let after_watcher = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(
                after_watcher,
                WatcherAction::Due | WatcherAction::Batching { .. }
            ),
            "mixed bundle with 1 unsynced track must not suppress watcher, got {after_watcher:?}"
        );

        // Follow-up incremental scan classifies t1..t9 as Unchanged (9) and ONLY t10 as Changed (1).
        h.rescan().await;
        let (unchanged, changed): (i64, i64) = h
            .setup
            .db
            .read_blocking("test.scan_counts", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT unchanged_count, changed_count FROM library_scan_runs \
                     ORDER BY rowid DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(unchanged, 9, "9 clean siblings must classify as Unchanged");
        assert_eq!(
            changed, 1,
            "ONLY externally edited #10 must classify as Changed"
        );
        if is_from_match_tag_edit {
            let (same_album_tracks, total_albums, album_identify_jobs, total_identify_jobs): (
                i64,
                i64,
                i64,
                i64,
            ) = h
                .setup
                .db
                .read_blocking("test.verify_mixed_no_split", |conn| {
                    let same_album_tracks: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1",
                        [&album_id],
                        |r| r.get(0),
                    )?;
                    let total_albums: i64 =
                        conn.query_row("SELECT COUNT(*) FROM local_albums", [], |r| r.get(0))?;
                    let album_identify_jobs: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = ?1",
                        [&album_id],
                        |r| r.get(0),
                    )?;
                    let total_identify_jobs: i64 =
                        conn.query_row("SELECT COUNT(*) FROM library_identify_jobs", [], |r| {
                            r.get(0)
                        })?;
                    Ok::<_, droppedneedle_kernel::db::DbError>((
                        same_album_tracks,
                        total_albums,
                        album_identify_jobs,
                        total_identify_jobs,
                    ))
                })
                .unwrap();
            assert_eq!(
                same_album_tracks, 10,
                "all 10 tracks must remain on the original album_id after rescan"
            );
            assert_eq!(total_albums, 1, "rescan must not split off a second album");
            assert_eq!(
                album_identify_jobs, 1,
                "original album_id must be offered to identification for the externally edited track"
            );
            assert_eq!(total_identify_jobs, 1);
        }

        // Now that scan wrote S3 onto t10, loudness and sound re-measure ONLY t10 (1 track).
        assert!(
            h.setup.loudness.files_due().unwrap(),
            "after scan settles S3, loudness must see t10 due"
        );
        {
            use droppedneedle_library::loudness::{PACE as LOUD_PACE, Sweep as LoudSweep};
            use droppedneedle_library::sound::{
                EMBEDDING, PACE as SOUND_PACE, SoundEngine, Sweep as SoundSweep, TAG_COUNT,
                TrackSound, Unanalysed,
            };
            use std::time::Instant;

            struct StubEngine;
            impl SoundEngine for StubEngine {
                fn ensure_loaded(&mut self) -> Result<(), String> {
                    Ok(())
                }
                fn unload(&mut self) {}
                fn analyse_file(
                    &self,
                    _file: droppedneedle_library::tags::TrackFile<'_>,
                    _deadline: Instant,
                    _stop: &dyn Fn() -> bool,
                ) -> Result<TrackSound, Unanalysed> {
                    let mut vector = vec![0.0f32; EMBEDDING];
                    vector[0] = 1.0;
                    Ok(TrackSound {
                        vector,
                        tags: vec![10u8; TAG_COUNT],
                        patches: 1,
                        seconds: 10.0,
                    })
                }
            }

            let mut loud_sweep = LoudSweep::default();
            let loud_report = h
                .setup
                .loudness
                .pass(&mut loud_sweep, &LOUD_PACE, &|| false, &|_| true)
                .unwrap();
            assert_eq!(
                loud_report.decoded, 1,
                "loudness must re-measure ONLY track #10"
            );
            let mut sound_sweep = SoundSweep::default();
            let mut engine = StubEngine;
            let sound_report = h
                .setup
                .sound
                .pass(
                    &mut sound_sweep,
                    &mut engine,
                    &SOUND_PACE,
                    &|| false,
                    &|| false,
                    &|_| true,
                )
                .unwrap();
            assert_eq!(
                sound_report.read, 1,
                "sound analysis must re-analyse ONLY track #10"
            );
            assert_eq!(sound_report.kept, 1);
        }
    }
}

#[tokio::test]
async fn pure_move_of_folder_grouped_album_does_not_split_on_rescan() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_library::loudness::{PACE as LOUD_PACE, Sweep as LoudSweep};
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, poll_once,
    };
    use droppedneedle_library::sound::{
        EMBEDDING, PACE as SOUND_PACE, SoundEngine, Sweep as SoundSweep, TAG_COUNT, TrackSound,
        Unanalysed,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};
    use std::time::Instant;

    struct StubEngine;
    impl SoundEngine for StubEngine {
        fn ensure_loaded(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn unload(&mut self) {}
        fn analyse_file(
            &self,
            _file: droppedneedle_library::tags::TrackFile<'_>,
            _deadline: Instant,
            _stop: &dyn Fn() -> bool,
        ) -> Result<TrackSound, Unanalysed> {
            let mut vector = vec![0.0f32; EMBEDDING];
            vector[0] = 1.0;
            Ok(TrackSound {
                vector,
                tags: vec![10u8; TAG_COUNT],
                patches: 1,
                seconds: 10.0,
            })
        }
    }

    for mixed_stale in [true, false] {
        let tag = if mixed_stale {
            "pure-move-folder-grouped-mixed"
        } else {
            "pure-move-folder-grouped-clean"
        };
        let h = AncestorImportHarness::start(tag).await;
        for idx in 1..=10 {
            h.seed_music_fixture(
                &format!("Artist/Album/{idx:02} Track.flac"),
                "flac_no_tags.flac",
            );
        }
        h.rescan().await;

        let tracks: Vec<(String, String, String, String)> = h
            .setup
            .db
            .read_blocking("test.folder_grouped_tracks", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, local_album_id, relative_path, stat_revision \
                     FROM local_tracks ORDER BY relative_path ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(rows)
            })
            .unwrap();
        assert_eq!(tracks.len(), 10);
        let album_id = tracks[0].1.clone();
        let initial_key: String = h
            .setup
            .db
            .read_blocking("test.folder_grouped_key", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT grouping_key FROM local_albums WHERE id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert!(
            initial_key.contains('\0'),
            "untagged album must be folder-grouped, got {initial_key:?}"
        );

        // Mark track #1 as a joined track (`membership_locked = 1`) on an
        // unlocked automatic album, and seed loudness + sound on all 10 tracks.
        h.setup
            .db
            .write_blocking(Lane::Background, "test.seed_folder_grouped_id", |tx| {
                tx.execute(
                    "UPDATE local_tracks SET membership_source = 'manual', membership_locked = 1 \
                     WHERE id = ?1",
                    [&tracks[0].0],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO local_album_external_identities \
                     (local_album_id, provider, release_group_mbid, release_mbid, \
                      decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rg-fg', 'rel-fg', 'manual', 0, 9)",
                    [&album_id],
                )?;
                for (id, _, _, rev) in &tracks {
                    tx.execute(
                        "INSERT OR REPLACE INTO local_track_external_identities \
                         (local_track_id, provider, recording_mbid, release_mbid, \
                          release_track_mbid, decision_source, selected_at, row_revision) \
                         VALUES (?1, 'musicbrainz', 'rec-fg', 'rel-fg', 'rt-fg', 'manual', 0, 4)",
                        [id],
                    )?;
                    seed_loudness_and_sound_at(tx, id, rev);
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();
        h.setup
            .settings
            .store()
            .save_blocking(SoundAnalysisSettings {
                sound_analysis_enabled: true,
                sound_analysis_paused: false,
            })
            .unwrap();

        // Establish watcher baseline before the move / external edit.
        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let stop = CancellationToken::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let registry = h.setup.core.live_registry();
        let root_dirs = registry.root_paths();
        let mut watcher_state = WatcherState::new();
        let init = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(init, WatcherAction::Idle { .. }));

        if mixed_stale {
            let t10_path = h.music.join(&tracks[9].2);
            let stat = publish::paths::FileStat::read(&t10_path).unwrap();
            set_file_mtime_ns(&t10_path, stat.mtime_ns + 5_000_000_000);
        }

        let mut items = Vec::with_capacity(10);
        let mut docs = BTreeMap::new();
        for (idx, (id, _, rel, rev)) in tracks.iter().enumerate() {
            let abs = h.music.join(rel);
            let bytes = std::fs::read(&abs).unwrap();
            let stat = publish::paths::FileStat::read(&abs).unwrap();
            let fp = FileFingerprint {
                size: stat.size,
                sha256: sha256_hex(&bytes),
                stat: Some(stat),
            };
            let dest_rel = format!("Moved/Album/{:02} Track.flac", idx + 1);
            let mut item = plan_item(id, rel, &dest_rel, fp, PlanKind::Move);
            item.capabilities = vec![Capability::SameRootMove];
            item.managed_updates = TagUpdates::new();
            item.identity = ReleaseIdentity {
                release_mbid: "rel-fg".to_owned(),
                release_group_mbid: "rg-fg".to_owned(),
                recording_mbid: "rec-fg".to_owned(),
                release_track_mbid: "rt-fg".to_owned(),
                album_identity_revision: 9,
                mapping_revision: 4,
            };
            item.sealed = Some(SealedRow {
                album_id: album_id.clone(),
                stat_revision: rev.clone(),
                album_release_group_mbid: "rg-fg".to_owned(),
                album_release_mbid: Some("rel-fg".to_owned()),
                recording_mbid: Some("rec-fg".to_owned()),
                release_track_mbid: Some("rt-fg".to_owned()),
            });
            items.push(item);
            docs.insert(id.clone(), TagDocument::empty());
        }
        let bundle = PlanBundle {
            id: format!("bundle-{tag}"),
            items,
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        let (sealed, live) = seal(&bundle);
        let sandbox = Sandbox::new(vec![Root::library("music", h.music.clone())]).unwrap();
        let publisher = Publisher::new_synced(
            sandbox,
            h.setup.db.clone(),
            FixedSpace(u64::MAX),
            jobs(&h.setup.db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            BlobStore::new(UndoDir::new(h.music.parent().unwrap().join("undo-fg"))),
            h.setup.core.watcher_sync().clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        assert_eq!(
            publisher.publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        // Before rescan: all 10 tracks (including joined track #1) must have
        // stat_revision == "", watcher must NOT be suppressed, and DUE queries
        // must ignore invalidated rows.
        h.setup
            .db
            .read_blocking("test.verify_folder_grouped_post_commit", |conn| {
                for (idx, (id, _, _, _)) in tracks.iter().enumerate() {
                    let rev: String = conn.query_row(
                        "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    assert_eq!(
                        rev, "",
                        "{tag}: track #{idx} must invalidate stat_revision on folder-grouped pure move"
                    );
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();
        let after_watcher = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(
                after_watcher,
                WatcherAction::Due | WatcherAction::Batching { .. }
            ),
            "{tag}: folder-grouped pure move must not suppress watcher, got {after_watcher:?}"
        );
        assert!(
            !h.setup.loudness.files_due().unwrap(),
            "{tag}: loudness::DUE must ignore invalidated stat_revision == ''"
        );
        let mut pre_sound_sweep = SoundSweep::default();
        let mut engine = StubEngine;
        let pre_sound = h
            .setup
            .sound
            .pass(
                &mut pre_sound_sweep,
                &mut engine,
                &SOUND_PACE,
                &|| false,
                &|| false,
                &|_| true,
            )
            .unwrap();
        assert_eq!(pre_sound.read, 0);

        h.rescan().await;

        // Clean tracks carried forward loudness & sound to S3, so clean case
        // performs 0 re-measures and mixed-stale case re-measures ONLY track #10.
        let mut loud_sweep = LoudSweep::default();
        let loud_report = h
            .setup
            .loudness
            .pass(&mut loud_sweep, &LOUD_PACE, &|| false, &|_| true)
            .unwrap();
        let mut sound_sweep = SoundSweep::default();
        let sound_report = h
            .setup
            .sound
            .pass(
                &mut sound_sweep,
                &mut engine,
                &SOUND_PACE,
                &|| false,
                &|| false,
                &|_| true,
            )
            .unwrap();
        if mixed_stale {
            assert_eq!(
                loud_report.decoded, 1,
                "{tag}: loudness must re-measure ONLY externally edited track #10"
            );
            assert_eq!(
                sound_report.read, 1,
                "{tag}: sound analysis must re-analyse ONLY externally edited track #10"
            );
            assert_eq!(sound_report.kept, 1);
        } else {
            assert_eq!(
                loud_report.decoded, 0,
                "{tag}: clean folder-grouped pure move must carry forward loudness (0 re-decodes)"
            );
            assert_eq!(
                sound_report.read, 0,
                "{tag}: clean folder-grouped pure move must carry forward sound (0 re-analyses)"
            );
            // A subsequent single-track edit on the moved folder-grouped album
            // must also keep all 10 tracks on the same album_id.
            let t10_moved = h.music.join("Moved/Album/10 Track.flac");
            let stat = publish::paths::FileStat::read(&t10_moved).unwrap();
            set_file_mtime_ns(&t10_moved, stat.mtime_ns + 5_000_000_000);
            h.rescan().await;
        }

        let (same_album_tracks, total_albums, key_after): (i64, i64, String) = h
            .setup
            .db
            .read_blocking("test.verify_folder_grouped_no_split", |conn| {
                let same_album_tracks: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?;
                let total_albums: i64 =
                    conn.query_row("SELECT COUNT(*) FROM local_albums", [], |r| r.get(0))?;
                let key_after: String = conn.query_row(
                    "SELECT grouping_key FROM local_albums WHERE id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>((
                    same_album_tracks,
                    total_albums,
                    key_after,
                ))
            })
            .unwrap();
        assert_eq!(
            same_album_tracks, 10,
            "{tag}: all 10 tracks must remain on original album_id after pure move + rescan"
        );
        assert_eq!(
            total_albums, 1,
            "{tag}: pure move of folder-grouped album must not split into a second album"
        );
        assert!(
            key_after.starts_with("Moved/Album\0"),
            "{tag}: grouping_key must follow the moved directory, got {key_after:?}"
        );
    }
}

#[tokio::test]
async fn partial_from_match_grouping_shift_and_joined_track_do_not_split() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_library::loudness::{PACE as LOUD_PACE, Sweep as LoudSweep};
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, poll_once,
    };
    use droppedneedle_library::sound::{
        EMBEDDING, PACE as SOUND_PACE, SoundEngine, Sweep as SoundSweep, TAG_COUNT, TrackSound,
        Unanalysed,
    };
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};
    use std::time::Instant;

    struct StubEngine;
    impl SoundEngine for StubEngine {
        fn ensure_loaded(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn unload(&mut self) {}
        fn analyse_file(
            &self,
            _file: droppedneedle_library::tags::TrackFile<'_>,
            _deadline: Instant,
            _stop: &dyn Fn() -> bool,
        ) -> Result<TrackSound, Unanalysed> {
            let mut vector = vec![0.0f32; EMBEDDING];
            vector[0] = 1.0;
            Ok(TrackSound {
                vector,
                tags: vec![10u8; TAG_COUNT],
                patches: 1,
                seconds: 10.0,
            })
        }
    }

    // 1) Partial from_match bundle (tracks #1..#9 shift grouping_key while
    //    track #10 is omitted):
    //    - Case `omitted_retagged = true`: track #10 was already retagged to
    //      the new release on disk -> all 10 stay on original album_id with
    //      0 loudness/sound re-measures on clean tracks #1..#9.
    //    - Case `omitted_retagged = false`: track #10 stays unmodified on the
    //      old release and track #9 was externally edited -> tracks #1..#9 all
    //      invalidate together and stay grouped on one 9-track album (no 8+1
    //      split), with loudness/sound re-measuring ONLY track #9.
    for omitted_retagged in [true, false] {
        let tag = if omitted_retagged {
            "partial-fm-omitted-retagged"
        } else {
            "partial-fm-omitted-unmodified"
        };
        let h = AncestorImportHarness::start(tag).await;
        for idx in 1..=10 {
            h.seed_music_fixture(
                &format!("Artist/Album/{idx:02} Track.flac"),
                "management_full.flac",
            );
        }
        h.rescan().await;

        let tracks: Vec<(String, String, String, String)> = h
            .setup
            .db
            .read_blocking("test.partial_tracks", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, local_album_id, relative_path, stat_revision \
                     FROM local_tracks ORDER BY relative_path ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(rows)
            })
            .unwrap();
        assert_eq!(tracks.len(), 10);
        let album_id = tracks[0].1.clone();
        let initial_key: String = h
            .setup
            .db
            .read_blocking("test.partial_initial_key", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT grouping_key FROM local_albums WHERE id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_ne!(initial_key, "mbid:rel-partial");

        h.setup
            .db
            .write_blocking(Lane::Background, "test.seed_partial", |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO local_album_external_identities \
                     (local_album_id, provider, release_group_mbid, release_mbid, \
                      decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rg-partial', 'rel-partial', 'manual', 0, 9)",
                    [&album_id],
                )?;
                for (id, _, _, rev) in &tracks {
                    tx.execute(
                        "INSERT OR REPLACE INTO local_track_external_identities \
                         (local_track_id, provider, recording_mbid, release_mbid, \
                          release_track_mbid, decision_source, selected_at, row_revision) \
                         VALUES (?1, 'musicbrainz', 'rec-partial', 'rel-partial', 'rt-partial', \
                                 'manual', 0, 4)",
                        [id],
                    )?;
                    seed_loudness_and_sound_at(tx, id, rev);
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();
        h.setup
            .settings
            .store()
            .save_blocking(SoundAnalysisSettings {
                sound_analysis_enabled: true,
                sound_analysis_paused: false,
            })
            .unwrap();

        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let stop = CancellationToken::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let registry = h.setup.core.live_registry();
        let root_dirs = registry.root_paths();
        let mut watcher_state = WatcherState::new();
        let init = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            100.0,
            &stop,
        )
        .await;
        assert!(matches!(init, WatcherAction::Idle { .. }));

        if omitted_retagged {
            // Track #10 already has the new release tags on disk outside the app.
            droppedneedle_library::test_support::save_tags(
                &h.music.join(&tracks[9].2),
                &[
                    TagEdit::verbatim(TagField::Album, vec!["Partial Synced".to_owned()]),
                    TagEdit::verbatim(TagField::AlbumArtist, vec!["Alpha".to_owned()]),
                    TagEdit::verbatim(
                        TagField::MusicBrainzReleaseId,
                        vec!["rel-partial".to_owned()],
                    ),
                ],
            )
            .unwrap();
        } else {
            // Track #9 was externally edited before the partial bundle ran,
            // while track #10 stays unmodified on the old release.
            let t9_path = h.music.join(&tracks[8].2);
            let stat = publish::paths::FileStat::read(&t9_path).unwrap();
            set_file_mtime_ns(&t9_path, stat.mtime_ns + 5_000_000_000);
        }

        // Bundle refreshes only tracks #1..#9 (omitting track #10 -> other_indexed == 1).
        let mut items = Vec::with_capacity(9);
        let mut docs = BTreeMap::new();
        for (idx, (id, _, rel, rev)) in tracks.iter().take(9).enumerate() {
            let abs = h.music.join(rel);
            let bytes = std::fs::read(&abs).unwrap();
            let stat = publish::paths::FileStat::read(&abs).unwrap();
            let fp = FileFingerprint {
                size: stat.size,
                sha256: sha256_hex(&bytes),
                stat: Some(stat),
            };
            let mut updates = TagUpdates::new();
            updates.insert(
                TagTarget::Field(TagField::Album),
                vec!["Partial Synced".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::AlbumArtist),
                vec!["Alpha".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::MusicBrainzReleaseId),
                vec!["rel-partial".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::Title),
                vec![format!("Partial Track {:02}", idx + 1)],
            );
            let mut item = plan_item(id, rel, rel, fp, PlanKind::SamePath);
            item.capabilities = vec![Capability::Metadata];
            item.managed_updates = updates;
            item.identity = ReleaseIdentity {
                release_mbid: "rel-partial".to_owned(),
                release_group_mbid: "rg-partial".to_owned(),
                recording_mbid: "rec-partial".to_owned(),
                release_track_mbid: "rt-partial".to_owned(),
                album_identity_revision: 9,
                mapping_revision: 4,
            };
            item.sealed = Some(SealedRow {
                album_id: album_id.clone(),
                stat_revision: rev.clone(),
                album_release_group_mbid: "rg-partial".to_owned(),
                album_release_mbid: Some("rel-partial".to_owned()),
                recording_mbid: Some("rec-partial".to_owned()),
                release_track_mbid: Some("rt-partial".to_owned()),
            });
            items.push(item);
            docs.insert(id.clone(), TagDocument::empty());
        }
        let bundle = PlanBundle {
            id: format!("bundle-{tag}"),
            items,
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: true,
            commit_as_undone: false,
        };
        let (sealed, live) = seal(&bundle);
        let sandbox = Sandbox::new(vec![Root::library("music", h.music.clone())]).unwrap();
        let publisher = Publisher::new_synced(
            sandbox,
            h.setup.db.clone(),
            FixedSpace(u64::MAX),
            jobs(&h.setup.db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            BlobStore::new(UndoDir::new(h.music.parent().unwrap().join("undo-partial"))),
            h.setup.core.watcher_sync().clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        assert_eq!(
            publisher.publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        // Immediately after commit: album grouping_key stayed on initial_key
        // because other_indexed > 0, and ALL 9 shifted tracks invalidated stat_revision.
        h.setup
            .db
            .read_blocking("test.verify_partial_post_commit", |conn| {
                let key_now: String = conn.query_row(
                    "SELECT grouping_key FROM local_albums WHERE id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?;
                assert_eq!(key_now, initial_key);
                for (idx, (id, _, _, _)) in tracks.iter().take(9).enumerate() {
                    let rev: String = conn.query_row(
                        "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                        [id],
                        |r| r.get(0),
                    )?;
                    assert_eq!(
                        rev, "",
                        "{tag}: partial grouping_key shift must invalidate track #{idx}"
                    );
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();

        let after_watcher = poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &h.setup.scan_store,
            h.setup.core.watcher_sync(),
            &root_activity,
            105.0,
            &stop,
        )
        .await;
        assert!(
            matches!(
                after_watcher,
                WatcherAction::Due | WatcherAction::Batching { .. }
            ),
            "{tag}: invalidated partial from_match shift must not suppress watcher, got {after_watcher:?}"
        );

        h.rescan().await;

        let mut loud_sweep = LoudSweep::default();
        let loud_report = h
            .setup
            .loudness
            .pass(&mut loud_sweep, &LOUD_PACE, &|| false, &|_| true)
            .unwrap();
        let mut sound_sweep = SoundSweep::default();
        let mut engine = StubEngine;
        let sound_report = h
            .setup
            .sound
            .pass(
                &mut sound_sweep,
                &mut engine,
                &SOUND_PACE,
                &|| false,
                &|| false,
                &|_| true,
            )
            .unwrap();
        assert_eq!(
            loud_report.decoded, 1,
            "{tag}: loudness must re-measure ONLY the single externally edited track"
        );
        assert_eq!(
            sound_report.read, 1,
            "{tag}: sound analysis must re-analyse ONLY the single externally edited track"
        );

        if omitted_retagged {
            let (same_album_tracks, total_albums, key_after): (i64, i64, String) = h
                .setup
                .db
                .read_blocking("test.verify_partial_retagged_merged", |conn| {
                    Ok::<_, droppedneedle_kernel::db::DbError>((
                        conn.query_row(
                            "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1",
                            [&album_id],
                            |r| r.get(0),
                        )?,
                        conn.query_row("SELECT COUNT(*) FROM local_albums", [], |r| r.get(0))?,
                        conn.query_row(
                            "SELECT grouping_key FROM local_albums WHERE id = ?1",
                            [&album_id],
                            |r| r.get(0),
                        )?,
                    ))
                })
                .unwrap();
            assert_eq!(same_album_tracks, 10);
            assert_eq!(total_albums, 1);
            assert_eq!(key_after, "mbid:rel-partial");
        } else {
            let (retagged_album_ids, t10_album): (Vec<String>, String) = h
                .setup
                .db
                .read_blocking("test.verify_partial_unmodified_grouped", |conn| {
                    let mut stmt = conn.prepare(
                        "SELECT DISTINCT local_album_id FROM local_tracks WHERE id <> ?1",
                    )?;
                    let ids = stmt
                        .query_map([&tracks[9].0], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    let t10_album: String = conn.query_row(
                        "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                        [&tracks[9].0],
                        |r| r.get(0),
                    )?;
                    Ok::<_, droppedneedle_kernel::db::DbError>((ids, t10_album))
                })
                .unwrap();
            assert_eq!(
                retagged_album_ids.len(),
                1,
                "{tag}: all 9 retagged tracks must stay grouped together on one album"
            );
            assert_eq!(t10_album, album_id);
        }
    }

    // 2) Full from_match bundle on an unlocked automatic album with one joined
    //    (`membership_locked = 1`) track and one externally edited track:
    //    sync_published_album_groupings must STILL sync local_albums inline
    //    (skipping only album-level grouping_locked / manual / retired).
    {
        let h = AncestorImportHarness::start("fm-joined-track-inline-sync").await;
        for idx in 1..=10 {
            h.seed_music_fixture(
                &format!("Artist/Album/{idx:02} Track.flac"),
                "management_full.flac",
            );
        }
        h.rescan().await;

        let tracks: Vec<(String, String, String, String)> = h
            .setup
            .db
            .read_blocking("test.joined_fm_tracks", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, local_album_id, relative_path, stat_revision \
                     FROM local_tracks ORDER BY relative_path ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(rows)
            })
            .unwrap();
        assert_eq!(tracks.len(), 10);
        let album_id = tracks[0].1.clone();

        h.setup
            .db
            .write_blocking(Lane::Background, "test.seed_joined_fm", |tx| {
                tx.execute(
                    "UPDATE local_tracks SET membership_source = 'manual', membership_locked = 1 \
                     WHERE id = ?1",
                    [&tracks[0].0],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO local_album_external_identities \
                     (local_album_id, provider, release_group_mbid, release_mbid, \
                      decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rg-joined', 'rel-joined', 'manual', 0, 9)",
                    [&album_id],
                )?;
                for (id, _, _, rev) in &tracks {
                    tx.execute(
                        "INSERT OR REPLACE INTO local_track_external_identities \
                         (local_track_id, provider, recording_mbid, release_mbid, \
                          release_track_mbid, decision_source, selected_at, row_revision) \
                         VALUES (?1, 'musicbrainz', 'rec-joined', 'rel-joined', 'rt-joined', \
                                 'manual', 0, 4)",
                        [id],
                    )?;
                    seed_loudness_and_sound_at(tx, id, rev);
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();
        h.setup
            .settings
            .store()
            .save_blocking(SoundAnalysisSettings {
                sound_analysis_enabled: true,
                sound_analysis_paused: false,
            })
            .unwrap();

        let t10_path = h.music.join(&tracks[9].2);
        let stat = publish::paths::FileStat::read(&t10_path).unwrap();
        set_file_mtime_ns(&t10_path, stat.mtime_ns + 5_000_000_000);

        let mut items = Vec::with_capacity(10);
        let mut docs = BTreeMap::new();
        for (idx, (id, _, rel, rev)) in tracks.iter().enumerate() {
            let abs = h.music.join(rel);
            let bytes = std::fs::read(&abs).unwrap();
            let stat = publish::paths::FileStat::read(&abs).unwrap();
            let fp = FileFingerprint {
                size: stat.size,
                sha256: sha256_hex(&bytes),
                stat: Some(stat),
            };
            let mut updates = TagUpdates::new();
            updates.insert(
                TagTarget::Field(TagField::Album),
                vec!["Joined Synced".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::AlbumArtist),
                vec!["Alpha".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::MusicBrainzReleaseId),
                vec!["rel-joined".to_owned()],
            );
            updates.insert(
                TagTarget::Field(TagField::Title),
                vec![format!("Joined Track {:02}", idx + 1)],
            );
            let mut item = plan_item(id, rel, rel, fp, PlanKind::SamePath);
            item.capabilities = vec![Capability::Metadata];
            item.managed_updates = updates;
            item.identity = ReleaseIdentity {
                release_mbid: "rel-joined".to_owned(),
                release_group_mbid: "rg-joined".to_owned(),
                recording_mbid: "rec-joined".to_owned(),
                release_track_mbid: "rt-joined".to_owned(),
                album_identity_revision: 9,
                mapping_revision: 4,
            };
            item.sealed = Some(SealedRow {
                album_id: album_id.clone(),
                stat_revision: rev.clone(),
                album_release_group_mbid: "rg-joined".to_owned(),
                album_release_mbid: Some("rel-joined".to_owned()),
                recording_mbid: Some("rec-joined".to_owned()),
                release_track_mbid: Some("rt-joined".to_owned()),
            });
            items.push(item);
            docs.insert(id.clone(), TagDocument::empty());
        }
        let bundle = PlanBundle {
            id: "bundle-fm-joined".to_owned(),
            items,
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: true,
            commit_as_undone: false,
        };
        let (sealed, live) = seal(&bundle);
        let sandbox = Sandbox::new(vec![Root::library("music", h.music.clone())]).unwrap();
        let publisher = Publisher::new_synced(
            sandbox,
            h.setup.db.clone(),
            FixedSpace(u64::MAX),
            jobs(&h.setup.db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            BlobStore::new(UndoDir::new(h.music.parent().unwrap().join("undo-joined"))),
            h.setup.core.watcher_sync().clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        assert_eq!(
            publisher.publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        let (title_now, key_now): (String, String) = h
            .setup
            .db
            .read_blocking("test.verify_joined_inline", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT title, grouping_key FROM local_albums WHERE id = ?1",
                    [&album_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(title_now, "Joined Synced");
        assert_eq!(key_now, "mbid:rel-joined");

        h.rescan().await;
        let (unchanged, changed, same_album_tracks, total_albums): (i64, i64, i64, i64) = h
            .setup
            .db
            .read_blocking("test.verify_joined_rescan", |conn| {
                let (unchanged, changed): (i64, i64) = conn.query_row(
                    "SELECT unchanged_count, changed_count FROM library_scan_runs \
                     ORDER BY rowid DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let same_album_tracks: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1",
                    [&album_id],
                    |r| r.get(0),
                )?;
                let total_albums: i64 =
                    conn.query_row("SELECT COUNT(*) FROM local_albums", [], |r| r.get(0))?;
                Ok::<_, droppedneedle_kernel::db::DbError>((
                    unchanged,
                    changed,
                    same_album_tracks,
                    total_albums,
                ))
            })
            .unwrap();
        assert_eq!(unchanged, 9);
        assert_eq!(changed, 1);
        assert_eq!(same_album_tracks, 10);
        assert_eq!(total_albums, 1);

        let mut loud_sweep = LoudSweep::default();
        let loud_report = h
            .setup
            .loudness
            .pass(&mut loud_sweep, &LOUD_PACE, &|| false, &|_| true)
            .unwrap();
        let mut sound_sweep = SoundSweep::default();
        let mut engine = StubEngine;
        let sound_report = h
            .setup
            .sound
            .pass(
                &mut sound_sweep,
                &mut engine,
                &SOUND_PACE,
                &|| false,
                &|| false,
                &|_| true,
            )
            .unwrap();
        assert_eq!(loud_report.decoded, 1);
        assert_eq!(sound_report.read, 1);
        assert_eq!(sound_report.kept, 1);
    }
}

#[test]
fn crash_recovery_source_stat_freshness_pre_upgrade_and_missing_plan() {
    use droppedneedle_kernel::jobs::CancellationToken;
    use droppedneedle_library::publish::recovery::RecoveryAction;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::scan::pool::BlockingPool;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_library::scan::sqlite_store::SqliteScanStore;
    use droppedneedle_library::scan::watcher::{
        WatcherAction, WatcherSettings, WatcherState, WatcherSync, poll_once,
    };
    use droppedneedle_library::wiring::{NoopTrackRetargeter, RootActivityGate};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    enum Mode {
        CleanMoveBefore,
        CleanFromMatchTagBefore,
        EditedMoveBefore,
        MixedBefore,
        CleanMoveAfter,
        EditedMoveAfter,
        PreUpgradeBefore,
        PreUpgradeAfter,
        MissingPlanAfter,
    }

    for (label, mode) in [
        ("clean-move-before", Mode::CleanMoveBefore),
        ("clean-fm-tag-before", Mode::CleanFromMatchTagBefore),
        ("edited-move-before", Mode::EditedMoveBefore),
        ("mixed-before", Mode::MixedBefore),
        ("clean-move-after", Mode::CleanMoveAfter),
        ("edited-move-after", Mode::EditedMoveAfter),
        ("pre-upgrade-before", Mode::PreUpgradeBefore),
        ("pre-upgrade-after", Mode::PreUpgradeAfter),
        ("missing-plan-after", Mode::MissingPlanAfter),
    ] {
        let fix = fixture(&format!("rec-{label}"));
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let fp_b = write_fixture_source(&fix, "music", "staging/b.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_a1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        let rev_b1 = sync_track_disk_stat(&fix, &conn, "track-b", "staging/b.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_a1);
        seed_loudness_and_sound_at(&conn, "track-b", &rev_b1);

        let db = restart(&fix);
        let watcher_sync = WatcherSync::new();
        let music_dir = fix.dir.join("music");
        let registry = RootRegistry::new(
            vec![LibraryRoot {
                id: "music".to_owned(),
                path: music_dir.clone(),
                policy: EffectivePolicy::Automatic,
                rules: Vec::new(),
            }],
            true,
            "rev-1",
        );
        let scan_store = std::sync::Arc::new(SqliteScanStore::new(
            db.clone(),
            std::sync::Arc::new(SystemClock),
        ));
        let pool = BlockingPool::new(1);
        let root_activity = RootActivityGate::new();
        let mut watcher_state = WatcherState::new();
        let settings = WatcherSettings {
            enabled: true,
            poll_interval_seconds: 1.0,
            batch_window_seconds: 0.0,
        };
        let root_dirs = std::collections::HashMap::from([("music".to_owned(), music_dir.clone())]);
        let stop = CancellationToken::new();
        runtime.block_on(async {
            let init = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                &watcher_sync,
                &root_activity,
                100.0,
                &stop,
            )
            .await;
            assert!(matches!(init, WatcherAction::Idle { .. }));
        });

        let fp_a_use = match mode {
            Mode::EditedMoveBefore | Mode::EditedMoveAfter => {
                write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac")
            }
            _ => fp_a,
        };
        let fp_b_use = match mode {
            Mode::MixedBefore => {
                write_fixture_source(&fix, "music", "staging/b.flac", "flac_full_02.flac")
            }
            _ => fp_b,
        };

        let is_tag = matches!(mode, Mode::CleanFromMatchTagBefore);
        let mut item_a = plan_item(
            "track-a",
            "staging/a.flac",
            if is_tag {
                "staging/a.flac"
            } else {
                "moved/a.flac"
            },
            fp_a_use,
            if is_tag {
                PlanKind::SamePath
            } else {
                PlanKind::Move
            },
        );
        if is_tag {
            item_a.capabilities = vec![Capability::Metadata];
            let mut u = TagUpdates::new();
            u.insert(
                TagTarget::Field(TagField::Title),
                vec!["Recovered From Match Title Longer".to_owned()],
            );
            item_a.managed_updates = u;
        } else {
            item_a.capabilities = vec![Capability::SameRootMove];
            item_a.managed_updates = TagUpdates::new();
        }
        item_a.sealed.as_mut().unwrap().stat_revision = rev_a1.clone();

        let mut items = vec![item_a];
        let mut docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
        if matches!(mode, Mode::MixedBefore) {
            let mut item_b = plan_item(
                "track-b",
                "staging/b.flac",
                "moved/b.flac",
                fp_b_use,
                PlanKind::Move,
            );
            item_b.capabilities = vec![Capability::SameRootMove];
            item_b.managed_updates = TagUpdates::new();
            item_b.sealed.as_mut().unwrap().stat_revision = rev_b1.clone();
            items.push(item_b);
            docs.insert("track-b".to_owned(), TagDocument::empty());
        }

        let bundle = PlanBundle {
            id: format!("bundle-rec-{label}"),
            items,
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match: is_tag,
            commit_as_undone: false,
        };
        let crash_point = match mode {
            Mode::CleanMoveAfter
            | Mode::EditedMoveAfter
            | Mode::PreUpgradeAfter
            | Mode::MissingPlanAfter => CrashPoint::AfterCatalogCommit,
            _ => CrashPoint::BeforeCatalogCommit,
        };
        let mut publisher = Publisher::new_synced(
            fix.sandbox.clone(),
            db.clone(),
            FixedSpace(u64::MAX),
            jobs(&db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            blobs(&fix),
            watcher_sync.clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        publisher.set_crash_point(Some(crash_point));
        let (sealed, live) = seal(&bundle);
        assert!(matches!(
            publisher.publish(&sealed, &live, &docs),
            Err(PublishError::InjectedCrash(pt)) if pt == crash_point
        ));

        // Simulate pre-upgrade persisted `bundle_json` (strip `source_stat_revision`)
        // or missing operation row.
        match mode {
            Mode::PreUpgradeBefore | Mode::PreUpgradeAfter => {
                let raw_json: String = conn
                    .query_row(
                        "SELECT bundle_json FROM library_publish_operations WHERE bundle_id = ?1",
                        [&bundle.id],
                        |r| r.get(0),
                    )
                    .unwrap();
                let mut val: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
                for item in val["items"].as_array_mut().unwrap() {
                    item.as_object_mut().unwrap().remove("source_stat_revision");
                }
                let stripped = serde_json::to_string(&val).unwrap();
                conn.execute(
                    "UPDATE library_publish_operations SET bundle_json = ?2 WHERE bundle_id = ?1",
                    rusqlite::params![&bundle.id, stripped],
                )
                .unwrap();
            }
            Mode::MissingPlanAfter => {
                conn.execute(
                    "DELETE FROM library_publish_operations WHERE bundle_id = ?1",
                    [&bundle.id],
                )
                .unwrap();
            }
            _ => {}
        }

        let clock = ManualClock::at(DAY_50_MS + 10_000);
        let recovered = publish::recovery::reconcile_synced(
            &db,
            &fix.sandbox,
            &jobs(&db),
            &clock,
            &watcher_sync,
            &NoopTrackRetargeter,
        )
        .unwrap();
        assert_eq!(recovered.len(), 1, "{label}");

        let after_watcher = runtime.block_on(poll_once(
            &mut watcher_state,
            &settings,
            &registry,
            &[],
            &root_dirs,
            &pool,
            &scan_store,
            &watcher_sync,
            &root_activity,
            105.0,
            &stop,
        ));
        let stat_a: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let loud_a: String = conn
            .query_row(
                "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sound_a: String = conn
            .query_row(
                "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        match mode {
            Mode::CleanMoveBefore => {
                assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);
                assert!(recovered[0].rescan_roots.is_empty());
                assert!(!stat_a.is_empty());
                assert_eq!(loud_a, stat_a);
                assert_eq!(sound_a, stat_a);
                assert!(matches!(after_watcher, WatcherAction::Idle { .. }));
            }
            Mode::CleanFromMatchTagBefore => {
                assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);
                assert!(recovered[0].rescan_roots.is_empty());
                assert!(!stat_a.is_empty());
                assert_ne!(stat_a, rev_a1);
                // staged_meta was lost across crash -> audio unverified -> NO carry-forward!
                assert_eq!(loud_a, rev_a1);
                assert_eq!(sound_a, rev_a1);
                assert!(matches!(after_watcher, WatcherAction::Idle { .. }));
            }
            Mode::EditedMoveBefore | Mode::PreUpgradeBefore => {
                assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);
                assert!(recovered[0].rescan_roots.contains("music"));
                assert_eq!(stat_a, "");
                assert_eq!(loud_a, rev_a1);
                assert_eq!(sound_a, rev_a1);
                assert!(matches!(
                    after_watcher,
                    WatcherAction::Due | WatcherAction::Batching { .. }
                ));
            }
            Mode::MixedBefore => {
                assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);
                assert!(recovered[0].rescan_roots.contains("music"));
                assert!(!stat_a.is_empty());
                assert_eq!(loud_a, stat_a);
                assert_eq!(sound_a, stat_a);
                let stat_b: String = conn
                    .query_row(
                        "SELECT stat_revision FROM local_tracks WHERE id = 'track-b'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                let loud_b: String = conn
                    .query_row(
                        "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-b'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(stat_b, "");
                assert_eq!(loud_b, rev_b1);
                assert!(matches!(
                    after_watcher,
                    WatcherAction::Due | WatcherAction::Batching { .. }
                ));
            }
            Mode::CleanMoveAfter => {
                assert_eq!(recovered[0].action, RecoveryAction::CleanupFinished);
                assert!(recovered[0].rescan_roots.is_empty());
                assert!(matches!(after_watcher, WatcherAction::Idle { .. }));
            }
            Mode::EditedMoveAfter | Mode::PreUpgradeAfter | Mode::MissingPlanAfter => {
                assert_eq!(recovered[0].action, RecoveryAction::CleanupFinished);
                assert!(
                    recovered[0].rescan_roots.contains("music"),
                    "{label}: unsynced/pre-upgrade/missing-plan recovery must report rescan_roots"
                );
                assert!(
                    matches!(
                        after_watcher,
                        WatcherAction::Due | WatcherAction::Batching { .. }
                    ),
                    "{label}: must not suppress watcher, got {after_watcher:?}"
                );
            }
        }
    }

    // Verify PublishCell::retry_held (via publish_tick) marks dirty & wakes "scan"
    // when recovering an unsynced AfterCatalogCommit bundle!
    {
        let fix = fixture("rec-publish-cell-dirty-wake");
        let _fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_a1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            library.dirty.clear(&["music".to_owned()]);
            let scan_before = library.wakeups.revision("scan");

            let fp_b = write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac");
            let mut item = plan_item(
                "track-a",
                "staging/a.flac",
                "moved/a.flac",
                fp_b,
                PlanKind::Move,
            );
            item.managed_updates = TagUpdates::new();
            item.capabilities = vec![Capability::SameRootMove];
            item.sealed.as_mut().unwrap().stat_revision = rev_a1;
            let bundle = plan_bundle("bundle-cell-wake", vec![item]);
            let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
            let (sealed, live) = seal(&bundle);
            let mut publisher = open_publisher(&fix);
            publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
            assert!(matches!(
                publisher.publish(&sealed, &live, &docs),
                Err(PublishError::InjectedCrash(CrashPoint::AfterCatalogCommit))
            ));
            drop(publisher);

            // `publish_tick` calls `PublishCell::retry_held()` -> `reconcile_synced` ->
            // `notify_recovery_rescans` marks "music" dirty and wakes "scan"!
            library.publishing.publish_tick().unwrap();
            assert!(
                library.dirty.list().contains(&"music".to_owned()),
                "PublishCell recovery of unsynced bundle must mark root dirty"
            );
            assert!(
                library.wakeups.revision("scan") > scan_before,
                "PublishCell recovery of unsynced bundle must wake scan"
            );
        });
    }

    // Verify recovery of an unreadable `from_match` tag-edited file
    // (`read_scan_metadata` fails -> `refreshed_meta == None`) invalidates
    // `stat_revision` to "", clears `placed_stat`, skips carry-forward and
    // watcher digest patching, marks the root dirty, and wakes scan + loudness.
    {
        let fix = fixture("rec-unreadable-tag-edit");
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_a1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_a1);
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            let registry = library.core.live_registry();
            let root_dirs = registry.root_paths();
            let scan_store = std::sync::Arc::new(SqliteScanStore::new(
                db.clone(),
                std::sync::Arc::new(SystemClock),
            ));
            let pool = BlockingPool::new(1);
            let root_activity = RootActivityGate::new();
            let mut watcher_state = WatcherState::new();
            let settings = WatcherSettings {
                enabled: true,
                poll_interval_seconds: 1.0,
                batch_window_seconds: 0.0,
            };
            let stop = CancellationToken::new();
            let init = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                library.core.watcher_sync(),
                &root_activity,
                100.0,
                &stop,
            )
            .await;
            assert!(matches!(init, WatcherAction::Idle { .. }));
            library.dirty.clear(&["music".to_owned()]);

            let mut item = plan_item(
                "track-a",
                "staging/a.flac",
                "staging/a.flac",
                fp_a,
                PlanKind::SamePath,
            );
            item.capabilities = vec![Capability::Metadata];
            let mut u = TagUpdates::new();
            u.insert(
                TagTarget::Field(TagField::Title),
                vec!["Unreadable Recovery Title Longer".to_owned()],
            );
            item.managed_updates = u;
            item.sealed.as_mut().unwrap().stat_revision = rev_a1.clone();
            let mut bundle = plan_bundle("bundle-rec-unreadable", vec![item]);
            bundle.from_match = true;
            let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
            let (sealed, live) = seal(&bundle);
            let mut publisher = open_publisher(&fix);
            publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
            assert!(matches!(
                publisher.publish(&sealed, &live, &docs),
                Err(PublishError::InjectedCrash(CrashPoint::BeforeCatalogCommit))
            ));
            drop(publisher);

            // Corrupt the placed file so `FileStat::read` succeeds while
            // `read_scan_metadata` fails, matching `staged_sha256` so recovery
            // resumes instead of unwinding.
            let dest_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
            let corrupt = b"not-a-valid-flac-header-for-recovery-test";
            std::fs::write(&dest_path, corrupt).unwrap();
            let corrupt_sha = sha256_hex(corrupt);
            conn.execute(
                "UPDATE library_publish_journal SET staged_sha256 = ?2 \
                 WHERE bundle_id = ?1 AND kind = 'audio'",
                rusqlite::params![&bundle.id, &corrupt_sha],
            )
            .unwrap();

            let scan_before = library.wakeups.revision("scan");
            let loud_before = library.wakeups.revision(droppedneedle_library::loudness::WAKEUP);
            library.publishing.publish_tick().unwrap();

            let stat_a: String = conn
                .query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let placed_stat: Option<String> = conn
                .query_row(
                    "SELECT written_stat_revision FROM library_track_management_state \
                     WHERE local_track_id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let loud_a: String = conn
                .query_row(
                    "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let sound_a: String = conn
                .query_row(
                    "SELECT stat_revision FROM library_sound_analyses WHERE local_track_id = 'track-a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                stat_a, "",
                "unreadable recovered tag edit must invalidate stat_revision"
            );
            assert_eq!(
                placed_stat, None,
                "unreadable recovered tag edit must clear placed_stat"
            );
            assert_eq!(loud_a, rev_a1);
            assert_eq!(sound_a, rev_a1);
            let after_watcher = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                library.core.watcher_sync(),
                &root_activity,
                105.0,
                &stop,
            )
            .await;
            assert!(
                matches!(
                    after_watcher,
                    WatcherAction::Due | WatcherAction::Batching { .. }
                ),
                "unreadable recovered tag edit must not suppress watcher, got {after_watcher:?}"
            );
            assert!(library.dirty.list().contains(&"music".to_owned()));
            assert!(library.wakeups.revision("scan") > scan_before);
            assert!(
                library.wakeups.revision(droppedneedle_library::loudness::WAKEUP) > loud_before
            );
        });
    }

    // Verify lockstep when a clean bundle's track row was invalidated to empty
    // `stat_revision` during commit (e.g. runtime `FileStat::read` failure):
    // `sync_watcher_after_cleanup` skips watcher patching and `PublishCell`
    // marks the root dirty and wakes scan.
    {
        let fix = fixture("rec-empty-stat-lockstep");
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_a1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            let registry = library.core.live_registry();
            let root_dirs = registry.root_paths();
            let scan_store = std::sync::Arc::new(SqliteScanStore::new(
                db.clone(),
                std::sync::Arc::new(SystemClock),
            ));
            let pool = BlockingPool::new(1);
            let root_activity = RootActivityGate::new();
            let mut watcher_state = WatcherState::new();
            let settings = WatcherSettings {
                enabled: true,
                poll_interval_seconds: 1.0,
                batch_window_seconds: 0.0,
            };
            let stop = CancellationToken::new();
            let init = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                library.core.watcher_sync(),
                &root_activity,
                100.0,
                &stop,
            )
            .await;
            assert!(matches!(init, WatcherAction::Idle { .. }));
            library.dirty.clear(&["music".to_owned()]);

            let mut item = plan_item(
                "track-a",
                "staging/a.flac",
                "moved/a.flac",
                fp_a,
                PlanKind::Move,
            );
            item.managed_updates = TagUpdates::new();
            item.capabilities = vec![Capability::SameRootMove];
            item.sealed.as_mut().unwrap().stat_revision = rev_a1;
            let bundle = plan_bundle("bundle-rec-empty-stat", vec![item]);
            let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
            let (sealed, live) = seal(&bundle);
            let mut publisher = open_publisher(&fix);
            publisher.set_crash_point(Some(CrashPoint::AfterCatalogCommit));
            assert!(matches!(
                publisher.publish(&sealed, &live, &docs),
                Err(PublishError::InjectedCrash(CrashPoint::AfterCatalogCommit))
            ));
            drop(publisher);

            // Model `commit_bundle` invalidating `stat_revision = ''` on runtime
            // `placed_file_stat == None` despite a clean persisted plan.
            conn.execute(
                "UPDATE local_tracks SET stat_revision = '' WHERE id = 'track-a'",
                [],
            )
            .unwrap();

            let scan_before = library.wakeups.revision("scan");
            library.publishing.publish_tick().unwrap();

            let after_watcher = poll_once(
                &mut watcher_state,
                &settings,
                &registry,
                &[],
                &root_dirs,
                &pool,
                &scan_store,
                library.core.watcher_sync(),
                &root_activity,
                105.0,
                &stop,
            )
            .await;
            assert!(
                matches!(
                    after_watcher,
                    WatcherAction::Due | WatcherAction::Batching { .. }
                ),
                "empty stat_revision on committed track must skip watcher patch, got {after_watcher:?}"
            );
            assert!(library.dirty.list().contains(&"music".to_owned()));
            assert!(library.wakeups.revision("scan") > scan_before);
        });
    }

    // Verify `PublishCell::notify_recovery_rescans` wakes `loudness::WAKEUP`
    // after `RecoveryAction::ResumedCommitted` even when `rescan_roots` is empty.
    {
        let fix = fixture("rec-resumed-loudness-wake");
        let fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_a1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        let db = restart(&fix);
        runtime.block_on(async {
            let (_platform, library) = fixture_library(&fix, &db).await;
            library.dirty.clear(&["music".to_owned()]);
            let loud_before = library
                .wakeups
                .revision(droppedneedle_library::loudness::WAKEUP);

            let mut item = plan_item(
                "track-a",
                "staging/a.flac",
                "staging/a.flac",
                fp_a,
                PlanKind::SamePath,
            );
            item.capabilities = vec![Capability::Metadata];
            let mut u = TagUpdates::new();
            u.insert(
                TagTarget::Field(TagField::Title),
                vec!["Clean Recovered Title Longer".to_owned()],
            );
            item.managed_updates = u;
            item.sealed.as_mut().unwrap().stat_revision = rev_a1;
            let mut bundle = plan_bundle("bundle-rec-loud-wake", vec![item]);
            bundle.from_match = true;
            let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
            let (sealed, live) = seal(&bundle);
            let mut publisher = open_publisher(&fix);
            publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
            assert!(matches!(
                publisher.publish(&sealed, &live, &docs),
                Err(PublishError::InjectedCrash(CrashPoint::BeforeCatalogCommit))
            ));
            drop(publisher);

            library.publishing.publish_tick().unwrap();
            assert!(
                library.dirty.is_empty(),
                "clean resumed from_match tag edit must keep dirty empty"
            );
            assert!(
                library
                    .wakeups
                    .revision(droppedneedle_library::loudness::WAKEUP)
                    > loud_before,
                "ResumedCommitted must wake loudness::WAKEUP"
            );
        });
    }
}

#[tokio::test]
async fn coarse_fs_collisions_same_tick_hash_hint_toctou_and_chained_pre_scan_publish() {
    use droppedneedle_library::publish::recovery::RecoveryAction;
    use droppedneedle_library::wiring::NoopTrackRetargeter;

    // 1) Coarse-FS S2 != S1 landing on S3 == S1: stat_revision invalidated to ""
    //    so follow-up scan classifies Verdict::Changed (NOT Unchanged) and
    //    loudness/sound no longer serve bytes-A rows.
    {
        let h = AncestorImportHarness::start("coarse-s2-ne-s1-s3-eq-s1").await;
        let orig_path = h.seed_music_fixture("Artist/Album/01.flac", "management_full.flac");
        h.rescan().await;
        let (track_id, album_id, rev_s1, mtime_s1): (String, String, String, i64) = h
            .setup
            .db
            .read_blocking("test.coarse1", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT id, local_album_id, stat_revision, file_mtime_ns FROM local_tracks",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?)
            })
            .unwrap();
        h.setup
            .db
            .write_blocking(Lane::Background, "test.coarse1_seed", |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO local_album_external_identities \
                     (local_album_id, provider, release_group_mbid, release_mbid, \
                      decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rg-c1', 'rel-c1', 'manual', 0, 9)",
                    [&album_id],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO local_track_external_identities \
                     (local_track_id, provider, recording_mbid, release_mbid, \
                      release_track_mbid, decision_source, selected_at, row_revision) \
                     VALUES (?1, 'musicbrainz', 'rec-c1', 'rel-c1', 'rt-c1', 'manual', 0, 4)",
                    [&track_id],
                )?;
                seed_loudness_and_sound_at(tx, &track_id, &rev_s1);
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();

        // Mutate mtime to T2 != T1 (S2 != S1) keeping exact same size, then
        // crash BeforeCatalogCommit, pin placed file mtime back to T1 (S3 == S1),
        // and recover.
        set_file_mtime_ns(&orig_path, mtime_s1 + 2_000_000_000);
        let bytes = std::fs::read(&orig_path).unwrap();
        let stat_s2 = publish::paths::FileStat::read(&orig_path).unwrap();
        let mut item = plan_item(
            &track_id,
            "Artist/Album/01.flac",
            "Moved/Album/01.flac",
            FileFingerprint {
                size: stat_s2.size,
                sha256: sha256_hex(&bytes),
                stat: Some(stat_s2),
            },
            PlanKind::Move,
        );
        item.managed_updates = TagUpdates::new();
        item.capabilities = vec![Capability::SameRootMove];
        item.identity = ReleaseIdentity {
            release_mbid: "rel-c1".to_owned(),
            release_group_mbid: "rg-c1".to_owned(),
            recording_mbid: "rec-c1".to_owned(),
            release_track_mbid: "rt-c1".to_owned(),
            album_identity_revision: 9,
            mapping_revision: 4,
        };
        item.sealed = Some(SealedRow {
            album_id: album_id.clone(),
            stat_revision: rev_s1.clone(),
            album_release_group_mbid: "rg-c1".to_owned(),
            album_release_mbid: Some("rel-c1".to_owned()),
            recording_mbid: Some("rec-c1".to_owned()),
            release_track_mbid: Some("rt-c1".to_owned()),
        });
        let bundle = plan_bundle("bundle-coarse-1", vec![item]);
        let (sealed, live) = seal(&bundle);
        let docs = BTreeMap::from([(track_id.clone(), TagDocument::empty())]);
        let sandbox = Sandbox::new(vec![Root::library("music", h.music.clone())]).unwrap();
        let mut publisher = Publisher::new_synced(
            sandbox.clone(),
            h.setup.db.clone(),
            FixedSpace(u64::MAX),
            jobs(&h.setup.db),
            std::sync::Arc::new(ManualClock::at(DAY_50_MS)),
            BlobStore::new(UndoDir::new(h.music.parent().unwrap().join("undo-c1"))),
            h.setup.core.watcher_sync().clone(),
            std::sync::Arc::new(NoopTrackRetargeter),
        );
        publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
        assert!(matches!(
            publisher.publish(&sealed, &live, &docs),
            Err(PublishError::InjectedCrash(CrashPoint::BeforeCatalogCommit))
        ));

        // Pin placed destination back to exact mtime T1 so S3 == S1!
        let placed = h.music.join("Moved/Album/01.flac");
        set_file_mtime_ns(&placed, mtime_s1);
        let placed_stat = publish::paths::FileStat::read(&placed).unwrap();
        assert_eq!(
            droppedneedle_library::scan::exact_stat_revision(
                placed_stat.size,
                placed_stat.mtime_ns
            ),
            rev_s1,
            "placed file must land on S3 == S1"
        );
        let recovered = publish::recovery::reconcile_synced(
            &h.setup.db,
            &sandbox,
            &jobs(&h.setup.db),
            &ManualClock::at(DAY_50_MS + 1000),
            h.setup.core.watcher_sync(),
            &NoopTrackRetargeter,
        )
        .unwrap();
        assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);

        let rev_after: String = h
            .setup
            .db
            .read_blocking("test.c1_rev", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                    [&track_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(rev_after, "");

        // Follow-up scan must classify Verdict::Changed (1), NOT Unchanged!
        h.rescan().await;
        let (unchanged, changed): (i64, i64) = h
            .setup
            .db
            .read_blocking("test.c1_scan", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT unchanged_count, changed_count FROM library_scan_runs \
                     ORDER BY rowid DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(unchanged, 0);
        assert_eq!(changed, 1);
    }

    // 2) Coarse-FS padded manual tag edit (`from_match = false`, S2 == S1, S3 == S1)
    //    invalidates `stat_revision = ""`, AND crash-recovered `from_match = true`
    //    tag edit landing on S3 == S1 deletes stale loudness/sound/tag rows via
    //    `invalidate_stat`!
    for from_match in [false, true] {
        let fix = fixture(if from_match {
            "coarse-fm-invalidate-stat"
        } else {
            "coarse-manual-tag-s3-eq-s1"
        });
        let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let src_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let s1 = publish::paths::FileStat::read(&src_path).unwrap();
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);

        // Read existing title and replace with same byte-length string so FLAC
        // PADDING absorbs the edit with zero file size change!
        let cur_doc = tags::read_document(track_file(&src_path)).unwrap();
        let cur_title = cur_doc
            .values
            .get(&TagField::Title)
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default();
        let new_title: String = "Z".repeat(cur_title.len().max(1));
        assert_eq!(new_title.len(), cur_title.len());

        let mut updates = TagUpdates::new();
        updates.insert(TagTarget::Field(TagField::Title), vec![new_title]);
        let mut item = plan_item(
            "track-a",
            "staging/a.flac",
            "staging/a.flac",
            fp,
            PlanKind::SamePath,
        );
        item.capabilities = vec![Capability::Metadata];
        item.managed_updates = updates;
        item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
        let bundle = PlanBundle {
            id: format!("bundle-coarse-tag-{from_match}"),
            items: vec![item],
            profile_revision: 7,
            naming_revision: 3,
            policy_revision: 5,
            put_back: None,
            added: None,
            removal: None,
            from_match,
            commit_as_undone: false,
        };
        let (sealed, live) = seal(&bundle);
        let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
        let mut publisher = open_publisher(&fix);
        publisher.set_crash_point(Some(CrashPoint::BeforeCatalogCommit));
        assert!(matches!(
            publisher.publish(&sealed, &live, &docs),
            Err(PublishError::InjectedCrash(CrashPoint::BeforeCatalogCommit))
        ));
        drop(publisher);

        // Pin placed file back to exact mtime S1 so S3 == S1 (same size + mtime).
        set_file_mtime_ns(&src_path, s1.mtime_ns);
        let placed_stat = publish::paths::FileStat::read(&src_path).unwrap();
        assert_eq!(
            placed_stat.size, s1.size,
            "same-length FLAC title edit must preserve size via PADDING"
        );
        assert_eq!(
            droppedneedle_library::scan::exact_stat_revision(
                placed_stat.size,
                placed_stat.mtime_ns
            ),
            rev_s1
        );

        let db = restart(&fix);
        let recovered = reconcile(&db, &fix.sandbox).unwrap();
        assert_eq!(recovered[0].action, RecoveryAction::ResumedCommitted);

        let rev_after: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let loud_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sound_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM library_sound_analyses WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let tag_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM library_track_sound_tags WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if from_match {
            assert_eq!(rev_after, rev_s1);
            assert_eq!(
                loud_count, 0,
                "crash-recovered from_match tag edit at S3 == S1 must invalidate loudness row"
            );
            assert_eq!(
                sound_count, 0,
                "crash-recovered from_match tag edit at S3 == S1 must invalidate sound row"
            );
            assert_eq!(
                tag_count, 0,
                "crash-recovered from_match tag edit at S3 == S1 must invalidate sound tag rows"
            );
        } else {
            assert_eq!(
                rev_after, "",
                "manual tag edit landing on S3 == S1 must invalidate stat_revision to ''"
            );
        }
    }

    // 3) Same-size same-tick external edit on a `from_match`-written file
    //    (`S2 == S1`, `written_stat_revision == S1`, `applied_projection_hash != source_sha256`):
    //    caught in `publish_recorded` -> `source_stat_revision = None` -> fails closed!
    {
        let fix = fixture("same-tick-hash-hint");
        let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);
        // Simulate prior `from_match` write at S1 with a DIFFERENT applied_projection_hash
        // (same-size, same-tick external edit replaced bytes without moving stat).
        conn.execute(
            "INSERT INTO library_track_management_state \
             (local_track_id, managed_root_id, applied_projection_hash, written_sha256, \
              written_stat_revision, last_outcome, last_managed_at) \
             VALUES ('track-a', 'music', 'deadbeef', 'deadbeef', ?1, 'managed', 1000)",
            [&rev_s1],
        )
        .unwrap();

        let mut item = plan_item(
            "track-a",
            "staging/a.flac",
            "moved/a.flac",
            fp,
            PlanKind::Move,
        );
        item.managed_updates = TagUpdates::new();
        item.capabilities = vec![Capability::SameRootMove];
        item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
        let bundle = plan_bundle("bundle-same-tick-hint", vec![item]);
        let (sealed, live) = seal(&bundle);
        let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
        assert_eq!(
            open_publisher(&fix).publish(&sealed, &live, &docs).unwrap(),
            PublishOutcome::Committed
        );

        let rev_after: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let loud_rev: String = conn
            .query_row(
                "SELECT stat_revision FROM library_loudness_measurements WHERE local_track_id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            rev_after, "",
            "same-size/same-tick edit caught by hash_hint must fail closed"
        );
        assert_eq!(loud_rev, rev_s1);
    }

    // 4) TOCTOU / forged `live_fp.stat`: passing stale `live.fingerprints[id].stat = Some(S1)`
    //    while disk has `S2 != S1` (same bytes) fails in `prepare()` with
    //    `PublishError::Validation` and unwinds cleanly before any files move!
    {
        let fix = fixture("toctou-forged-live-stat");
        let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let src_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
        let stat_s1 = publish::paths::FileStat::read(&src_path).unwrap();
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");

        // Touch mtime on disk to S2 != S1 while keeping bytes identical.
        set_file_mtime_ns(&src_path, stat_s1.mtime_ns + 3_000_000_000);

        let mut item = plan_item(
            "track-a",
            "staging/a.flac",
            "moved/a.flac",
            fp.clone(),
            PlanKind::Move,
        );
        item.managed_updates = TagUpdates::new();
        item.capabilities = vec![Capability::SameRootMove];
        item.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
        // Also forge `source_stat_revision` on the input plan to verify overwrite.
        item.source_stat_revision = Some(rev_s1);
        let bundle = plan_bundle("bundle-toctou", vec![item]);
        let (sealed, mut live) = seal(&bundle);
        // Forge stale `live_fp.stat = Some(stat_s1)` (simulating TOCTOU between live_seal & prepare).
        live.fingerprints.get_mut("track-a").unwrap().stat = Some(stat_s1);
        let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);

        let err = open_publisher(&fix)
            .publish(&sealed, &live, &docs)
            .expect_err("TOCTOU stat mismatch in prepare() must fail closed");
        assert!(
            matches!(err, PublishError::Validation(_)),
            "expected PublishError::Validation, got {err:?}"
        );
        assert!(
            src_path.exists(),
            "source must remain untouched after unwind"
        );
        assert!(
            !fix.sandbox
                .resolve("music", "moved/a.flac")
                .unwrap()
                .exists(),
            "destination must not exist after TOCTOU unwind"
        );
    }

    // 5) Chained pre-scan publish: Publish #1 over S2 != S1 sets `stat_revision = ""`,
    //    and Publish #2 (pure move before scan runs) keeps `stat_revision = ""`
    //    (cannot accidentally bless unscanned bytes on a second move).
    {
        let fix = fixture("chained-prescan-publish");
        let _fp_a = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
        let conn = open_db(&fix);
        let rev_s1 = sync_track_disk_stat(&fix, &conn, "track-a", "staging/a.flac");
        seed_loudness_and_sound_at(&conn, "track-a", &rev_s1);

        // External edit -> Publish #1 sets stat_revision = "".
        let fp_b = write_fixture_source(&fix, "music", "staging/a.flac", "flac_full_02.flac");
        let mut item1 = plan_item(
            "track-a",
            "staging/a.flac",
            "mid/a.flac",
            fp_b.clone(),
            PlanKind::Move,
        );
        item1.managed_updates = TagUpdates::new();
        item1.capabilities = vec![Capability::SameRootMove];
        item1.sealed.as_mut().unwrap().stat_revision = rev_s1.clone();
        let bundle1 = plan_bundle("bundle-chain-1", vec![item1]);
        let (s1_p, l1_p) = seal(&bundle1);
        let docs = BTreeMap::from([("track-a".to_owned(), TagDocument::empty())]);
        assert_eq!(
            open_publisher(&fix).publish(&s1_p, &l1_p, &docs).unwrap(),
            PublishOutcome::Committed
        );
        let rev_after_1: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rev_after_1, "");

        // Publish #2 before scan runs (sealed with `stat_revision == ""`):
        // must remain fail-closed (`stat_revision == ""`, no carry-forward).
        let mut item2 = plan_item(
            "track-a",
            "mid/a.flac",
            "final/a.flac",
            fp_b,
            PlanKind::Move,
        );
        item2.managed_updates = TagUpdates::new();
        item2.capabilities = vec![Capability::SameRootMove];
        item2.sealed.as_mut().unwrap().stat_revision = String::new();
        let bundle2 = plan_bundle("bundle-chain-2", vec![item2]);
        let (s2_p, l2_p) = seal(&bundle2);
        assert_eq!(
            open_publisher(&fix).publish(&s2_p, &l2_p, &docs).unwrap(),
            PublishOutcome::Committed
        );
        let rev_after_2: String = conn
            .query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = 'track-a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            rev_after_2, "",
            "second pre-scan move must remain fail-closed until scan runs"
        );
    }
}

#[tokio::test]
async fn management_apply_scan_unsettled_written_roots_respects_source_stat_freshness() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::{ApplyRequest, Management, PreviewRequest};
    use droppedneedle_library::management::settings as lm;

    for externally_edited in [false, true] {
        let tag = if externally_edited {
            "mgmt-apply-ext-edit"
        } else {
            "mgmt-apply-clean"
        };
        let h = AncestorImportHarness::start(tag).await;
        // Rename-only profile (no tag/artwork writes -> pure move!).
        let mut lm_settings = h.setup.settings.store().get::<LibraryManagement>().unwrap();
        for profile in &mut lm_settings.profiles {
            if profile.id == lm::PICARD_ORGANIZER_PROFILE_ID {
                profile.metadata.enabled = false;
                profile.genres.enabled = false;
                profile.artwork.embedded_enabled = false;
                profile.artwork.external_enabled = false;
                profile.organization.rename_enabled = true;
                profile.organization.move_enabled = true;
            }
        }
        h.setup.settings.store().save_blocking(lm_settings).unwrap();

        let file_path = h.seed_music_fixture("unsorted/01.flac", "flac_full_01.flac");
        h.rescan().await;
        let (track_id, album_id): (String, String) = h
            .setup
            .db
            .read_blocking("test.mgmt_ids", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT id, local_album_id FROM local_tracks",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        let rev_s1: String = h
            .setup
            .db
            .read_blocking("test.mgmt_rev", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                    [&track_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        h.setup
            .db
            .write_blocking(Lane::Background, "test.mgmt_seed_loud", |tx| {
                seed_loudness_and_sound_at(tx, &track_id, &rev_s1);
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .unwrap();

        if externally_edited {
            // Mutate mtime without scanning (S2 != S1).
            let stat = publish::paths::FileStat::read(&file_path).unwrap();
            set_file_mtime_ns(&file_path, stat.mtime_ns + 5_000_000_000);
        }

        let management = Management::new(&h.setup);
        let settings_rev =
            lm::settings_revision(&h.setup.settings.store().get::<LibraryManagement>().unwrap());
        let handle = management
            .create_preview(
                PreviewRequest {
                    selection: Selection {
                        kind: SelectionKind::Albums,
                        ids: vec![album_id],
                        catalog_filter: None,
                    },
                    profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                    expected_settings_revision: settings_rev,
                    expected_policy_revision: h.setup.core.policy_revision().unwrap(),
                    idempotency_key: Some(format!("preview-{tag}")),
                    target_root_id: None,
                    overrides: None,
                    include_organized: true,
                    fetch_online: false,
                    stale_rules_only: false,
                },
                "admin",
            )
            .unwrap();
        let worker = Management::new(&h.setup);
        assert!(
            tokio::task::spawn_blocking(move || worker.run_next("test-worker"))
                .await
                .unwrap()
                .unwrap()
        );
        let detail = management.detail(&handle.job_id).unwrap();

        h.setup.dirty.clear(&["music".to_owned()]);
        let scan_before = h.setup.wakeups.revision("scan");

        management
            .apply(
                &handle.job_id,
                ApplyRequest {
                    preview_token: handle.preview_token,
                    expected_row_revision: detail.job.row_revision,
                    idempotency_key: format!("apply-{tag}"),
                    confirmation: true,
                    selection: None,
                },
                "admin",
            )
            .unwrap();
        let worker2 = Management::new(&h.setup);
        assert!(
            tokio::task::spawn_blocking(move || worker2.run_next("test-worker"))
                .await
                .unwrap()
                .unwrap()
        );

        let rev_after: String = h
            .setup
            .db
            .read_blocking("test.mgmt_rev_after", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(conn.query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                    [&track_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        if externally_edited {
            assert_eq!(rev_after, "");
            assert!(
                h.setup.dirty.list().contains(&"music".to_owned()),
                "Management pure move over S2 != S1 must mark root dirty via scan_unsettled_written_roots"
            );
            assert!(h.setup.wakeups.revision("scan") > scan_before);
        } else {
            assert!(!rev_after.is_empty());
            assert!(
                h.setup.dirty.is_empty(),
                "clean Management pure move must leave dirty empty (0 rescans)"
            );
        }
    }
}

#[test]
fn publish_cell_prepare_session_does_not_hold_publish_rwlock() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::wiring::{
        LibraryCore, LibraryPorts, LibrarySetup, NoopTrackRetargeter,
    };
    use droppedneedle_providers::Providers;
    use std::sync::{Arc, mpsc};

    let fix = fixture("publish-lock-free-prep");
    let bin_dir = fix.dir.join("configured-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let db = restart(&fix);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut config = droppedneedle_kernel::config::AppConfig::with_root(0, &fix.dir);
    config.library_db_path = fix.db_path.clone();
    let platform = runtime.block_on(
        crate::common::TestPlatform::on(&db, &fix.dir)
            .config(config)
            .clock(Arc::new(ManualClock::at(60 * 86_400_000)))
            .build(),
    );
    let bin_path_str = bin_dir.to_string_lossy().into_owned();
    platform
        .settings
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = bin_path_str;
                Ok(stored)
            },
        )
        .unwrap();

    // Gate DownloadTrees with a deterministic channel barrier so we can observe
    // whether `PublishCell`'s global RwLock is held during session preparation.
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let gate_enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate_enabled_cb = Arc::clone(&gate_enabled);
    let downloads: publish::bin::DownloadTrees = Arc::new(move || {
        if gate_enabled_cb.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
        }
        Some(Vec::new())
    });

    let queue = JobQueue::new(db.clone(), Arc::new(SystemClock));
    let core = LibraryCore::build(
        &platform,
        queue.clone(),
        downloads,
        Arc::new(NoopTrackRetargeter),
    )
    .unwrap();
    let mut outbound = crate::common::closed_outbound();
    outbound.identify_providers = droppedneedle::bootstrap::Port::given(Arc::new(
        droppedneedle_library::test_support::FakeProviders::default(),
    ));
    outbound.contribution_providers = droppedneedle::bootstrap::Port::given(
        crate::common::library::ScriptedContrib::default().providers(),
    );
    let providers = Arc::new(Providers::unpaced(Arc::new(
        droppedneedle_providers::test_support::ScriptedWire::new(),
    )));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let endpoints = outbound.library(&providers, mb_source.clone(), platform.clock.clone());
    let setup = LibrarySetup::build(
        &platform,
        providers,
        mb_source,
        queue,
        endpoints,
        LibraryPorts {
            enrichment: Arc::new(crate::common::library::NoEnrichment::over(&platform)),
            scan_completed: Arc::new(|| {}),
            core,
        },
    )
    .unwrap();

    setup
        .scans
        .add_root(
            Some("music".to_owned()),
            fix.dir.join("music").to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .unwrap();

    // Enable the barrier and trigger `publish_tick` on a worker thread.
    gate_enabled.store(true, std::sync::atomic::Ordering::SeqCst);
    let publishing = setup.publishing.clone();
    let worker = std::thread::spawn(move || publishing.publish_tick());

    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("worker entered DownloadTrees during session prep");

    // While session preparation is paused in FS/settings work, the global
    // `publish` RwLock must NOT be held for reading OR writing.
    let read_unblocked = setup.publish.try_read().is_ok();
    let write_unblocked = setup.publish.try_write().is_ok();

    let _ = release_tx.send(());
    worker.join().unwrap().unwrap();

    assert!(
        read_unblocked && write_unblocked,
        "PublishCell RwLock must not be held during session preparation (read_unblocked={read_unblocked}, write_unblocked={write_unblocked})"
    );
}

#[test]
fn publish_cell_try_read_contention_toctou_non_downgrade_and_erofs_marker() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryRoot as StoredRoot, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::publish::session::PluginFileRefusal;
    use droppedneedle_library::wiring::{
        LibraryCore, LibraryPorts, LibrarySetup, NoopTrackRetargeter,
    };
    use droppedneedle_providers::Providers;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    let fix = fixture("publish-toctou-and-erofs");
    let bin_dir = fix.dir.join("configured-bin");
    let music2_dir = fix.dir.join("music2");
    let music3_dir = fix.dir.join("music3");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&music2_dir).unwrap();
    std::fs::create_dir_all(&music3_dir).unwrap();
    let db = restart(&fix);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut config = droppedneedle_kernel::config::AppConfig::with_root(0, &fix.dir);
    config.library_db_path = fix.db_path.clone();
    let platform = runtime.block_on(
        crate::common::TestPlatform::on(&db, &fix.dir)
            .config(config)
            .clock(Arc::new(ManualClock::at(60 * 86_400_000)))
            .build(),
    );
    let bin_path_str = bin_dir.to_string_lossy().into_owned();
    platform
        .settings
        .update_blocking::<LibraryManagement, String, _>(
            DurableLane::Foreground,
            move |mut stored| {
                stored.recycle_bin_path = bin_path_str;
                Ok(stored)
            },
        )
        .unwrap();

    let download_calls = Arc::new(AtomicUsize::new(0));
    let pause_once = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let download_calls_cb = Arc::clone(&download_calls);
    let pause_once_cb = Arc::clone(&pause_once);
    let downloads: publish::bin::DownloadTrees = Arc::new(move || {
        download_calls_cb.fetch_add(1, Ordering::SeqCst);
        if pause_once_cb.swap(false, Ordering::SeqCst) {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
        }
        Some(Vec::new())
    });

    let queue = JobQueue::new(db.clone(), Arc::new(SystemClock));
    let core = LibraryCore::build(
        &platform,
        queue.clone(),
        downloads,
        Arc::new(NoopTrackRetargeter),
    )
    .unwrap();
    let mut outbound = crate::common::closed_outbound();
    outbound.identify_providers = droppedneedle::bootstrap::Port::given(Arc::new(
        droppedneedle_library::test_support::FakeProviders::default(),
    ));
    outbound.contribution_providers = droppedneedle::bootstrap::Port::given(
        crate::common::library::ScriptedContrib::default().providers(),
    );
    let providers = Arc::new(Providers::unpaced(Arc::new(
        droppedneedle_providers::test_support::ScriptedWire::new(),
    )));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let endpoints = outbound.library(&providers, mb_source.clone(), platform.clock.clone());
    let setup = LibrarySetup::build(
        &platform,
        providers,
        mb_source,
        queue,
        endpoints,
        LibraryPorts {
            enrichment: Arc::new(crate::common::library::NoEnrichment::over(&platform)),
            scan_completed: Arc::new(|| {}),
            core,
        },
    )
    .unwrap();

    // 0. Unopened cell rejects stale `reg_v0` once `reg_v1` is live (refreshed only).
    let reg_v0 = setup.core.live_registry();
    let music_path = fix.dir.join("music").to_string_lossy().into_owned();
    platform
        .settings
        .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
            let mut settings = stored.into_inner();
            settings.library_roots.push(StoredRoot {
                id: "music".to_owned(),
                path: music_path,
                label: "music".to_owned(),
                policy: IdentificationPolicy::Automatic,
                rules: Vec::new(),
            });
            Ok(settings)
        })
        .unwrap();
    let reg_v1 = setup.core.refresh_registry();
    assert!(
        !setup.core.test_try_read_open_publish(&reg_v0).unwrap(),
        "try_read_open_publish must reject stale reg_v0 on an unopened cell"
    );
    assert!(
        !setup.core.test_open_publish_has_root("music"),
        "cell stays unopened after stale try_read_open_publish"
    );
    let (opened_music, _) = setup
        .core
        .test_read_open_publish_state(&reg_v0, "music")
        .unwrap();
    assert!(
        opened_music,
        "read_open_publish(&reg_v0) must converge forward onto live reg_v1"
    );

    // 2. Fast contention check in `try_read_open_publish`: while a writer holds
    //    `setup.publish.write()`, `try_read_open_publish` returns `Ok(None)`
    //    immediately with ZERO `DownloadTrees` / `prepare_session` invocations.
    {
        let _write_guard = setup.publish.write().unwrap();
        let calls_before = download_calls.load(Ordering::SeqCst);
        let got = setup.core.test_try_read_open_publish(&reg_v1).unwrap();
        assert!(
            !got,
            "try_read_open_publish must return None under write lock"
        );
        assert_eq!(
            download_calls.load(Ordering::SeqCst),
            calls_before,
            "try_read_open_publish must skip prepare_session when publish.write() is held"
        );
    }

    // 3. TOCTOU non-downgrade: Thread A starts `read_open_publish(&reg_v1)` and
    //    pauses inside lock-free `prepare_session`. While paused, Thread B adds
    //    `music2` (`reg_v2`) and opens `PublishCell` at `reg_v2`. When Thread A
    //    resumes, `PublishCell` must stay at `reg_v2` (no downgrade, no livelock).
    pause_once.store(true, Ordering::SeqCst);
    let core_a = setup.core.clone();
    let reg_v1_clone = reg_v1.clone();
    let thread_a =
        std::thread::spawn(move || core_a.test_read_open_publish_state(&reg_v1_clone, "music2"));
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("Thread A paused inside DownloadTrees");

    // Hold `.publish.read()` concurrently while Thread A is in `prepare_session`,
    // proving readers are unblocked, then drop it and install `reg_v2`.
    {
        let _reader = setup
            .publish
            .try_read()
            .expect("readers must not be blocked by lock-free prepare_session");
    }
    setup
        .scans
        .add_root(
            Some("music2".to_owned()),
            music2_dir.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .unwrap();
    assert!(
        setup.core.test_open_publish_has_root("music2"),
        "reg_v2 installed music2"
    );

    // Unpause Thread A: it must converge cleanly onto `reg_v2` without downgrading.
    release_tx.send(()).unwrap();
    let (saw_music2, bins_unknown) = thread_a.join().unwrap().unwrap();
    assert!(
        saw_music2,
        "stale reg_v1 caller must converge onto live reg_v2 instead of downgrading"
    );
    assert_eq!(bins_unknown, None);
    assert!(
        setup.core.test_open_publish_has_root("music2"),
        "PublishCell must still hold reg_v2 (music2 present)"
    );

    // 3b. Multi-edit non-downgrade: `reg_v1 -> reg_v2 (installed) -> reg_v3 (refreshed only)`.
    //     Neither `try_read_open_publish(&reg_v1)` nor `read_open_publish(&reg_v1)` may
    //     downgrade `PublishCell` from `reg_v2` back to `reg_v1`.
    let music3_path = music3_dir.to_string_lossy().into_owned();
    platform
        .settings
        .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
            let mut settings = stored.into_inner();
            settings.library_roots.push(StoredRoot {
                id: "music3".to_owned(),
                path: music3_path,
                label: "music3".to_owned(),
                policy: IdentificationPolicy::Automatic,
                rules: Vec::new(),
            });
            Ok(settings)
        })
        .unwrap();
    let _reg_v3 = setup.core.refresh_registry();
    assert!(
        setup.core.test_open_publish_has_root("music2")
            && !setup.core.test_open_publish_has_root("music3"),
        "reg_v3 refreshed only: PublishCell must still hold reg_v2 before stale callers run"
    );
    assert!(
        !setup.core.test_try_read_open_publish(&reg_v1).unwrap(),
        "try_read_open_publish(&reg_v1) must reject stale snapshot instead of downgrading reg_v2"
    );
    assert!(
        setup.core.test_open_publish_has_root("music2")
            && !setup.core.test_open_publish_has_root("music3"),
        "PublishCell must stay at reg_v2 after stale try_read_open_publish(&reg_v1)"
    );
    let (saw_music3, bins_unknown_v3) = setup
        .core
        .test_read_open_publish_state(&reg_v1, "music3")
        .unwrap();
    assert!(
        saw_music3 && setup.core.test_open_publish_has_root("music2"),
        "read_open_publish(&reg_v1) must converge forward onto reg_v3 without downgrading"
    );
    assert_eq!(bins_unknown_v3, None);

    // 3c. `try_add_plugin_file` honors `terms.deadline` on concurrent revision retries.
    {
        pause_once.store(true, Ordering::SeqCst);
        let core_p = setup.core.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let deadline = std::time::Instant::now();
        let plugin_thread = std::thread::spawn(move || {
            core_p.add_plugin_file(
                "test-plugin",
                "Artist/Album/01.flac",
                b"audio".to_vec(),
                deadline,
                &cancelled,
                &|_, _| Ok(true),
                &|_, _, _| Ok(()),
            )
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("plugin add paused inside DownloadTrees");
        platform
            .settings
            .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
                let mut settings = stored.into_inner();
                if let Some(root) = settings.library_roots.last_mut() {
                    root.label = "Music 3".to_owned();
                }
                Ok(settings)
            })
            .unwrap();
        release_tx.send(()).unwrap();
        let err = plugin_thread
            .join()
            .unwrap()
            .expect_err("expired deadline on concurrent library settings edit must return Busy");
        assert!(
            matches!(err, PluginFileRefusal::Busy),
            "expected PluginFileRefusal::Busy, got {err:?}"
        );
    }

    // 4. Read-only configured bin (`0o555`): marker write fails cleanly outside
    //    the publish lock, yielding `BinsUnknown::Unreachable`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ro_bin = fix.dir.join("ro-bin");
        std::fs::create_dir_all(&ro_bin).unwrap();
        std::fs::set_permissions(&ro_bin, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ro_bin_str = ro_bin.to_string_lossy().into_owned();
        platform
            .settings
            .update_blocking::<LibraryManagement, String, _>(
                DurableLane::Foreground,
                move |mut stored| {
                    stored.recycle_bin_path = ro_bin_str;
                    Ok(stored)
                },
            )
            .unwrap();
        let reg_v3 = setup.core.live_registry();
        let state = setup.core.test_read_open_publish_state(&reg_v3, "music2");
        // Restore writable mode before ScratchDir cleanup so drop never fails.
        let _ = std::fs::set_permissions(&ro_bin, std::fs::Permissions::from_mode(0o755));
        let (has_music2, bins_unknown) = state.unwrap();
        assert!(has_music2);
        // When running as root (uid 0), 0o555 is still writable, so only assert
        // `Unreachable` for non-root test runs.
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(
                bins_unknown,
                Some(publish::bin::BinsUnknown::Unreachable),
                "unwritable configured bin must surface BinsUnknown::Unreachable"
            );
        }
    }
}

/// Recycle-bin expiry skips wedged roots in `for_expiry_skipping` / `expiry_sandbox`
/// (never calling `canonicalize` or scanning `<wedged>/.recycle`) and prepares its
/// sandbox completely outside `publish.write()`.
#[test]
fn recycle_bin_expiry_skips_wedged_root_and_prepares_outside_publish_lock() {
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_library::scan::pool::RootWait;
    use droppedneedle_library::wiring::{
        LibraryCore, LibraryPorts, LibrarySetup, NoopTrackRetargeter,
    };
    use droppedneedle_providers::Providers;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;

    let fix = fixture("expiry-wedged-lock-free");
    let hung_dir = fix.dir.join("hung");
    std::fs::create_dir_all(&hung_dir).unwrap();
    // Broken symlink at `hung/.recycle`: if expiry did not skip wedged `hung`,
    // `choose()` would flag it unusable instead of dropping it as unresponsive.
    #[cfg(unix)]
    std::os::unix::fs::symlink(fix.dir.join("missing-target"), hung_dir.join(".recycle")).unwrap();

    let db = restart(&fix);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut config = droppedneedle_kernel::config::AppConfig::with_root(0, &fix.dir);
    config.library_db_path = fix.db_path.clone();
    let platform = runtime.block_on(
        crate::common::TestPlatform::on(&db, &fix.dir)
            .config(config)
            .clock(Arc::new(ManualClock::at(60 * 86_400_000)))
            .build(),
    );

    let pause_on_call = Arc::new(AtomicUsize::new(0));
    let call_count = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let pause_on_call_cb = Arc::clone(&pause_on_call);
    let call_count_cb = Arc::clone(&call_count);
    let downloads: publish::bin::DownloadTrees = Arc::new(move || {
        let n = call_count_cb.fetch_add(1, Ordering::SeqCst) + 1;
        if pause_on_call_cb.load(Ordering::SeqCst) == n {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
        }
        Some(Vec::new())
    });

    let queue = JobQueue::new(db.clone(), Arc::new(SystemClock));
    let core = LibraryCore::build(
        &platform,
        queue.clone(),
        downloads,
        Arc::new(NoopTrackRetargeter),
    )
    .unwrap();
    let mut outbound = crate::common::closed_outbound();
    outbound.identify_providers = droppedneedle::bootstrap::Port::given(Arc::new(
        droppedneedle_library::test_support::FakeProviders::default(),
    ));
    outbound.contribution_providers = droppedneedle::bootstrap::Port::given(
        crate::common::library::ScriptedContrib::default().providers(),
    );
    let providers = Arc::new(Providers::unpaced(Arc::new(
        droppedneedle_providers::test_support::ScriptedWire::new(),
    )));
    let mb_source = providers.musicbrainz.live_source(platform.settings.live());
    let endpoints = outbound.library(&providers, mb_source.clone(), platform.clock.clone());
    let setup = LibrarySetup::build(
        &platform,
        providers,
        mb_source,
        queue,
        endpoints,
        LibraryPorts {
            enrichment: Arc::new(crate::common::library::NoEnrichment::over(&platform)),
            scan_completed: Arc::new(|| {}),
            core,
        },
    )
    .unwrap();

    setup
        .scans
        .add_root(
            Some("music".to_owned()),
            fix.dir.join("music").to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .unwrap();
    setup
        .scans
        .add_root(
            Some("hung".to_owned()),
            hung_dir.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .unwrap();

    // 1. Wedge `hung` in the shared `BlockingPool`.
    let (wedge_entered_tx, wedge_entered_rx) = mpsc::channel::<()>();
    let (wedge_release_tx, wedge_release_rx) = mpsc::channel::<()>();
    let pool = setup.core.test_io_pool().clone();
    let hung_clone = hung_dir.clone();
    runtime.block_on(async {
        let handle = pool
            .start_root(
                hung_clone,
                "hung",
                "test_wedge",
                RootWait::SkipIfBusy,
                Duration::from_secs(5),
                None,
                move || {
                    let _ = wedge_entered_tx.send(());
                    let _ = wedge_release_rx.recv();
                },
            )
            .await
            .unwrap();
        wedge_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wedged thread entered");
        handle.mark_wedged_and_detach();
    });
    assert!(pool.is_root_wedged(&hung_dir));

    // 2. While `hung` is wedged with a broken `.recycle` symlink, verify
    //    `for_expiry_skipping` drops `hung` specifically because its library
    //    folder is not responding (proving `choose()` skipped `symlink_metadata`
    //    via `root.real.is_none()` instead of moving it to `choice.unusable`).
    let bins_probe = publish::bin::BinSource::new(
        db.clone(),
        platform.clock.clone(),
        platform.settings.live(),
        platform.settings.live(),
        Arc::new(|| Some(Vec::new())),
    );
    let (kept_bins, dropped_reasons) = bins_probe
        .for_expiry_skipping(&setup.core.live_registry(), &|p| pool.is_root_wedged(p))
        .expect("for_expiry_skipping succeeds with healthy root");
    assert!(
        kept_bins.iter().any(|bin| bin.id.contains("music")),
        "healthy root's .recycle bin must stay kept: {kept_bins:?}"
    );
    assert!(
        !kept_bins.iter().any(|bin| bin.id.contains("hung")),
        "wedged root's .recycle bin must not stay kept: {kept_bins:?}"
    );
    assert!(
        dropped_reasons
            .iter()
            .any(|line| line.contains("hung") && line.contains("not responding")),
        "wedged root must be dropped as not responding, not marked unusable: {dropped_reasons:?}"
    );

    // 2b. Remove the broken `.recycle` symlink while `hung` is still wedged so
    //     `expiry_sandbox()` would include `hung` unless it skips wedged roots.
    #[cfg(unix)]
    std::fs::remove_file(hung_dir.join(".recycle")).unwrap();

    let sandbox = setup
        .publishing
        .expiry_sandbox()
        .expect("expiry_sandbox builds with healthy root");
    let bin_ids: Vec<&str> = sandbox
        .bins()
        .unwrap()
        .iter()
        .map(|bin| bin.id.as_str())
        .collect();
    assert!(
        bin_ids.iter().any(|id| id.contains("music")),
        "healthy root's .recycle bin must stay in expiry sandbox: {bin_ids:?}"
    );
    assert!(
        !bin_ids.iter().any(|id| id.contains("hung")),
        "wedged root's .recycle bin must be skipped by expiry sandbox: {bin_ids:?}"
    );

    // 3. `recycle_expiry_tick` prepares `expiry_sandbox()` BEFORE acquiring `publish.write()`.
    //    Pause on the 2nd DownloadTrees call (the `prepare_and_hold` sandbox prep before
    //    the final hold) and verify `publish.try_write()` succeeds while paused.
    call_count.store(0, Ordering::SeqCst);
    pause_on_call.store(2, Ordering::SeqCst);
    let publishing = setup.publishing.clone();
    let expiry_thread = std::thread::spawn(move || publishing.recycle_expiry_tick(&|| true));
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("expiry prepare_and_hold paused inside DownloadTrees");
    {
        let _write_guard = setup
            .publish
            .try_write()
            .expect("expiry sandbox prep must not hold publish.write()");
    }
    release_tx.send(()).unwrap();
    let report = expiry_thread.join().unwrap().unwrap();
    assert!(report.finished, "expiry pass completes cleanly");

    // 4. Unwedge `hung` and confirm `expiry_sandbox()` now includes both roots.
    pause_on_call.store(0, Ordering::SeqCst);
    wedge_release_tx.send(()).unwrap();
    runtime.block_on(pool.wait_root_clear(&hung_dir));
    assert!(!pool.is_root_wedged(&hung_dir));
    let recovered_sandbox = setup
        .publishing
        .expiry_sandbox()
        .expect("expiry_sandbox rebuilds after hung root recovers");
    let recovered_ids: Vec<&str> = recovered_sandbox
        .bins()
        .unwrap()
        .iter()
        .map(|bin| bin.id.as_str())
        .collect();
    assert!(
        recovered_ids.iter().any(|id| id.contains("music")),
        "healthy root's .recycle bin stays present after recovery: {recovered_ids:?}"
    );
    assert!(
        recovered_ids.iter().any(|id| id.contains("hung")),
        "recovered root's .recycle bin must rejoin expiry sandbox: {recovered_ids:?}"
    );
}

/// Adopted files with `normalize_tags: true` must still run `stage_normalized_tags`'s
/// `planned_before` verification (failing closed on mismatched/missing `docs`) while
/// skipping undo snapshot persistence for adoptions.
#[test]
fn adopted_normalize_tags_verifies_planned_before() {
    let fix = fixture("adopt-norm-verify");
    let flac_bytes = std::fs::read(fixtures_dir().join("management_full.flac")).unwrap();
    let mut id3_prefix = Vec::new();
    let frame_body = b"\x00Legacy";
    let frame_len = frame_body.len() as u32;
    let tag_size = 10 + frame_len;
    id3_prefix.extend_from_slice(b"ID3\x03\x00\x00");
    id3_prefix.push(((tag_size >> 21) & 0x7f) as u8);
    id3_prefix.push(((tag_size >> 14) & 0x7f) as u8);
    id3_prefix.push(((tag_size >> 7) & 0x7f) as u8);
    id3_prefix.push((tag_size & 0x7f) as u8);
    id3_prefix.extend_from_slice(b"TIT2");
    id3_prefix.extend_from_slice(&frame_len.to_be_bytes());
    id3_prefix.extend_from_slice(&[0, 0]);
    id3_prefix.extend_from_slice(frame_body);

    let mut original_bytes = Vec::with_capacity(id3_prefix.len() + flac_bytes.len());
    original_bytes.extend_from_slice(&id3_prefix);
    original_bytes.extend_from_slice(&flac_bytes);

    let fp = write_source(&fix, "music", "incoming/a.flac", &original_bytes);
    let src_path = fix.sandbox.resolve("music", "incoming/a.flac").unwrap();
    let make_adopt_item = |track_id: &str| {
        let mut item = plan_item(
            track_id,
            "incoming/a.flac",
            "organized/a.flac",
            fp.clone(),
            PlanKind::Move,
        );
        item.sealed = None;
        item.normalize_tags = true;
        item.managed_updates = TagUpdates::from_fields(BTreeMap::from([(
            "title".to_owned(),
            vec!["Adopted Healed Title".to_owned()],
        )]))
        .unwrap();
        item.adopt = Some(publish::planner::Adoption {
            policy: droppedneedle_library::scan::EffectivePolicy::Automatic,
            policy_revision: "rev-1".to_owned(),
            download_task_id: None,
            source_path: Some("/downloads/a.flac".to_owned()),
            ingest_source: "download".to_owned(),
            join: None,
            track: None,
            set_aside: false,
            holders: Vec::new(),
            copy_seal: None,
        });
        item
    };

    // 1. Empty/mismatched `docs` on an adopted item with `normalize_tags: true` MUST fail closed.
    let bad_bundle = plan_bundle("bundle-adopt-norm-bad", vec![make_adopt_item("adopt-1")]);
    let (sealed_bad, live_bad) = seal(&bad_bundle);
    let publisher = open_publisher(&fix);
    let err = publisher
        .publish(&sealed_bad, &live_bad, &BTreeMap::new())
        .expect_err("adopted normalize_tags with empty docs must fail planned_before verification");
    assert!(
        matches!(err, PublishError::Validation(ref detail) if detail.message.contains("repaired tags for track")),
        "expected Validation mentioning repaired tags mismatch, got {err:?}"
    );
    assert!(
        !fix.sandbox
            .resolve("music", "organized/a.flac")
            .unwrap()
            .exists(),
        "failed adopt must not place destination file"
    );

    // 2. Populated `docs` matching `document_for_write(..., true)` succeeds, heals the FLAC,
    //    and creates ZERO undo snapshot rows.
    let good_item = make_adopt_item("adopt-2");
    let expected_before = publish::staging::document_for_write(
        track_file(&src_path),
        &good_item.managed_updates,
        true,
    )
    .unwrap();
    let good_bundle = plan_bundle("bundle-adopt-norm-ok", vec![good_item]);
    let (sealed_good, live_good) = seal(&good_bundle);
    let docs = BTreeMap::from([("adopt-2".to_owned(), expected_before)]);
    publisher
        .publish(&sealed_good, &live_good, &docs)
        .expect("adopted normalize_tags with matching planned_before succeeds");

    let dest_path = fix.sandbox.resolve("music", "organized/a.flac").unwrap();
    let healed = std::fs::read(&dest_path).unwrap();
    assert!(
        healed.starts_with(b"fLaC"),
        "ID3v2 prefix stripped on adopt"
    );
    let conn = open_db(&fix);
    let snap_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_publish_snapshots WHERE track_id = 'adopt-2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(snap_count, 0, "adoptions must still skip undo snapshots");
}

/// Edition cover undo covers:
/// 1. Full Edition -> Undo #1 -> Undo #2 -> Undo #3 -> Baseline Restore round-trip
///    restoring exact cover bytes at every step with zero migration.
/// 2. Missing/unreachable recycle bin during cover undo and baseline restore fails
///    immediately with HTTP 409 `BinsUnknown` rather than an empty `recycle_to`.
/// 3. Blocked/`Gone` cover-owner track surfaces the orphaned cover path.
#[test]
fn cover_undo_gone_track_missing_bin_and_undo_of_undo() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Full 3-step cover undo round-trip + Baseline Restore.
    let fix = fixture("cover-undo-chain");
    let archive_sha = undo_put(&fix, ARCHIVE_COVER);
    let fp = write_fixture_source(&fix, "music", "staging/a.flac", "management_full.flac");
    let cover_path = fix.sandbox.resolve("music", "staging/cover.jpg").unwrap();
    std::fs::write(&cover_path, IMPORTED_COVER).unwrap();
    let bin = fix.dir.join("bin/entry/cover.jpg");
    let mut item = plan_item(
        "track-a",
        "staging/a.flac",
        "staging/a.flac",
        fp,
        PlanKind::SamePath,
    );
    item.override_revision = 0;
    item.outputs.push(publish::GeneratedOutput {
        dest_root: "music".to_owned(),
        dest_rel: "staging/cover.jpg".to_owned(),
        sha256: archive_sha,
        size: ARCHIVE_COVER.len() as u64,
        kind: OutputKind::Artwork,
        replaces: Some(publish::Replacement {
            sha256: sha256_hex(IMPORTED_COVER),
            track_id: None,
            recycle_to: bin.display().to_string(),
        }),
        put_back: false,
    });
    let bundle = plan_bundle("bundle-cover-b1", vec![item]);
    let src_path = fix.sandbox.resolve("music", "staging/a.flac").unwrap();
    let before_doc = publish::staging::document_for_write(
        track_file(&src_path),
        &bundle.items[0].managed_updates,
        false,
    )
    .unwrap();
    let docs = BTreeMap::from([("track-a".to_owned(), before_doc)]);
    let (sealed, live) = seal(&bundle);
    open_publisher(&fix)
        .publish(&sealed, &live, &docs)
        .expect("B1 edition cover replace succeeds");
    assert_eq!(std::fs::read(&cover_path).unwrap(), ARCHIVE_COVER);

    let db = restart(&fix);
    runtime.block_on(async {
        let (platform, library) = fixture_library(&fix, &db).await;

        // Undo #1 (B2, undoing B1): ARCHIVE_COVER -> IMPORTED_COVER.
        let b2 = library
            .publishing
            .undo_bundle("bundle-cover-b1", None)
            .expect("Undo #1 succeeds");
        assert_eq!(
            std::fs::read(&cover_path).unwrap(),
            IMPORTED_COVER,
            "Undo #1 must restore imported cover"
        );

        // Undo #2 (B3, undoing B2): IMPORTED_COVER -> ARCHIVE_COVER.
        let b3 = library
            .publishing
            .undo_bundle(&b2.bundle_id, None)
            .expect("Undo #2 succeeds");
        assert_eq!(
            std::fs::read(&cover_path).unwrap(),
            ARCHIVE_COVER,
            "Undo #2 (undo of undo) must restore archive cover"
        );

        // Undo #3 (B4, undoing B3): ARCHIVE_COVER -> IMPORTED_COVER.
        let b4 = library
            .publishing
            .undo_bundle(&b3.bundle_id, None)
            .expect("Undo #3 succeeds");
        assert_eq!(
            std::fs::read(&cover_path).unwrap(),
            IMPORTED_COVER,
            "Undo #3 must restore imported cover again"
        );

        // Undo #4 (B5, undoing B4 -> ARCHIVE_COVER), then Baseline Restore -> IMPORTED_COVER.
        let b5 = library
            .publishing
            .undo_bundle(&b4.bundle_id, None)
            .expect("Undo #4 succeeds");
        assert_eq!(std::fs::read(&cover_path).unwrap(), ARCHIVE_COVER);

        // 2. Unreachable recycle bin while cover needs `giving_back`: BOTH undo_bundle and
        //    baseline_restore must fail with Conflict mentioning the recycle bin (BinsUnknown),
        //    never with "has no bin entry".
        let missing_bin = fix.dir.join("no-such-bin");
        let missing_str = missing_bin.to_string_lossy().into_owned();
        platform
            .settings
            .update_blocking::<LibraryManagement, String, _>(
                DurableLane::Foreground,
                move |mut stored| {
                    stored.recycle_bin_path = missing_str;
                    Ok(stored)
                },
            )
            .unwrap();

        let undo_err = library
            .publishing
            .undo_bundle(&b5.bundle_id, None)
            .err()
            .expect("undo replacing cover with missing bin must fail");
        assert!(
            matches!(
                undo_err,
                droppedneedle_library::service::ServiceError::Conflict { ref message }
                    if message.to_lowercase().contains("recycle bin")
                        && !message.contains("has no bin entry")
            ),
            "expected BinsUnknown conflict on undo, got {undo_err:?}"
        );

        let base_err = library
            .publishing
            .baseline_restore(&["track-a".to_owned()])
            .err()
            .expect("baseline restore replacing cover with missing bin must fail");
        assert!(
            matches!(
                base_err,
                droppedneedle_library::service::ServiceError::Conflict { ref message }
                    if message.to_lowercase().contains("recycle bin")
                        && !message.contains("has no bin entry")
            ),
            "expected BinsUnknown conflict on baseline restore, got {base_err:?}"
        );

        // Restore default bin and verify Baseline Restore from ARCHIVE_COVER -> IMPORTED_COVER.
        platform
            .settings
            .update_blocking::<LibraryManagement, String, _>(
                DurableLane::Foreground,
                |mut stored| {
                    stored.recycle_bin_path.clear();
                    Ok(stored)
                },
            )
            .unwrap();
        library
            .publishing
            .baseline_restore(&["track-a".to_owned()])
            .expect("baseline restore succeeds once bin is reachable");
        assert_eq!(
            std::fs::read(&cover_path).unwrap(),
            IMPORTED_COVER,
            "baseline restore from archive cover must restore original imported cover"
        );

        // 3. Uncommitted/compensated `put_back` output journal must be ignored by
        //    `undo_files` / `undo_bundle` rather than restoring a cover that never landed.
        db.write_blocking(
            droppedneedle_kernel::db::Lane::Foreground,
            "test.compensate_put_back_output",
            |conn| {
                let updated = conn.execute(
                    "UPDATE library_publish_journal SET state = 'compensated' \
                     WHERE bundle_id = ?1 AND kind = 'output'",
                    rusqlite::params![b4.bundle_id],
                )?;
                assert_eq!(updated, 1, "b4 must have one output journal row");
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .unwrap();
        library
            .publishing
            .undo_bundle(&b4.bundle_id, None)
            .expect("undoing bundle whose put_back output compensated still succeeds");
        assert_eq!(
            std::fs::read(&cover_path).unwrap(),
            IMPORTED_COVER,
            "compensated put_back output must be ignored instead of overwriting cover.jpg"
        );
    });
}

#[test]
fn verify_mismatch_emits_distinct_reason_code() {
    use droppedneedle_library::management::reasons;
    use droppedneedle_library::publish::staging;
    use droppedneedle_library::tags::save::Refusal;

    let mismatch_err = staging::map_refusal(Refusal::VerifyMismatch {
        detail: "unexpected frame PRIV changed".to_owned(),
    });
    assert!(
        matches!(mismatch_err, PublishError::VerifyMismatch(_)),
        "expected PublishError::VerifyMismatch, got {mismatch_err:?}"
    );
    let reason = reasons::from_publish(&mismatch_err);
    assert_eq!(reason.code, "TAG_VERIFY_MISMATCH", "{reason:?}");
    assert!(
        !reason.message.contains("PRIV") && !reason.action.contains("PRIV"),
        "TAG_VERIFY_MISMATCH must not leak frame diagnostics: {reason:?}"
    );
    assert!(
        reason.message.contains("left untouched")
            && reason.message.contains("post-write verification")
            && !reason.action.contains("Remove or fix the tag"),
        "TAG_VERIFY_MISMATCH copy must reflect post-write verification: {reason:?}"
    );

    let inventory_err = staging::map_refusal(Refusal::NoByteInventory {
        detail: "corrupt header".to_owned(),
    });
    assert!(
        matches!(inventory_err, PublishError::TagRefused(_)),
        "NoByteInventory must still map to PublishError::TagRefused, got {inventory_err:?}"
    );
    assert_eq!(reasons::from_publish(&inventory_err).code, "WRITE_FAILED");
}

#[test]
fn plan_preview_boundary_accepts_1000_and_rejects_1001() {
    use droppedneedle_library::publish::session::PreviewItemInput;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fix = fixture("plan-preview-1000-cap");
    let db = restart(&fix);
    let make_items = |count: usize| {
        (0..count)
            .map(|idx| PreviewItemInput {
                root_id: "music".to_owned(),
                rel_path: format!("Artist/Album/{idx:03}.flac"),
                dest_rel: None,
                managed_updates: BTreeMap::new(),
            })
            .collect::<Vec<_>>()
    };

    runtime.block_on(async {
        let (_platform, library) = fixture_library(&fix, &db).await;

        let over = library
            .publishing
            .plan_preview(PlanKind::SamePath, "album-missing", make_items(1001))
            .err()
            .expect("1001 items must fail the per-bundle file limit");
        match over {
            droppedneedle_library::service::ServiceError::InvalidInput { message } => {
                assert!(
                    message.contains("per-bundle file limit"),
                    "unexpected cap message: {message}"
                );
            }
            other => panic!("expected InvalidInput for 1001 items, got {other:?}"),
        }

        // 1,000 items passes the per-bundle cap gate and proceeds to the album identity check.
        let at_limit = library
            .publishing
            .plan_preview(PlanKind::SamePath, "album-missing", make_items(1000))
            .err()
            .expect("missing album fails past the cap gate");
        match at_limit {
            droppedneedle_library::service::ServiceError::Conflict { message } => {
                assert!(
                    message.contains("accepted identity"),
                    "expected album-identity gate past the 1,000 cap, got: {message}"
                );
            }
            other => panic!("expected Conflict past the 1,000 cap, got {other:?}"),
        }
    });
}
