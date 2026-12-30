//! Identify briefs: proofs decide, curators overrule, names never merge.
//!
//! Every behavior reads as one identity brief: the album, what the library
//! believes about it, and why. The store is the SQLite one, on a private
//! copy of the migrated database; albums, tracks and artists are catalog
//! rows a test seeds. MusicBrainz is scripted (`FakeProviders`): nothing
//! here touches the network.

use droppedneedle_library::identify;

use std::sync::Arc;

use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
use droppedneedle_library::test_support::FakeProviders;
use identify::models::IdentifyJob;
use identify::models::JobState;
use identify::models::{
    AlbumIdentity, AutomaticSeal, DecisionSource, IdentificationOutcome, IdentifyKind,
    LocalAlbumFacts, LocalTrackFacts, RecallResult, ReviewState, TrackIdentity,
};
use identify::queue::{
    LEASE_SECONDS, PRIORITY_HISTORICAL_BACKLOG, PRIORITY_NEW_OR_CHANGED, PRIORITY_REVIEW_RETRY,
    PRIORITY_SUPPORTING_MAINTENANCE, terminally_deferred,
};
use identify::service::{IdentifyDeps, IdentifyService};
use identify::sqlite::SqliteIdentifyStore;
use identify::stores::{AttemptLanding, land_job};
use rusqlite::{OptionalExtension as _, params};

use crate::common::{ScratchDir, migrated_db};

const GROUP_A: &str = "fc97b087-221c-4ea4-9dd9-5277a52eb84a";
const RELEASE_A1: &str = "aff0622e-7bd3-4fb6-9ca3-0fa19dd2340b";
const RELEASE_A2: &str = "0687c8a5-40a2-4a0c-bdc9-c1d80d94bef5";
const GROUP_B: &str = "dcff25f1-702d-3b5e-b0da-d48172e6e62a";
const RELEASE_B1: &str = "c85ad49c-6bfb-4bdc-96f8-f5f305a8799e";
const ARTIST_MBID: &str = "5441c29d-3602-4898-b1a1-b77fa23b8e50";
const RECORDING_1: &str = "beaf82cd-24f9-4163-b1a9-022339a30f77";
const RECORDING_2: &str = "5224cfc7-b3bb-4008-a41b-21b168dc631f";

/// The artist every seeded album belongs to.
const ALBUM_ARTIST: &str = "artist-1";

struct Rig {
    service: IdentifyService,
    store: Arc<SqliteIdentifyStore>,
    /// A second connection, for seeding catalog rows and reading them back.
    db: rusqlite::Connection,
    providers: Arc<FakeProviders>,
    management: droppedneedle_kernel::runtime_config::Live<
        droppedneedle_kernel::runtime_config::sections::LibraryManagement,
    >,
    _dir: ScratchDir,
}

fn rig_with_recall(recall: RecallResult) -> Rig {
    let dir = ScratchDir::new("lib-identify");
    let path = dir.join("app.db");
    migrated_db(&path);
    let db = droppedneedle_kernel::db::open_connection(&path).expect("side connection opens");
    let store = Arc::new(SqliteIdentifyStore::new(
        droppedneedle_kernel::db::Db::open_for_tests(&path).expect("store opens"),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ));
    let providers = Arc::new(FakeProviders::with_recall(recall));
    let management = crate::common::config_store(&dir.join("mgmt")).live();
    let service = IdentifyService::new(IdentifyDeps {
        preferences: crate::common::library::default_preferences(&dir),
        store: store.clone(),
        providers: providers.clone(),
    });
    let rig = Rig {
        service,
        store,
        db,
        providers,
        management,
        _dir: dir,
    };
    rig.seed_artist(ALBUM_ARTIST);
    rig
}

impl Rig {
    fn seed_artist(&self, artist: &str) {
        self.db
            .execute(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES (?1, ?1, ?1, 'person', 0, 0)",
                params![artist],
            )
            .expect("artist seeds");
    }

    /// The album and its indexed files as a scan leaves them: the store
    /// reads the album's facts back from these rows.
    fn seed_album(&self, facts: &LocalAlbumFacts) {
        let album = facts.local_album_id.as_str();
        self.db
            .execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES (?1, 'root-1', ?1, ?2, lower(?2), ?3, ?4, 'automatic', 0, 0)",
                params![album, facts.title, facts.album_artist_name, ALBUM_ARTIST],
            )
            .expect("album seeds");
        for track in &facts.tracks {
            self.db
                .execute(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     tag_revision, title, title_folded, artist_name, album_title, \
                     album_title_folded, disc_number, track_number, duration_seconds, \
                     duration_measured, embedded_recording_mbid, embedded_release_group_mbid, \
                     file_format, ingest_source, imported_at, membership_source) \
                     VALUES (?1, ?2, 'root-1', '/music/' || ?1 || '.flac', ?1 || '.flac', ?1, 1, \
                     1, 'stat-1', 'tag-1', ?3, lower(?3), ?4, ?5, lower(?5), ?6, ?7, ?8, ?9, ?10, \
                     ?11, 'flac', 'scan', 0, 'automatic')",
                    params![
                        track.local_track_id,
                        album,
                        track.title,
                        track.artist_name,
                        facts.title,
                        track.disc_number,
                        track.track_number,
                        track.duration_secs.map(|seconds| seconds as f64),
                        i32::from(track.duration_measured),
                        track.recording_mbid,
                        track.release_group_mbid,
                    ],
                )
                .expect("track seeds");
        }
    }

    /// A rescan found the album's files changed on disk.
    fn rescan(&self, album: &str) {
        self.db
            .execute(
                "UPDATE local_tracks SET stat_revision = 'stat-2' WHERE local_album_id = ?1",
                params![album],
            )
            .expect("rescan lands");
    }
}

fn track_facts(id: &str, position: u32, recording: Option<&str>) -> LocalTrackFacts {
    LocalTrackFacts {
        local_track_id: id.to_owned(),
        title: format!("track {id}"),
        artist_name: "Some Artist".to_owned(),
        track_number: position,
        disc_number: 1,
        duration_secs: Some(200),
        duration_measured: true,
        recording_mbid: recording.map(str::to_owned),
        ..LocalTrackFacts::default()
    }
}

/// Facts for tracks `t1`, `t2`, ... in order, titled "track t1" and so on.
fn album_facts(album: &str, recordings: &[(&str, Option<&str>)]) -> LocalAlbumFacts {
    LocalAlbumFacts {
        local_album_id: album.to_owned(),
        title: "Some Album".to_owned(),
        album_artist_name: "Some Artist".to_owned(),
        tracks: recordings
            .iter()
            .enumerate()
            .map(|(index, (id, recording))| track_facts(id, index as u32 + 1, *recording))
            .collect(),
        ..LocalAlbumFacts::default()
    }
}

/// A release titled, ordered, and timed like `album_facts`, whose tracks
/// carry the given recordings: only the ids tell candidates apart.
fn release(group: &str, id: &str, recordings: &[&str]) -> Release {
    Release {
        id: id.to_owned(),
        release_group_id: group.to_owned(),
        title: "Some Album".to_owned(),
        artists: vec![CreditedArtist {
            id: ARTIST_MBID.to_owned(),
            name: "Some Artist".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        status: Some("Official".to_owned()),
        tracks: recordings
            .iter()
            .enumerate()
            .map(|(index, recording)| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("{id}-{index}"),
                recording_id: (*recording).to_owned(),
                title: format!("track t{}", index + 1),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: Some(200_000),
            })
            .collect(),
        ..Release::default()
    }
}

/// The same release marked live: identifying it needs confirmation.
fn live(mut release: Release) -> Release {
    release.secondary_types = vec!["Live".to_owned()];
    release
}

fn recall(releases: Vec<Release>) -> RecallResult {
    RecallResult {
        releases,
        ..RecallResult::default()
    }
}

fn key(group: &str, release: &str) -> String {
    format!("{group}:{release}")
}

#[tokio::test]
async fn automatic_identity_is_revisable() {
    let first = recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]);
    let rig = rig_with_recall(first);
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-1", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::Identified);
    assert_eq!(report.job.state, JobState::Succeeded);
    assert_eq!(
        rig.store
            .album_identity("album-1")
            .unwrap()
            .expect("identity")
            .release_group_mbid
            .as_deref(),
        Some(GROUP_A)
    );

    // A stronger later pass revises the automatic row.
    *rig.providers.recall.lock().expect("recall") = Some(recall(vec![release(
        GROUP_B,
        RELEASE_B1,
        &[RECORDING_1, RECORDING_2],
    )]));
    rig.service
        .enqueue_album(
            "job-2",
            "album-1",
            IdentifyKind::Automatic,
            "rev-2",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-2", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::Identified);
    let identity = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(identity.release_group_mbid.as_deref(), Some(GROUP_B));
    assert_eq!(identity.decision_source, DecisionSource::Automatic);
    assert!(identity.decision_source.is_revisable());
}

#[tokio::test]
async fn automatic_retracts_on_contradiction() {
    let rig = rig_with_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_2])]));
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: "album-1".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(GROUP_A.to_owned()),
            release_mbid: Some(RELEASE_A1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    rig.service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-1", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::Contradictory);
    assert!(rig.store.album_identity("album-1").unwrap().is_none());
    // Nothing waits in a blocking review: the album keeps its own tags.
    assert_eq!(report.review_id, None);
}

/// A person's match, chosen now or carried from v2, survives a rescan and
/// an automatic pass that disagrees.
#[tokio::test]
async fn a_persons_match_survives_rescan() {
    for (source, row_revision) in [
        (DecisionSource::Manual, 3),
        (DecisionSource::LegacyImport, 1),
    ] {
        let rig = rig_with_recall(recall(vec![release(GROUP_B, RELEASE_B1, &[RECORDING_1])]));
        rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
        rig.store
            .save_album_identity(AlbumIdentity {
                local_album_id: "album-1".to_owned(),
                provider: "musicbrainz".to_owned(),
                release_group_mbid: Some(GROUP_A.to_owned()),
                release_mbid: Some(RELEASE_A1.to_owned()),
                decision_source: source,
                row_revision,
            })
            .unwrap();
        let saved = rig.edition_revision("album-1");
        // A rescan re-reads the files, then a fresh automatic pass disagrees.
        rig.rescan("album-1");
        rig.service
            .enqueue_album(
                "job-1",
                "album-1",
                IdentifyKind::Automatic,
                "rev-2",
                None,
                0,
                droppedneedle_kernel::db::Lane::Background,
            )
            .unwrap();
        rig.store.claim(0, 60_000).unwrap();
        let report = rig
            .service
            .run_claimed_job("job-1", 0)
            .await
            .unwrap()
            .expect("report");
        let identity = rig
            .store
            .album_identity("album-1")
            .unwrap()
            .expect("identity");
        assert_eq!(
            identity.release_group_mbid.as_deref(),
            Some(GROUP_A),
            "{source:?}"
        );
        assert_eq!(identity.decision_source, source, "{source:?}");
        if source == DecisionSource::Manual {
            assert_eq!(report.reason_code, "CHOSEN_EDITION_KEPT");
            assert_eq!(identity.row_revision, saved as u64);
            assert_eq!(report.review_id, None);
            assert!(!identity.decision_source.is_revisable());
        }
    }
}

/// A curator's row can land after an automatic attempt read the album and
/// found nothing there. The store refuses the automatic write by itself,
/// so the attempt's own check is not the only guard.
#[test]
fn automatic_writes_never_replace_a_curators_row() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    let chosen = AlbumIdentity {
        local_album_id: "album-1".to_owned(),
        provider: "musicbrainz".to_owned(),
        release_group_mbid: Some(GROUP_A.to_owned()),
        release_mbid: Some(RELEASE_A1.to_owned()),
        decision_source: DecisionSource::Manual,
        row_revision: 3,
    };
    rig.store.save_album_identity(chosen.clone()).unwrap();
    let saved = rig.store.album_identity("album-1").unwrap();

    let sealed = rig
        .store
        .seal_automatic(&AutomaticSeal {
            local_album_id: "album-1".to_owned(),
            release_group_mbid: GROUP_B.to_owned(),
            release_mbid: Some(RELEASE_B1.to_owned()),
            tracks: Vec::new(),
            flag: None,
        })
        .unwrap();
    assert!(!sealed);
    rig.store
        .save_album_identity(AlbumIdentity {
            release_group_mbid: Some(GROUP_B.to_owned()),
            release_mbid: Some(RELEASE_B1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
            ..chosen.clone()
        })
        .unwrap();

    assert_eq!(rig.store.album_identity("album-1").unwrap(), saved);
}

/// A retraction that lands after a person's match did leaves that match
/// and both its undo rows alone, whether the person chose it now or in v2.
#[test]
fn retract_never_takes_a_persons_match() {
    use droppedneedle_library::identify::models::{MatchFlag, MatchFlagState};
    use droppedneedle_library::identity::{Inputs, retract};

    let rig = rig_with_recall(RecallResult::default());
    let albums = [("album-1", "manual"), ("album-2", "legacy_import")];
    for (album, source) in albums {
        rig.seed_album(&album_facts(album, &[]));
        rig.carried(album, RELEASE_A1, source, 2);
    }
    let tables = || albums.map(|(album, _)| rig.identity_tables(album));
    let before = tables();
    let flag = MatchFlag {
        state: MatchFlagState::Unmatched,
        reason_code: "CONFLICTING_TRACK_EVIDENCE".to_owned(),
        release_mbid: None,
        candidates: Vec::new(),
    };
    let db = droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens");
    db.write_blocking(
        droppedneedle_kernel::db::Lane::Background,
        "test.retract",
        |tx| {
            for (album, _) in albums {
                let revision = identify::sqlite::album_input_revision(tx, album)?;
                let inputs = Inputs {
                    input_revision: &revision,
                    decline: droppedneedle_library::identity::DeclinePolicy::Respect,
                    now: 1.0,
                };
                retract(tx, album, true, &flag, inputs)?;
            }
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        },
    )
    .unwrap();

    assert_eq!(tables(), before);
    assert_eq!(before[1].len(), 3, "{before:?}");
}

#[tokio::test]
async fn automatic_pass_skips_protected_track_rows() {
    let rig = rig_with_recall(recall(vec![release(
        GROUP_A,
        RELEASE_A1,
        &[RECORDING_1, RECORDING_2],
    )]));
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    rig.store
        .save_track_identity(TrackIdentity {
            local_track_id: "t2".to_owned(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some(RECORDING_2.to_owned()),
            release_mbid: None,
            release_track_mbid: None,
            decision_source: DecisionSource::Manual,
            row_revision: 7,
        })
        .unwrap();
    rig.service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    rig.service
        .run_claimed_job("job-1", 0)
        .await
        .unwrap()
        .expect("report");
    // The automatic track sealed; the manual track kept its own row.
    assert_eq!(
        rig.store
            .track_identity("t1")
            .unwrap()
            .expect("t1")
            .decision_source,
        DecisionSource::Automatic
    );
    let kept = rig.store.track_identity("t2").unwrap().expect("t2");
    assert_eq!(kept.decision_source, DecisionSource::Manual);
    assert_eq!(kept.row_revision, 7);
}

/// File a pending review the way an edition correction does when it drops
/// editions: the dropped editions are the candidates, keyed `group:release`.
/// Identification itself never files one (it always picks a best guess).
fn file_edition_review(rig: &Rig, review_id: &str, album: &str) {
    let candidate = |group: &str, release: &str| identify::models::CandidateEvidence {
        candidate_key: key(group, release),
        release_group_mbid: group.to_owned(),
        release_mbid: Some(release.to_owned()),
        album_title: "Album".to_owned(),
        album_artist_name: String::new(),
        track_evidence: Vec::new(),
        score: 0.0,
        reason_code: "EDITION_FILES_CHANGED".to_owned(),
        distance: 0.0,
        penalties: Vec::new(),
        release_date: None,
        country: None,
        media_formats: Vec::new(),
        disambiguation: None,
        total_tracks: None,
    };
    droppedneedle_library::test_support::file_review(
        rig.store.as_ref(),
        review_id,
        album,
        "EDITION_FILES_CHANGED",
        vec![
            candidate(GROUP_A, RELEASE_A1),
            candidate(GROUP_B, RELEASE_B1),
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn review_approve_seals_manual_and_holds() {
    let rig = rig_with_recall(recall(vec![release(GROUP_B, RELEASE_B1, &[RECORDING_1])]));
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    file_edition_review(&rig, "rev-1", "album-1");
    let review = "rev-1";
    // Unknown candidate keys never approve.
    assert_eq!(
        rig.service.approve_candidate(review, "curator-1", "nope"),
        Ok(false)
    );
    assert_eq!(
        rig.service
            .approve_candidate(review, "curator-1", &key(GROUP_A, RELEASE_A1)),
        Ok(true)
    );
    // Settling twice is a no-op.
    assert_eq!(
        rig.service
            .approve_candidate(review, "curator-1", &key(GROUP_B, RELEASE_B1)),
        Ok(false)
    );
    let stored = rig.store.get(review).unwrap().expect("review");
    assert_eq!(stored.state, ReviewState::Approved);
    let identity = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(identity.release_group_mbid.as_deref(), Some(GROUP_A));
    assert_eq!(identity.decision_source, DecisionSource::Manual);

    // A later automatic pass, whose evidence points at another group,
    // cannot move the curator's choice.
    rig.service
        .enqueue_album(
            "job-2",
            "album-1",
            IdentifyKind::Automatic,
            "rev-2",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    rig.service
        .run_claimed_job("job-2", 0)
        .await
        .unwrap()
        .expect("report");
    let held = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(held.release_group_mbid.as_deref(), Some(GROUP_A));
    assert_eq!(held.decision_source, DecisionSource::Manual);
}

/// A live release needs confirmation: when the files carry no
/// release-track ids and fit it less than very closely (one length 15 s
/// off), the best guess is still kept (flagged unconfirmed), never left
/// undecided.
#[tokio::test]
async fn edition_uncertain_keeps_the_best_guess() {
    let rig = rig_with_recall(recall(vec![
        live(release(GROUP_A, RELEASE_A1, &[RECORDING_1, RECORDING_2])),
        live(release(GROUP_A, RELEASE_A2, &[RECORDING_1, RECORDING_2])),
    ]));
    let mut facts = album_facts("album-1", &[("t1", None), ("t2", None)]);
    facts.tracks[1].duration_secs = Some(215);
    rig.seed_album(&facts);
    rig.service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-1", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::EditionUncertain);
    let identity = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(identity.release_group_mbid.as_deref(), Some(GROUP_A));
    assert!(identity.release_mbid.is_some());
    assert_eq!(identity.decision_source, DecisionSource::Automatic);
}

#[tokio::test]
async fn held_exact_survives_weaker_tier() {
    let rig = rig_with_recall(recall(vec![
        live(release(GROUP_A, RELEASE_A1, &[RECORDING_1, RECORDING_2])),
        live(release(GROUP_A, RELEASE_A2, &[RECORDING_1, RECORDING_2])),
    ]));
    let mut facts = album_facts("album-1", &[("t1", None), ("t2", None)]);
    facts.tracks[1].duration_secs = Some(215);
    rig.seed_album(&facts);
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: "album-1".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(GROUP_A.to_owned()),
            release_mbid: Some(RELEASE_A1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    rig.service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-1", 0)
        .await
        .unwrap()
        .expect("report");
    // Same-group weaker evidence must not demote the sealed exact.
    assert_eq!(report.reason_code, "QUIET_RECONFIRM");
    let identity = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(identity.release_mbid.as_deref(), Some(RELEASE_A1));
}

#[test]
fn queue_claims_by_priority() {
    assert_eq!(LEASE_SECONDS, 60);
    let mut ladder = [
        PRIORITY_NEW_OR_CHANGED,
        PRIORITY_REVIEW_RETRY,
        PRIORITY_HISTORICAL_BACKLOG,
        PRIORITY_SUPPORTING_MAINTENANCE,
    ];
    ladder.sort();
    assert_eq!(
        ladder,
        [
            PRIORITY_NEW_OR_CHANGED,
            PRIORITY_REVIEW_RETRY,
            PRIORITY_HISTORICAL_BACKLOG,
            PRIORITY_SUPPORTING_MAINTENANCE,
        ]
    );
    let rig = rig_with_recall(RecallResult::default());
    for album in ["album-b", "album-m", "album-a"] {
        rig.seed_album(&album_facts(album, &[]));
    }
    rig.service
        .enqueue_album(
            "job-backlog",
            "album-b",
            IdentifyKind::Historical,
            "r",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.service
        .enqueue_album(
            "job-manual",
            "album-m",
            IdentifyKind::Manual,
            "r",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.service
        .enqueue_album(
            "job-auto",
            "album-a",
            IdentifyKind::Automatic,
            "r",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    assert_eq!(rig.store.jobs_for_album("album-a").unwrap().len(), 1);
    let first = rig
        .store
        .claim(0, LEASE_SECONDS * 1000)
        .unwrap()
        .expect("claim");
    assert_eq!(first.id, "job-auto");
    assert_eq!(first.priority, PRIORITY_NEW_OR_CHANGED);

    // Across live states the claim takes priority, then age, then insert
    // order: a due deferred job and a running job whose lease lapsed
    // compete with queued ones, and a deferred job not yet due waits. The
    // deferred and queued jobs share an age, so insert order decides
    // between states too.
    let now = 120_000;
    for (id, state, not_before, created) in [
        ("job-deferred", "deferred", now - 1, 25),
        ("job-waits", "deferred", now + 1, 10),
        ("job-queued", "queued", 0, 25),
        ("job-tie-b", "queued", 0, 40),
        ("job-tie-a", "queued", 0, 40),
    ] {
        rig.db
            .execute(
                "INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state, \
                 not_before_at, input_revision, idempotency_key, created_at, updated_at) \
                 VALUES (?1, 'album-a', 'automatic', ?2, ?3, ?4, 'r', ?1, ?5, ?5)",
                params![id, PRIORITY_NEW_OR_CHANGED, state, not_before, created],
            )
            .unwrap();
    }
    rig.db
        .execute(
            "UPDATE library_identify_jobs SET created_at = 30 WHERE id = 'job-auto'",
            [],
        )
        .unwrap();
    let order: Vec<String> =
        std::iter::from_fn(|| rig.store.claim(now, LEASE_SECONDS * 1000).unwrap())
            .map(|job| job.id)
            .collect();
    assert_eq!(
        order,
        [
            "job-deferred",
            "job-queued",
            "job-auto",
            "job-tie-b",
            "job-tie-a",
            "job-manual",
            "job-backlog",
        ]
    );
}

#[test]
fn job_landings_cover_done_fail_attention_defer() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[]));
    let mut job: IdentifyJob = rig
        .service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "r",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    assert_eq!(job.priority, PRIORITY_NEW_OR_CHANGED);
    job.state = JobState::Running;
    land_job(&mut job, AttemptLanding::Done, 0, None);
    assert_eq!(job.state, JobState::Succeeded);
    land_job(&mut job, AttemptLanding::Failed, 0, Some("boom"));
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.failure_code.as_deref(), Some("boom"));
    land_job(&mut job, AttemptLanding::Attention, 0, Some("stuck"));
    assert_eq!(job.state, JobState::Attention);
    job.attempts = 9;
    land_job(&mut job, AttemptLanding::Deferred, 0, Some("busy"));
    assert_eq!(job.state, JobState::Attention);
    assert!(terminally_deferred(job.attempts));
}

// ---------------------------------------------------------------------------
// Artists linked to MusicBrainz from their album's accepted match.
// ---------------------------------------------------------------------------

const LINK_X: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
const LINK_Y: &str = "aaaaaaaa-0000-4000-8000-00000000000b";
const LINK_Z: &str = "aaaaaaaa-0000-4000-8000-00000000000c";
const LINK_RELEASE: &str = "bbbbbbbb-0000-4000-8000-000000000001";
const LINK_GROUP: &str = "bbbbbbbb-0000-4000-8000-000000000002";

/// One credit as a test seeds it: the artist row, the name it is credited
/// as, and the MusicBrainz id its file gave.
type Seeded<'a> = (&'a str, &'a str, Option<&'a str>);

/// Filing a review again keeps which files its exclude took out: a restore
/// with no record of them would lift every exclusion on the album.
#[test]
fn filing_a_review_again_keeps_its_recorded_exclusions() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-a", &[("rec-1", None)]));
    let review = |reason: &str| droppedneedle_library::identify::models::ReviewItem {
        id: "review-a".to_owned(),
        local_album_id: "album-a".to_owned(),
        reason_code: reason.to_owned(),
        candidates: Vec::new(),
        state: droppedneedle_library::identify::models::ReviewState::Pending,
        resolved_by_user_id: None,
        selected_candidate_key: None,
    };
    rig.store.file(review("FIRST")).expect("review files");
    rig.db
        .execute(
            "INSERT INTO library_review_exclusions (review_id, local_track_id) \
             SELECT 'review-a', id FROM local_tracks WHERE local_album_id = 'album-a'",
            [],
        )
        .expect("exclusion records");
    rig.store
        .file(review("SECOND"))
        .expect("review files again");

    let (kept, reason, revision): (i64, String, i64) = rig
        .db
        .query_row(
            "SELECT (SELECT COUNT(*) FROM library_review_exclusions WHERE review_id = r.id), \
             r.reason_code, r.row_revision FROM library_identify_reviews r WHERE r.id = 'review-a'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("review reads");
    assert_eq!(kept, 1, "the recorded exclusion survives");
    assert_eq!(reason, "SECOND");
    assert_eq!(revision, 2, "a stale revision no longer settles it");
}

/// A catalog whose albums' matches link their artists: rows the test
/// seeds, a release document on file, and the identify store that works
/// the links out.
struct Links {
    store: SqliteIdentifyStore,
    db: rusqlite::Connection,
    _dir: ScratchDir,
}

impl Links {
    fn new() -> Self {
        let dir = ScratchDir::new("lib-artist-links");
        let path = dir.join("app.db");
        migrated_db(&path);
        let db = droppedneedle_kernel::db::open_connection(&path).expect("side connection opens");
        db.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
            [],
        )
        .expect("admin seeds");
        Self {
            store: SqliteIdentifyStore::new(
                droppedneedle_kernel::db::Db::open_for_tests(&path).expect("store opens"),
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
            db,
            _dir: dir,
        }
    }

    fn artist(&self, id: &str, name: &str, created: f64) {
        self.db
            .execute(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES (?1, ?2, lower(?2), 'person', ?3, ?3)",
                params![id, name, created],
            )
            .expect("artist seeds");
    }

    fn link(&self, artist: &str, mbid: &str, source: &str) {
        self.db
            .execute(
                "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                 provider_artist_id, decision_source, selected_at) \
                 VALUES (?1, 'musicbrainz', ?2, ?3, 1)",
                params![artist, mbid, source],
            )
            .expect("link seeds");
    }

    fn credits(&self, table: &str, key: &str, subject: &str, credits: &[Seeded<'_>]) {
        for (position, (artist, name, mbid)) in credits.iter().enumerate() {
            self.db
                .execute(
                    &format!(
                        "INSERT INTO {table} ({key}, position, local_artist_id, role, \
                         credited_name, join_phrase, artist_mbid) \
                         VALUES (?1, ?2, ?3, 'main', ?4, '', ?5)"
                    ),
                    params![subject, position as i64, artist, name, mbid],
                )
                .expect("credit seeds");
        }
    }

    /// An album credited as `credits` with its tracks, each credited as
    /// given, matched by `source` to the release with each track mapped to
    /// the release track of its number.
    fn album(
        &self,
        album: &str,
        credits: &[Seeded<'_>],
        tracks: &[(&str, &[Seeded<'_>])],
        source: &str,
    ) {
        self.db
            .execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES (?1, 'root-1', ?1, 'Album', 'album', ?2, ?3, 'automatic', 0, 0)",
                params![album, credits[0].1, credits[0].0],
            )
            .expect("album seeds");
        self.credits("local_album_artists", "local_album_id", album, credits);
        self.db
            .execute(
                "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) \
                 VALUES (?1, 'musicbrainz', ?2, ?3, ?4, 1)",
                params![album, LINK_GROUP, LINK_RELEASE, source],
            )
            .expect("match seeds");
        for (index, (track, track_credits)) in tracks.iter().enumerate() {
            let number = index as i64 + 1;
            self.db
                .execute(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     tag_revision, title, title_folded, artist_name, album_title, \
                     album_title_folded, disc_number, track_number, file_format, \
                     ingest_source, imported_at, membership_source) \
                     VALUES (?1, ?2, 'root-1', '/music/' || ?1 || '.flac', ?1 || '.flac', ?1, \
                     1, 1, 'stat-1', 'tag-1', 'Song ' || ?3, 'song ' || ?3, ?4, 'Album', \
                     'album', 1, ?3, 'flac', 'scan', 0, 'automatic')",
                    params![track, album, number, track_credits[0].1],
                )
                .expect("track seeds");
            self.credits(
                "local_track_artists",
                "local_track_id",
                track,
                track_credits,
            );
            self.db
                .execute(
                    "INSERT INTO local_track_external_identities (local_track_id, provider, \
                     recording_mbid, release_mbid, release_track_mbid, decision_source, \
                     selected_at) VALUES (?1, 'musicbrainz', 'rec-' || ?2, ?3, 'rt-' || ?2, ?4, 1)",
                    params![track, number, LINK_RELEASE, source],
                )
                .expect("track mapping seeds");
        }
    }

    /// The release on file: credited to `artists`, with `tracks` tracks
    /// each credited to `track_artists`.
    fn release(&self, artists: &[(&str, &str)], tracks: u32, track_artists: &[(&str, &str)]) {
        let each = vec![track_artists; tracks as usize];
        self.release_tracks(artists, &each);
    }

    /// The release on file: credited to `artists`, with one track per
    /// entry of `tracks`, credited as it says.
    fn release_tracks(&self, artists: &[(&str, &str)], tracks: &[&[(&str, &str)]]) {
        let credited = |artists: &[(&str, &str)]| -> Vec<CreditedArtist> {
            artists
                .iter()
                .map(|(id, name)| CreditedArtist {
                    id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    sort_name: None,
                    join: String::new(),
                    disambiguation: None,
                })
                .collect()
        };
        self.store
            .save_release(
                &Release {
                    id: LINK_RELEASE.to_owned(),
                    release_group_id: LINK_GROUP.to_owned(),
                    title: "Album".to_owned(),
                    artists: credited(artists),
                    tracks: (1..)
                        .zip(tracks)
                        .map(|(number, track_artists)| ReleaseTrack {
                            id: format!("rt-{number}"),
                            recording_id: format!("rec-{number}"),
                            title: format!("Song {number}"),
                            artists: credited(track_artists),
                            disc: 1,
                            position: number,
                            absolute_position: number,
                            ..ReleaseTrack::default()
                        })
                        .collect(),
                    ..Release::default()
                },
                droppedneedle_kernel::db::Lane::Background,
            )
            .unwrap();
    }

    fn link_of(&self, artist: &str) -> Option<(String, String)> {
        self.db
            .query_row(
                "SELECT provider_artist_id, decision_source FROM local_artist_external_identities \
                 WHERE local_artist_id = ?1",
                params![artist],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("link reads")
    }

    /// Every proof as (kind, subject, position, artist, id).
    fn proofs(&self) -> Vec<(String, String, i64, String, String)> {
        self.db
            .prepare(
                "SELECT subject_kind, subject_id, credit_position, local_artist_id, artist_mbid \
                 FROM library_artist_credit_proofs \
                 ORDER BY subject_kind, subject_id, credit_position",
            )
            .expect("proofs prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .expect("proofs read")
            .collect::<rusqlite::Result<_>>()
            .expect("proof rows")
    }

    fn state(&self, album: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT state FROM library_artist_reconciliation_state WHERE local_album_id = ?1",
                params![album],
                |row| row.get(0),
            )
            .optional()
            .expect("state reads")
    }

    /// The album's state and reason, as `state REASON`.
    fn reason(&self, album: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT state || ' ' || reason_code FROM library_artist_reconciliation_state \
                 WHERE local_album_id = ?1",
                params![album],
                |row| row.get(0),
            )
            .optional()
            .expect("state reads")
    }

    /// Everything a pass may write, with its revisions and times.
    fn written(&self) -> String {
        self.db
            .query_row(
                "SELECT COALESCE((SELECT group_concat(id || ':' || row_revision || ':' || updated_at) \
                 FROM local_artists), '') || '|' || COALESCE((SELECT group_concat(local_artist_id \
                 || ':' || provider_artist_id || ':' || row_revision || ':' || selected_at) \
                 FROM local_artist_external_identities), '') || '|' || COALESCE((SELECT \
                 group_concat(subject_id || ':' || row_revision || ':' || updated_at) \
                 FROM library_artist_credit_proofs), '') || '|' || COALESCE((SELECT \
                 group_concat(local_album_id || ':' || input_revision || ':' || updated_at) \
                 FROM library_artist_reconciliation_state), '') || '|' || COALESCE((SELECT \
                 value FROM library_catalog_revision), 0)",
                [],
                |row| row.get(0),
            )
            .expect("written reads")
    }

    /// An album with no match, credited as `credits`.
    fn unmatched_album(&self, album: &str, credits: &[Seeded<'_>]) {
        self.db
            .execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES (?1, 'root-1', ?1, 'Other', 'other', ?2, ?3, 'automatic', 0, 0)",
                params![album, credits[0].1, credits[0].0],
            )
            .expect("album seeds");
        self.credits("local_album_artists", "local_album_id", album, credits);
    }

    /// One favorite and one play of the artist.
    fn listen(&self, artist: &str) {
        self.db
            .execute_batch(&format!(
                "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
                 VALUES ('admin', 'artist', '{artist}', 1); \
                 INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
                 artist_name, played_at) VALUES ('play-{artist}', 'admin', '{artist}', 'Song', \
                 'Artist', 1767225600000);"
            ))
            .expect("listening seeds");
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .query_row(sql, [], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    fn retired_into(&self, artist: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT retired_into_artist_id FROM local_artists WHERE id = ?1",
                params![artist],
                |row| row.get(0),
            )
            .expect("artist reads")
    }

    /// The audit rows of automatic merges.
    fn merges(&self) -> i64 {
        self.count(
            "SELECT COUNT(*) FROM library_catalog_actions \
             WHERE reason_code = 'AUTOMATIC_PROVIDER_PROVEN_ARTIST_CONVERGENCE'",
        )
    }

    fn proof(
        kind: &str,
        subject: &str,
        position: i64,
        artist: &str,
        mbid: &str,
    ) -> (String, String, i64, String, String) {
        (
            kind.to_owned(),
            subject.to_owned(),
            position,
            artist.to_owned(),
            mbid.to_owned(),
        )
    }
}

fn automatic(mbid: &str) -> Option<(String, String)> {
    Some((mbid.to_owned(), "automatic".to_owned()))
}

/// An accepted match whose album and tracks credit their artists as the
/// release does proves every position and links each artist by itself;
/// the album's state is projected. A second pass on nothing new writes
/// nothing.
#[test]
fn an_accepted_match_links_every_credited_artist() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Beta", 2.0);
    let alpha: &[Seeded<'_>] = &[("ar-a", "Alpha", None)];
    links.album(
        "al",
        &[("ar-a", "Alpha", None), ("ar-b", "Beta", None)],
        &[("t1", alpha), ("t2", alpha)],
        "automatic",
    );
    links.release(
        &[(LINK_X, "Alpha"), (LINK_Y, "Beta")],
        2,
        &[(LINK_X, "Alpha")],
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.proofs(),
        vec![
            Links::proof("album", "al", 0, "ar-a", LINK_X),
            Links::proof("album", "al", 1, "ar-b", LINK_Y),
            Links::proof("track", "t1", 0, "ar-a", LINK_X),
            Links::proof("track", "t2", 0, "ar-a", LINK_X),
        ]
    );
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.link_of("ar-b"), automatic(LINK_Y));
    assert_eq!(links.state("al").as_deref(), Some("projected"));

    let before = links.written();
    links.store.sweep_artist_links().unwrap();
    links.store.link_and_merge_album_artists("al").unwrap();
    links.store.link_album_artists("al").unwrap();
    assert_eq!(links.written(), before, "nothing new, nothing written");
}

/// A person approves a review whose release is not on file: the approval
/// commits, and when it answers the album's credits already wait for the
/// document. Once the document lands, the sweep proves and links them.
#[test]
fn an_approval_without_its_document_waits_and_the_sweep_links_later() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    let alpha: &[Seeded<'_>] = &[("ar-a", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha)], "automatic");
    links
        .db
        .execute(
            "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
             candidates_json, state, created_at, updated_at) \
             VALUES ('rv', 'al', 'R', '[]', 'pending', 0, 0)",
            [],
        )
        .expect("review seeds");
    let approved = links
        .store
        .approve(&identify::stores::Approval {
            review_id: "rv".to_owned(),
            by_user_id: "admin".to_owned(),
            candidate_key: "c1".to_owned(),
            album: AlbumIdentity {
                local_album_id: "al".to_owned(),
                provider: "musicbrainz".to_owned(),
                release_group_mbid: Some(LINK_GROUP.to_owned()),
                release_mbid: Some(LINK_RELEASE.to_owned()),
                decision_source: DecisionSource::Manual,
                row_revision: 1,
            },
            expected_revision: None,
        })
        .expect("approval commits");
    assert!(approved);
    assert_eq!(
        links.reason("al").as_deref(),
        Some("waiting_for_identity RELEASE_DOCUMENT_MISSING")
    );
    assert!(links.proofs().is_empty());
    assert_eq!(links.link_of("ar-a"), None);

    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.store.sweep_artist_links().unwrap();
    assert!(!links.proofs().is_empty());
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
}

/// An album credit "A & B" against a release crediting A and B does not
/// line up: no album proof, and the album's credits are ambiguous. Tracks
/// credited to A alone still link A.
#[test]
fn a_joined_album_credit_proves_nothing() {
    let links = Links::new();
    links.artist("ar-ab", "Alpha & Beta", 1.0);
    links.artist("ar-a", "Alpha", 2.0);
    links.album(
        "al",
        &[("ar-ab", "Alpha & Beta", None)],
        &[("t1", &[("ar-a", "Alpha", None)])],
        "automatic",
    );
    links.release(
        &[(LINK_X, "Alpha"), (LINK_Y, "Beta")],
        1,
        &[(LINK_X, "Alpha")],
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.proofs(),
        vec![Links::proof("track", "t1", 0, "ar-a", LINK_X)]
    );
    assert_eq!(
        links.state("al").as_deref(),
        Some("ambiguous_credit_structure")
    );
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.link_of("ar-ab"), None);
}

/// A credit spelled otherwise than the release credits it links nothing,
/// until the artist's MusicBrainz names are on file with that spelling
/// among them.
#[test]
fn another_spelling_links_only_through_the_artists_names() {
    use droppedneedle_library::matching::model::{
        ArtistAlias, ArtistName, ArtistNames, ReleaseExtras,
    };

    let links = Links::new();
    links.artist("ar-s", "Ryuichi Sakamoto", 1.0);
    links.album("al", &[("ar-s", "Ryuichi Sakamoto", None)], &[], "manual");
    links.release(&[(LINK_X, "坂本龍一")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-s"), None);
    assert!(links.proofs().is_empty());
    assert_eq!(links.state("al").as_deref(), Some("projected"));

    let names = ArtistNames {
        fetched_at_ms: 1,
        artists: std::collections::BTreeMap::from([(
            LINK_X.to_owned(),
            ArtistName {
                name: "坂本龍一".to_owned(),
                sort_name: None,
                disambiguation: None,
                aliases: Some(vec![ArtistAlias {
                    name: "Ryūichi Sakamoto".to_owned(),
                    ..ArtistAlias::default()
                }]),
            },
        )]),
    };
    links
        .store
        .graft_extras(
            LINK_RELEASE,
            &ReleaseExtras {
                relations: None,
                names: Some(names),
            },
        )
        .unwrap()
        .expect("names grafted");
    links.store.link_album_artists("al").unwrap();
    assert_eq!(links.link_of("ar-s"), automatic(LINK_X));
}

/// A best guess links nothing; once a person says it looks right, the
/// next sweep links its artist.
#[test]
fn a_best_guess_links_once_it_looks_right() {
    use droppedneedle_library::edition::choice;

    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.album("al", &[("ar-a", "Alpha", None)], &[], "automatic");
    links
        .db
        .execute(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             release_mbid, updated_at) VALUES ('al', 'unconfirmed', 'BEST_GUESS', ?1, 1)",
            params![LINK_RELEASE],
        )
        .expect("best guess seeds");
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(links.state("al").as_deref(), Some("waiting_for_identity"));

    let tx = links.db.unchecked_transaction().expect("transaction");
    choice::confirm(&tx, "al", "admin", 2.0).expect("looks right");
    tx.commit().expect("commit");
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.state("al").as_deref(), Some("projected"));
}

/// A row whose files carry another id is proven two artists, so it is
/// not linked and loses the app's link; a row a person linked to another
/// id keeps it, whatever its album proves.
#[test]
fn files_naming_another_artist_keep_the_row_unlinked() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-p", "Pe", 2.0);
    links.link("ar-a", LINK_X, "automatic");
    links.link("ar-p", LINK_Y, "manual");
    links.album(
        "al",
        &[("ar-a", "Alpha", Some(LINK_Y)), ("ar-p", "Pe", None)],
        &[],
        "automatic",
    );
    links.release(&[(LINK_X, "Alpha"), (LINK_Z, "Pe")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.proofs(),
        vec![
            Links::proof("album", "al", 0, "ar-a", LINK_X),
            Links::proof("album", "al", 1, "ar-p", LINK_Z),
        ]
    );
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(
        links.link_of("ar-p"),
        Some((LINK_Y.to_owned(), "manual".to_owned()))
    );
}

/// Taking the match off an album takes away, at the next sweep, its
/// proofs, its state and the links they made.
#[test]
fn detaching_the_match_takes_its_links_away() {
    use droppedneedle_library::edition::choice;

    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.album(
        "al",
        &[("ar-a", "Alpha", None)],
        &[("t1", &[("ar-a", "Alpha", None)])],
        "automatic",
    );
    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));

    let tx = links.db.unchecked_transaction().expect("transaction");
    choice::detach_by_person(&tx, "al", "WRONG_MATCH", "admin", 2.0)
        .expect("detached")
        .expect("a match to detach");
    tx.commit().expect("commit");
    links.store.sweep_artist_links().unwrap();
    assert!(links.proofs().is_empty());
    assert_eq!(links.state("al"), None);
    assert_eq!(links.link_of("ar-a"), None);
}

/// A row the app linked whose files are read again with another id loses
/// the link at the next sweep, with no change of match.
#[test]
fn files_that_turn_to_another_artist_lose_the_link() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.album("al", &[("ar-a", "Alpha", None)], &[], "automatic");
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));

    links
        .db
        .execute(
            "UPDATE local_album_artists SET artist_mbid = ?1 WHERE local_artist_id = 'ar-a'",
            params![LINK_Y],
        )
        .expect("files read again");
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(links.state("al").as_deref(), Some("projected"));
}

/// A link carried from v2 on an album whose release document is not on
/// file yet stays: a missing document contradicts nothing. Files that do
/// contradict a link still take it away while the album waits.
#[test]
fn a_carried_link_waits_for_its_release_document() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Beta", 2.0);
    links.link("ar-a", LINK_X, "automatic");
    links.link("ar-b", LINK_Y, "automatic");
    links.album(
        "al",
        &[("ar-a", "Alpha", None), ("ar-b", "Beta", Some(LINK_Z))],
        &[
            ("t1", &[("ar-a", "Alpha", None)]),
            ("t2", &[("ar-b", "Beta", Some(LINK_Y))]),
        ],
        "automatic",
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.link_of("ar-b"), None, "files naming two ids");
    assert_eq!(
        links.reason("al").as_deref(),
        Some("waiting_for_identity RELEASE_DOCUMENT_MISSING")
    );
}

/// A release document that lands after the album's pass wakes the album:
/// the next sweep proves its artists and links them.
#[test]
fn a_release_document_that_lands_links_the_waiting_album() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.album(
        "al",
        &[("ar-a", "Alpha", None)],
        &[("t1", &[("ar-a", "Alpha", None)])],
        "automatic",
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.reason("al").as_deref(),
        Some("waiting_for_identity RELEASE_DOCUMENT_MISSING")
    );
    assert_eq!(links.link_of("ar-a"), None);

    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.proofs(),
        vec![
            Links::proof("album", "al", 0, "ar-a", LINK_X),
            Links::proof("track", "t1", 0, "ar-a", LINK_X),
        ]
    );
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.state("al").as_deref(), Some("projected"));
}

/// A document learned through an id MusicBrainz merged wakes the album
/// matched to that id, also when the release's own document was already
/// on file.
#[test]
fn a_document_learned_through_a_merged_id_links_its_album() {
    const OLD: &str = "aaaaaaaa-0000-4000-8000-0000000000f0";
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.album("al", &[("ar-a", "Alpha", None)], &[], "automatic");
    links
        .db
        .execute(
            "UPDATE local_album_external_identities SET release_mbid = ?1",
            params![OLD],
        )
        .expect("matched to the merged id");
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.reason("al").as_deref(),
        Some("waiting_for_identity RELEASE_DOCUMENT_MISSING")
    );

    let merged = Release {
        id: LINK_RELEASE.to_owned(),
        old_ids: vec![OLD.to_owned()],
        ..Release::default()
    };
    assert!(
        links
            .store
            .keep_old_ids(&merged, droppedneedle_kernel::db::Lane::Background)
            .unwrap()
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(links.state("al").as_deref(), Some("projected"));
}

/// An album whose release MusicBrainz no longer has keeps its artist's
/// link and is offered for identification again, so a new match can end
/// the wait.
#[test]
fn a_release_musicbrainz_no_longer_has_is_matched_again() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.link("ar-a", LINK_X, "automatic");
    links.album(
        "al",
        &[("ar-a", "Alpha", None)],
        &[("t1", &[("ar-a", "Alpha", None)])],
        "automatic",
    );
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.store.release_not_found(LINK_RELEASE).unwrap(), 1);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.reason("al").as_deref(),
        Some("waiting_for_identity RELEASE_NOT_FOUND")
    );
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(
        links.count(
            "SELECT COUNT(*) FROM library_identify_jobs \
             WHERE local_album_id = 'al' AND state = 'queued'"
        ),
        1
    );
}

/// A row whose every credit a matched album proves to be x is merged,
/// right after the pass, into the row a person linked to x: its credits,
/// favorite and play move, its id stays as an alias, and the duplicate
/// artists list shows the merge as resolved. A second pass merges nothing.
#[test]
fn a_row_its_matched_album_proves_merges_into_the_linked_row() {
    use droppedneedle_library::reconcile::groups::build;
    use droppedneedle_library::reconcile::models::GroupState;
    use droppedneedle_library::reconcile::store::inputs;

    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "ALPHA", 2.0);
    links.link("ar-s", LINK_X, "manual");
    let alpha: &[Seeded<'_>] = &[("ar-r", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha)], "automatic");
    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.listen("ar-r");

    links.store.link_and_merge_album_artists("al").unwrap();
    assert_eq!(links.retired_into("ar-r").as_deref(), Some("ar-s"));
    assert_eq!(
        links.count(
            "SELECT COUNT(*) FROM local_artist_aliases WHERE alias = 'ar-r' \
             AND local_artist_id = 'ar-s' AND kind = 'merged_artist'"
        ),
        1
    );
    assert_eq!(
        links.count(
            "SELECT (SELECT COUNT(*) FROM local_album_artists WHERE local_artist_id = 'ar-s') \
             + (SELECT COUNT(*) FROM local_track_artists WHERE local_artist_id = 'ar-s')"
        ),
        2
    );
    assert_eq!(
        links.count(
            "SELECT (SELECT COUNT(*) FROM catalog_user_favorites WHERE item_id = 'ar-s') \
             + (SELECT COUNT(*) FROM library_play_history WHERE local_artist_id = 'ar-s')"
        ),
        2
    );
    assert_eq!(links.merges(), 1);
    let resolved: Vec<_> = build(&inputs(&links.db).expect("groups read"))
        .into_iter()
        .filter(|group| group.state == GroupState::ResolvedAutomatically)
        .collect();
    assert_eq!(resolved.len(), 1);
    let mut members: Vec<&str> = resolved[0].members.iter().map(|m| m.id.as_str()).collect();
    members.sort_unstable();
    assert_eq!(members, vec!["ar-r", "ar-s"]);

    links.store.link_and_merge_album_artists("al").unwrap();
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.merges(), 1, "nothing new to merge");
}

/// In one settle, a row takes x while the row the app linked to x moves to
/// y: the old link is gone before the new one is written, so both land.
#[test]
fn a_row_takes_the_id_another_row_moves_off_in_one_settle() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Beta", 2.0);
    links.link("ar-a", LINK_X, "automatic");
    links.album(
        "al",
        &[("ar-a", "Alpha", None), ("ar-b", "Beta", None)],
        &[],
        "automatic",
    );
    links.release(&[(LINK_Y, "Alpha"), (LINK_X, "Beta")], 0, &[]);
    links.store.link_album_artists("al").unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_Y));
    assert_eq!(links.link_of("ar-b"), automatic(LINK_X));
}

/// A row whose files all hold x but which the app linked to y is settled
/// when a pass judges x's group, so it merges into the row linked to x in
/// that same pass.
#[test]
fn a_row_holding_an_id_by_its_files_is_settled_before_the_group_merges() {
    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-a", "ALPHA", 2.0);
    links.link("ar-s", LINK_X, "automatic");
    links.link("ar-a", LINK_Y, "automatic");
    links.album("al", &[("ar-s", "Alpha", None)], &[], "automatic");
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.unmatched_album("an", &[("ar-a", "Alpha", Some(LINK_X))]);

    links.store.link_and_merge_album_artists("al").unwrap();
    assert_eq!(links.retired_into("ar-a").as_deref(), Some("ar-s"));
    assert_eq!(links.link_of("ar-s"), automatic(LINK_X));
    assert_eq!(links.merges(), 1);
}

/// The app's link to x gives way to a person's link to x on another row,
/// whatever its spelling, also when the row is settled on its own.
#[test]
fn an_automatic_link_gives_way_to_a_persons_in_another_spelling() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Alpha B", 2.0);
    links.link("ar-a", LINK_X, "automatic");
    links.link("ar-b", &LINK_X.to_uppercase(), "manual");
    links.unmatched_album("an", &[("ar-a", "Alpha", Some(LINK_X))]);

    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(
        links.link_of("ar-b"),
        Some((LINK_X.to_uppercase(), "manual".to_owned()))
    );
}

/// The owner check reads every row holding the id: a row moving off `X`
/// in this settle does not hide another row, outside it, holding `x`. The
/// candidate proven `x` stays unlinked and nothing clashes.
#[test]
fn a_moving_row_does_not_hide_another_holder_of_the_id() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-c", "Gamma", 2.0);
    links.artist("ar-o", "Other", 3.0);
    links.link("ar-a", &LINK_X.to_uppercase(), "automatic");
    links.link("ar-o", LINK_X, "automatic");
    links.album(
        "al",
        &[("ar-a", "Alpha", None), ("ar-c", "Gamma", None)],
        &[],
        "automatic",
    );
    links.release(&[(LINK_Y, "Alpha"), (LINK_X, "Gamma")], 0, &[]);
    links.store.link_album_artists("al").unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_Y));
    assert_eq!(links.link_of("ar-c"), None);
    assert_eq!(links.link_of("ar-o"), automatic(LINK_X));
}

/// A curator's link outranks the app's and survives its settling; a
/// cleared link brings the app's link back in the same change, with no
/// further write. Special-purpose ids are refused in any case, an id
/// MusicBrainz merged is stored as the one it went into, and a link that
/// would group the row with another record is refused and merges nothing.
#[test]
fn a_curators_link_outranks_the_apps_until_cleared() {
    use droppedneedle_library::identify::artist_links::{ArtistLinkError, LinkRefusal};

    const MERGED: &str = "aaaaaaaa-0000-4000-8000-0000000000f1";
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Beta", 2.0);
    links.album("al", &[("ar-a", "Alpha", Some(LINK_X))], &[], "automatic");
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.unmatched_album("an", &[("ar-b", "Beta", Some(LINK_Y))]);
    links
        .db
        .execute(
            "INSERT INTO library_identify_artist_id_checks (artist_mbid, state, \
             canonical_mbid, nominated_at, checked_at) VALUES (?1, 'merged', ?2, 1, 1)",
            params![MERGED, LINK_Z],
        )
        .expect("merge seeds");
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    let revision = |links: &Links| {
        links
            .store
            .artist_link("ar-a")
            .unwrap()
            .expect("artist")
            .artist_revision
    };

    let special = links.store.set_artist_link(
        "ar-a",
        "89AD4AC3-39F7-470E-963A-56509C546377",
        revision(&links),
        "admin",
    );
    assert!(matches!(
        special,
        Err(ArtistLinkError::Refused(LinkRefusal::SpecialPurpose))
    ));
    let shared = links
        .store
        .set_artist_link("ar-a", LINK_Y, revision(&links), "admin");
    assert!(
        matches!(&shared, Err(ArtistLinkError::Refused(LinkRefusal::Shared(others)))
            if *others == [("ar-b".to_owned(), "Beta".to_owned())]),
        "{shared:?}"
    );
    assert_eq!(links.retired_into("ar-b"), None);
    assert_eq!(links.link_of("ar-b"), None);

    let set = links
        .store
        .set_artist_link(
            "ar-a",
            &format!(" {} ", MERGED.to_uppercase()),
            revision(&links),
            "admin",
        )
        .unwrap();
    assert_eq!(set.link.expect("linked").mbid, LINK_Z);
    let manual = Some((LINK_Z.to_owned(), "manual".to_owned()));
    links.store.link_and_merge_album_artists("al").unwrap();
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), manual);

    links
        .store
        .clear_artist_link("ar-a", revision(&links), "admin")
        .unwrap();
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
    assert_eq!(
        links.count(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE local_artist_id = 'ar-a' \
             AND actor_user_id = 'admin' AND reason_code IN \
             ('ARTIST_LINK_SET_BY_PERSON', 'ARTIST_LINK_CLEARED_BY_PERSON')"
        ),
        2
    );
}

/// A recorded move of a row's credits waits to merge it while the row
/// holds a link: a clear that would free that merge is refused, and so is
/// a link that would let a row waiting to follow its credits merge in.
#[test]
fn a_link_change_that_frees_a_waiting_merge_is_refused() {
    use droppedneedle_library::identify::artist_links::{ArtistLinkError, LinkRefusal};

    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "ALPHA", 2.0);
    links.artist("ar-c", "Gamma", 3.0);
    links.link("ar-a", LINK_X, "legacy_import");
    links.unmatched_album("an", &[("ar-b", "Alpha", None)]);
    links
        .db
        .execute_batch(&format!(
            "INSERT INTO local_artist_merge_candidates (id, left_artist_id, right_artist_id, \
             reason_code, created_at, updated_at) VALUES \
             ('moved-by-name:ar-a:ar-b', 'ar-a', 'ar-b', 'CREDITS_MOVED_BY_NAME', 1, 1), \
             ('credits-moved:ar-c:{LINK_Y}', 'ar-c', 'ar-a', 'CREDITS_MOVED_TO_PROVEN_ROW', 1, 1);"
        ))
        .expect("moves seed");
    let revision = links
        .store
        .artist_link("ar-a")
        .unwrap()
        .expect("artist")
        .artist_revision;

    let cleared = links.store.clear_artist_link("ar-a", revision, "admin");
    assert!(
        matches!(&cleared, Err(ArtistLinkError::Refused(LinkRefusal::Shared(others)))
            if *others == [("ar-b".to_owned(), "ALPHA".to_owned()), ("ar-c".to_owned(), "Gamma".to_owned())]),
        "{cleared:?}"
    );
    let set = links
        .store
        .set_artist_link("ar-a", LINK_Y, revision, "admin");
    assert!(
        matches!(&set, Err(ArtistLinkError::Refused(LinkRefusal::Shared(others)))
            if *others == [("ar-c".to_owned(), "Gamma".to_owned())]),
        "{set:?}"
    );
    assert_eq!(
        links.link_of("ar-a"),
        Some((LINK_X.to_owned(), "legacy_import".to_owned()))
    );
    assert_eq!(links.retired_into("ar-a"), None);

    // With its own move settled, a row whose files name the id another
    // row waits to follow into it still keeps its link.
    links
        .db
        .execute(
            "UPDATE local_artist_merge_candidates SET state = 'dismissed' \
             WHERE id = 'moved-by-name:ar-a:ar-b'",
            [],
        )
        .expect("move settled");
    links.unmatched_album("ay", &[("ar-a", "Alpha", Some(LINK_Y))]);
    let cleared = links.store.clear_artist_link("ar-a", revision, "admin");
    assert!(
        matches!(&cleared, Err(ArtistLinkError::Refused(LinkRefusal::Shared(others)))
            if *others == [("ar-c".to_owned(), "Gamma".to_owned())]),
        "{cleared:?}"
    );
    assert_eq!(
        links.link_of("ar-a"),
        Some((LINK_X.to_owned(), "legacy_import".to_owned()))
    );
}

/// Records of one name that two MusicBrainz ids keep apart stay apart
/// through a person's link change: clearing the link that kept them
/// apart, or a link that makes one record sit out and leaves the others
/// one id, is refused and writes nothing. A change after which the same
/// records join as before is allowed, and so is a record alone under its
/// name.
#[test]
fn a_link_change_that_lets_namesakes_join_is_refused() {
    use droppedneedle_library::identify::artist_links::{ArtistLinkError, LinkRefusal};

    const LINK_W: &str = "aaaaaaaa-0000-4000-8000-00000000000d";
    let revision = |links: &Links, artist: &str| {
        links
            .store
            .artist_link(artist)
            .unwrap()
            .expect("artist")
            .artist_revision
    };
    let person_changes = |links: &Links| {
        links.count(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE reason_code IN \
             ('ARTIST_LINK_SET_BY_PERSON', 'ARTIST_LINK_CLEARED_BY_PERSON')",
        )
    };

    let links = Links::new();
    links.artist("ar-a", "Nirvana", 1.0);
    links.artist("ar-b", "NIRVANA", 2.0);
    links.link("ar-a", LINK_X, "manual");
    links.unmatched_album("ab", &[("ar-b", "NIRVANA", Some(LINK_Y))]);
    let cleared = links
        .store
        .clear_artist_link("ar-a", revision(&links, "ar-a"), "admin");
    assert!(
        matches!(&cleared, Err(ArtistLinkError::Refused(LinkRefusal::JoinsNamesakes(others)))
            if *others == [("ar-b".to_owned(), "NIRVANA".to_owned())]),
        "{cleared:?}"
    );
    assert_eq!(
        links.link_of("ar-a"),
        Some((LINK_X.to_owned(), "manual".to_owned()))
    );
    assert_eq!(person_changes(&links), 0);

    let links = Links::new();
    links.artist("ar-a", "Nirvana", 1.0);
    links.artist("ar-b", "nirvana", 2.0);
    links.artist("ar-c", "NIRVANA", 3.0);
    links.unmatched_album("aa", &[("ar-a", "Nirvana", Some(LINK_Z))]);
    links.unmatched_album("ac", &[("ar-c", "NIRVANA", Some(LINK_W))]);
    let set = links
        .store
        .set_artist_link("ar-a", LINK_X, revision(&links, "ar-a"), "admin");
    assert!(
        matches!(&set, Err(ArtistLinkError::Refused(LinkRefusal::JoinsNamesakes(others)))
            if *others == [("ar-b".to_owned(), "nirvana".to_owned()), ("ar-c".to_owned(), "NIRVANA".to_owned())]),
        "{set:?}"
    );
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(person_changes(&links), 0);

    let links = Links::new();
    links.artist("ar-a", "Nirvana", 1.0);
    links.artist("ar-b", "nirvana", 2.0);
    links.link("ar-a", LINK_X, "manual");
    links
        .store
        .clear_artist_link("ar-a", revision(&links, "ar-a"), "admin")
        .unwrap();
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(person_changes(&links), 1);

    let links = Links::new();
    links.artist("ar-a", "Nirvana", 1.0);
    links.artist("ar-b", "Pixies", 2.0);
    links.link("ar-a", LINK_X, "manual");
    links.unmatched_album("ab", &[("ar-b", "Pixies", Some(LINK_Y))]);
    links
        .store
        .clear_artist_link("ar-a", revision(&links, "ar-a"), "admin")
        .unwrap();
    assert_eq!(links.link_of("ar-a"), None);
    assert_eq!(person_changes(&links), 1);
}

/// Every link the app sets, moves or removes writes one audit row with
/// the ids before and after and no person as actor; a sweep with nothing
/// new writes none.
#[test]
fn every_automatic_link_change_is_audited_once() {
    let links = Links::new();
    links.artist("ar-a", "Alpha", 1.0);
    links.artist("ar-b", "Beta", 2.0);
    links.link("ar-a", LINK_X, "automatic");
    links.album(
        "al",
        &[("ar-a", "Alpha", None), ("ar-b", "Beta", None)],
        &[],
        "automatic",
    );
    links.release(&[(LINK_Y, "Alpha"), (LINK_X, "Beta")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    let audit = |links: &Links| -> Vec<String> {
        links
            .db
            .prepare(
                "SELECT local_artist_id || ' ' || action_kind || ' ' \
                 || (actor_user_id IS NULL) || ' ' || before_json || ' ' || after_json \
                 || ' ' || reason_code FROM library_catalog_actions \
                 WHERE action_kind LIKE 'artist_link_%' ORDER BY local_artist_id, created_at",
            )
            .expect("audit prepares")
            .query_map([], |row| row.get(0))
            .expect("audit reads")
            .collect::<rusqlite::Result<_>>()
            .expect("audit rows")
    };
    let expected = vec![
        format!(
            "ar-a artist_link_moved 1 {{\"provider_artist_id\":\"{LINK_X}\"}} \
             {{\"provider_artist_id\":\"{LINK_Y}\"}} ARTIST_LINK_PROVEN"
        ),
        format!(
            "ar-b artist_link_set 1 {{\"provider_artist_id\":null}} \
             {{\"provider_artist_id\":\"{LINK_X}\"}} ARTIST_LINK_PROVEN"
        ),
    ];
    assert_eq!(audit(&links), expected);

    links.store.sweep_artist_links().unwrap();
    links.store.link_and_merge_album_artists("al").unwrap();
    assert_eq!(audit(&links), expected, "nothing new, nothing audited");
}

/// No merge while the row has a credit no proof covers, while the two
/// rows are marked as different people, or while the row the app linked
/// has a credit of its own no proof covers.
#[test]
fn a_row_not_proven_on_every_credit_is_not_merged() {
    use droppedneedle_library::matching::model::{
        ArtistAlias, ArtistName, ArtistNames, ReleaseExtras,
    };

    let case = |survivor_link: &str| {
        let links = Links::new();
        links.artist("ar-s", "Alpha", 1.0);
        links.artist("ar-r", "ALPHA", 2.0);
        links.link("ar-s", LINK_X, survivor_link);
        let alpha: &[Seeded<'_>] = &[("ar-r", "Alpha", None)];
        links.album("al", alpha, &[("t1", alpha)], "automatic");
        links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
        links
    };
    let unmerged = |links: &Links| {
        links.store.link_and_merge_album_artists("al").unwrap();
        links.store.sweep_artist_links().unwrap();
        assert_eq!(links.retired_into("ar-r"), None);
        assert_eq!(links.merges(), 0);
    };

    let links = case("manual");
    links.unmatched_album("an", &[("ar-r", "Alpha", None)]);
    unmerged(&links);

    let links = case("manual");
    links
        .db
        .execute(
            "INSERT INTO library_artist_reconciliation_dismissals (left_artist_id, \
             right_artist_id, left_artist_revision, right_artist_revision, \
             dismissed_by_user_id, created_at, updated_at) \
             VALUES ('ar-r', 'ar-s', 1, 1, 'admin', 1, 1)",
            [],
        )
        .expect("dismissal seeds");
    unmerged(&links);

    let links = case("automatic");
    links.album("as", &[("ar-s", "Alpha", None)], &[], "automatic");
    links.unmatched_album("an", &[("ar-s", "Alpha", None)]);
    unmerged(&links);
    assert_eq!(links.link_of("ar-s"), automatic(LINK_X));

    // The file credits only a guest of the release's track: the album's
    // proof of its lead does not stand in for it.
    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "Gamma", 2.0);
    links.link("ar-s", LINK_X, "manual");
    links.album(
        "al",
        &[("ar-r", "Alpha", None)],
        &[("t1", &[("ar-r", "Gamma", None)])],
        "automatic",
    );
    links.release(
        &[(LINK_X, "Alpha")],
        1,
        &[(LINK_X, "Alpha"), (LINK_Z, "Gamma")],
    );
    unmerged(&links);

    // The row the app linked to x has a file holding x, but another
    // matched album proves it to be y, and nothing has settled its link
    // since.
    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "ALPHA", 2.0);
    links.artist("ar-q", "Qu", 3.0);
    links.unmatched_album("af", &[("ar-s", "Alpha", Some(LINK_X))]);
    links.album(
        "ay",
        &[("ar-q", "Qu", None)],
        &[
            ("ty1", &[("ar-q", "Qu", None)]),
            ("ty2", &[("ar-s", "Alpha", None)]),
        ],
        "automatic",
    );
    let alpha: &[Seeded<'_>] = &[("ar-r", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha)], "automatic");
    links.release_tracks(
        &[(LINK_X, "Alpha")],
        &[&[(LINK_X, "Alpha")], &[(LINK_Y, "Alpha")]],
    );
    links.store.link_album_artists("ay").unwrap();
    assert!(
        links
            .proofs()
            .contains(&Links::proof("track", "ty2", 0, "ar-s", LINK_Y))
    );
    links.link("ar-s", LINK_X, "automatic");
    unmerged(&links);

    // The file credits "Alpha & Gamma" as one artist. MusicBrainz lists
    // that as one of x's names, but it holds the guest's name too: the
    // album's proof does not stand in for it.
    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "ALPHA", 2.0);
    links.link("ar-s", LINK_X, "manual");
    links.album(
        "al",
        &[("ar-r", "Alpha", None)],
        &[("t1", &[("ar-r", "Alpha & Gamma", None)])],
        "automatic",
    );
    links.release(
        &[(LINK_X, "Alpha")],
        1,
        &[(LINK_X, "Alpha"), (LINK_Z, "Gamma")],
    );
    links
        .store
        .graft_extras(
            LINK_RELEASE,
            &ReleaseExtras {
                relations: None,
                names: Some(ArtistNames {
                    fetched_at_ms: 1,
                    artists: std::collections::BTreeMap::from([(
                        LINK_X.to_owned(),
                        ArtistName {
                            name: "Alpha".to_owned(),
                            sort_name: None,
                            disambiguation: None,
                            aliases: Some(vec![ArtistAlias {
                                name: "Alpha & Gamma".to_owned(),
                                ..ArtistAlias::default()
                            }]),
                        },
                    )]),
                }),
            },
        )
        .unwrap()
        .expect("names grafted");
    unmerged(&links);
    assert!(
        !links
            .proofs()
            .iter()
            .any(|(kind, subject, ..)| kind == "track" && subject == "t1")
    );
}

/// Rows a matched album proves to be x merge into the row the app linked
/// to x when its files hold x, though a credit of its own on an album
/// with no accepted match is not proven. A track the file credits to the
/// lead alone, where the release credits the lead and a guest, is proven
/// by the album's proof of its one artist, so the row merges too.
#[test]
fn rows_a_matched_album_proves_merge_into_the_row_holding_the_id() {
    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "ALPHA", 2.0);
    links.link("ar-s", LINK_X, "automatic");
    links.unmatched_album("af", &[("ar-s", "Alpha", Some(LINK_X))]);
    links.unmatched_album("an", &[("ar-s", "Alpha", None)]);
    let alpha: &[Seeded<'_>] = &[("ar-r", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha)], "automatic");
    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.store.link_and_merge_album_artists("al").unwrap();
    assert_eq!(links.retired_into("ar-r").as_deref(), Some("ar-s"));
    assert_eq!(links.link_of("ar-s"), automatic(LINK_X));

    let links = Links::new();
    links.artist("ar-s", "Alpha", 1.0);
    links.artist("ar-r", "ALPHA", 2.0);
    links.link("ar-s", LINK_X, "manual");
    let alpha: &[Seeded<'_>] = &[("ar-r", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha), ("t2", alpha)], "automatic");
    links.release_tracks(
        &[(LINK_X, "Alpha")],
        &[
            &[(LINK_X, "Alpha")],
            &[(LINK_X, "Alpha"), (LINK_Z, "Gamma")],
        ],
    );
    links.store.link_and_merge_album_artists("al").unwrap();
    assert_eq!(links.retired_into("ar-r").as_deref(), Some("ar-s"));
    assert!(
        links
            .proofs()
            .contains(&Links::proof("track", "t2", 0, "ar-s", LINK_X)),
        "the lead's proof stands in for the track"
    );
}

/// A row whose proven credits all moved to another row (as a changed
/// sort name moves them) and that has nothing left of its own merges
/// into that row, its id kept as an alias, even on a pass that merges
/// nothing else. It stays when one of its plays is of a track now
/// credited to another artist (the play would be filed under the wrong
/// one), and when a link or a file proves the other row another artist.
#[test]
fn a_row_left_empty_follows_its_credits() {
    let case = |play_track: &str, before: &dyn Fn(&Links)| {
        let links = Links::new();
        links.artist("ar-o", "Alpha", 1.0);
        links.artist("ar-n", "Alpha", 2.0);
        links.artist("ar-z", "Zeta", 3.0);
        links.album(
            "al",
            &[("ar-o", "Alpha", None)],
            &[
                ("t1", &[("ar-o", "Alpha", None)]),
                ("t2", &[("ar-z", "Zeta", None)]),
            ],
            "automatic",
        );
        links.release(&[(LINK_X, "Alpha")], 2, &[(LINK_X, "Alpha")]);
        links.store.link_album_artists("al").unwrap();
        assert_eq!(links.link_of("ar-o"), automatic(LINK_X));
        links
            .db
            .execute_batch(&format!(
                "UPDATE local_album_artists SET local_artist_id = 'ar-n' \
                 WHERE local_artist_id = 'ar-o'; \
                 UPDATE local_track_artists SET local_artist_id = 'ar-n' \
                 WHERE local_artist_id = 'ar-o'; \
                 UPDATE local_albums SET album_artist_id = 'ar-n' WHERE id = 'al'; \
                 INSERT INTO library_play_history (id, user_id, local_artist_id, \
                 local_track_id, track_name, artist_name, played_at) VALUES ('play', 'admin', \
                 'ar-o', '{play_track}', 'Song', 'Alpha', 1767225600000);"
            ))
            .expect("credits move");
        before(&links);
        links.store.link_album_artists("al").unwrap();
        links
    };
    let stays = |links: &Links| {
        assert_eq!(links.retired_into("ar-o"), None);
        assert_eq!(links.merges(), 0);
    };

    let links = case("t1", &|_| {});
    assert_eq!(links.retired_into("ar-o").as_deref(), Some("ar-n"));
    assert_eq!(links.link_of("ar-n"), automatic(LINK_X));
    assert_eq!(
        links.count(
            "SELECT COUNT(*) FROM local_artist_aliases WHERE alias = 'ar-o' \
             AND local_artist_id = 'ar-n' AND kind = 'merged_artist'"
        ),
        1
    );
    assert_eq!(
        links.count("SELECT COUNT(*) FROM library_play_history WHERE local_artist_id = 'ar-n'"),
        1
    );
    assert_eq!(links.merges(), 1);

    stays(&case("t2", &|_| {}));
    stays(&case("t1", &|links| links.link("ar-n", LINK_Y, "manual")));
    stays(&case("t1", &|links| {
        links.unmatched_album("ay", &[("ar-n", "Alpha", Some(LINK_Y))]);
    }));
}

/// A row whose proven credits moved while other credits of its own have
/// yet to (a scan commits a large retag in several windows) waits as an
/// open merge candidate, and follows them at the next sweep once the rest
/// have moved too.
#[test]
fn a_row_follows_its_credits_once_the_rest_have_moved() {
    let links = Links::new();
    links.artist("ar-o", "Alpha", 1.0);
    links.artist("ar-n", "Alpha", 2.0);
    let alpha: &[Seeded<'_>] = &[("ar-o", "Alpha", None)];
    links.album("al", alpha, &[("t1", alpha)], "automatic");
    links.unmatched_album("ac", alpha);
    links.release(&[(LINK_X, "Alpha")], 1, &[(LINK_X, "Alpha")]);
    links.store.link_album_artists("al").unwrap();
    let waiting = "SELECT COUNT(*) FROM local_artist_merge_candidates \
                   WHERE left_artist_id = 'ar-o' AND right_artist_id = 'ar-n' \
                   AND reason_code = 'CREDITS_MOVED_TO_PROVEN_ROW' AND state = ";

    links
        .db
        .execute_batch(
            "UPDATE local_album_artists SET local_artist_id = 'ar-n' WHERE local_album_id = 'al'; \
             UPDATE local_track_artists SET local_artist_id = 'ar-n' WHERE local_track_id = 't1'; \
             UPDATE local_albums SET album_artist_id = 'ar-n' WHERE id = 'al';",
        )
        .expect("first window moves");
    links.store.link_album_artists("al").unwrap();
    assert_eq!(links.retired_into("ar-o"), None);
    assert_eq!(links.count(&format!("{waiting}'open'")), 1);

    links
        .db
        .execute_batch(
            "UPDATE local_album_artists SET local_artist_id = 'ar-n' WHERE local_album_id = 'ac'; \
             UPDATE local_albums SET album_artist_id = 'ar-n' WHERE id = 'ac';",
        )
        .expect("second window moves");
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.retired_into("ar-o").as_deref(), Some("ar-n"));
    assert_eq!(links.count(&format!("{waiting}'resolved'")), 1);
    assert_eq!(links.merges(), 1);
}

/// After a sweep finds no album to work through, writes by other
/// connections alone (plays, sessions, scans) do not walk the albums again
/// until a floor has passed; a write through the store itself does, at
/// the next sweep.
#[test]
fn the_album_walk_waits_out_other_writers() {
    let links = Links::new();
    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.store.sweep_artist_links().unwrap();

    links.artist("ar-a", "Alpha", 1.0);
    links.album("al", &[("ar-a", "Alpha", None)], &[], "automatic");
    links.store.sweep_artist_links().unwrap();
    assert_eq!(
        links.link_of("ar-a"),
        None,
        "another connection's write waits"
    );
    assert_eq!(links.state("al"), None);

    links.release(&[(LINK_X, "Alpha")], 0, &[]);
    links.store.sweep_artist_links().unwrap();
    assert_eq!(links.link_of("ar-a"), automatic(LINK_X));
}

/// A write on one album moves only a bounded share of the library's
/// waiting continuations, so a backlog never pushes it past its time
/// budget. The identify sweep then works the whole backlog off: no play
/// is left on a track that continued into another.
#[test]
fn a_continuation_backlog_moves_in_bounded_turns() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.db
        .execute(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('listener', 'Listener', 'user', 0)",
            [],
        )
        .expect("listener seeds");
    let backlog = 450;
    for n in 0..backlog {
        rig.db
            .execute_batch(&format!(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                 relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                 title, title_folded, album_title, album_title_folded, file_format, \
                 ingest_source, imported_at, membership_source, availability) \
                 VALUES ('gone-{n}', 'album-1', 'root-1', '/music/gone-{n}.flac', \
                 'gone-{n}.flac', 'gone-{n}', 1, 1, 'stat-1', 'Gone', 'gone', 'Some Album', \
                 'some album', 'flac', 'scan', 0, 'automatic', 'missing'); \
                 INSERT INTO local_track_aliases (alias, local_track_id, created_at) \
                 VALUES ('gone-{n}', 't1', 0); \
                 INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
                 artist_name, played_at) VALUES ('play-{n}', 'listener', 'gone-{n}', 'T', 'A', \
                 1767225600000);"
            ))
            .expect("continued track seeds");
    }
    let left = |rig: &Rig| -> i64 {
        rig.db
            .query_row(
                "SELECT COUNT(*) FROM library_play_history WHERE local_track_id LIKE 'gone-%'",
                [],
                |row| row.get(0),
            )
            .expect("plays count")
    };

    rig.store
        .save_track_identity(TrackIdentity {
            local_track_id: "t1".to_owned(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some(RECORDING_1.to_owned()),
            release_mbid: None,
            release_track_mbid: Some("rt-1".to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    let after_write = left(&rig);
    assert!(after_write > 0, "the write moved the whole backlog");
    assert!(after_write < backlog, "the write moved none of the backlog");

    rig.store.sweep_artist_links().unwrap();
    assert_eq!(left(&rig), 0, "the sweep works the backlog off");
    let on_live: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_play_history WHERE local_track_id = 't1'",
            [],
            |row| row.get(0),
        )
        .expect("plays count");
    assert_eq!(on_live, backlog);
}

// ---------------------------------------------------------------------------
// The identity commands, through the real store: what each leaves in the
// album's match, its files' matches, its match flag and its two undo rows,
// and that the catalog revision moved.
// ---------------------------------------------------------------------------

impl Rig {
    fn path(&self) -> std::path::PathBuf {
        self._dir.join("app.db")
    }

    fn run(&self, sql: &str) {
        self.db.execute_batch(sql).expect("seed lands");
    }

    /// The album's edition revision, 0 for none. A new edition row takes
    /// one past the catalog revision, so tests read it rather than count.
    fn edition_revision(&self, album: &str) -> i64 {
        self.db
            .query_row(
                "SELECT COALESCE((SELECT row_revision FROM local_album_external_identities \
                 WHERE local_album_id = ?1), 0)",
                [album],
                |row| row.get(0),
            )
            .expect("edition revision reads")
    }

    fn catalog_revision(&self) -> i64 {
        self.db
            .query_row(
                "SELECT COALESCE((SELECT value FROM library_catalog_revision), 0)",
                [],
                |row| row.get(0),
            )
            .expect("revision reads")
    }

    fn texts(&self, sql: &str, album: &str) -> Vec<String> {
        self.db
            .prepare(sql)
            .expect("query prepares")
            .query_map(params![album], |row| row.get(0))
            .expect("query runs")
            .collect::<rusqlite::Result<_>>()
            .expect("rows read")
    }

    /// The album's rows in the five identity tables, one line each.
    fn identity_tables(&self, album: &str) -> Vec<String> {
        let mut lines = self.texts(
            "SELECT 'album ' || release_group_mbid || ' ' || COALESCE(release_mbid, '-') \
             || ' ' || decision_source || ' ' || row_revision \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            album,
        );
        lines.extend(self.texts(
            "SELECT 'track ' || i.local_track_id || ' ' || i.recording_mbid || ' ' \
             || COALESCE(i.release_mbid, '-') || ' ' || COALESCE(i.release_track_mbid, '-') \
             || ' ' || COALESCE(i.medium_position, '-') || '/' \
             || COALESCE(i.release_track_position, '-') || ' ' || i.decision_source || ' ' \
             || i.row_revision FROM local_track_external_identities i \
             JOIN local_tracks t ON t.id = i.local_track_id \
             WHERE t.local_album_id = ?1 ORDER BY i.local_track_id",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'flag ' || state || ' ' || reason_code FROM library_album_match_state \
             WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'automatic undo ' || reason_code || ' ' || expected_post_identity_revision \
             || ' ' || COALESCE(json_extract(prior_identity_json, '$.decision_source'), '-') \
             || ' ' || COALESCE(consumed_at, 'live') \
             FROM library_automatic_edition_undo WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'choice undo ' || expected_identity_revision \
             || CASE WHEN json_extract(prior_hold_json, '$.carried') THEN ' carried' ELSE '' END \
             FROM library_edition_choice_undo WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'remap ' || origin || ' ' || release_mbid || ' ' \
             || COALESCE(chosen_by_user_id, '-') \
             FROM library_edition_remap_queue WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'custom ' || manifest_id FROM library_custom_edition_active \
             WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'exclusion ' || reason FROM library_management_exclusions \
             WHERE local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'hand match ' || h.local_track_id FROM library_track_hand_matches h \
             JOIN local_tracks t ON t.id = h.local_track_id WHERE t.local_album_id = ?1",
            album,
        ));
        lines.extend(self.texts(
            "SELECT 'review ' || id || ' ' || state FROM library_identify_reviews \
             WHERE local_album_id = ?1 ORDER BY id",
            album,
        ));
        lines
    }

    /// The album's identification jobs still waiting, as `job <kind>`.
    fn waiting_jobs(&self, album: &str) -> Vec<String> {
        self.texts(
            "SELECT 'job ' || kind FROM library_identify_jobs \
             WHERE local_album_id = ?1 AND state = 'queued' ORDER BY kind",
            album,
        )
    }

    /// A person able to choose, and a custom edition manifest `manifest`
    /// of `album` they sealed (not active).
    fn manifest(&self, album: &str, manifest: &str) {
        self.run(&format!(
            "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
             VALUES ('curator-1', 'Curator', 'admin', 0); \
             INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
             release_group_mbid, album_title, album_artist_name, source_album_revision, \
             input_revision, content_hash, sealed_by_user_id, sealed_at) \
             VALUES ('{manifest}', '{album}', 1, '{GROUP_A}', 'Some Album', 'Some Artist', 1, \
             'rev', '{manifest}', 'curator-1', 0);"
        ));
    }

    /// Run `change` in one transaction on the album's database.
    fn change<T>(
        &self,
        change: impl FnOnce(
            &rusqlite::Transaction<'_>,
        ) -> Result<T, droppedneedle_library::jobs::models::OperationError>,
    ) -> Result<T, String> {
        droppedneedle_kernel::db::Db::open_for_tests(&self.path())
            .expect("db opens")
            .write_blocking(
                droppedneedle_kernel::db::Lane::Foreground,
                "test.change",
                change,
            )
            .map_err(|error| error.to_string())
    }

    /// The album's identity row as v2 carried it, with both undo rows a
    /// change before it left, naming revision `revision`.
    fn carried(&self, album: &str, release: &str, source: &str, revision: i64) {
        self.run(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{album}', 'musicbrainz', '{GROUP_A}', '{release}', '{source}', 0, \
             {revision}); \
             INSERT INTO library_automatic_edition_undo (id, local_album_id, \
             prior_track_identities_json, expected_post_album_revision, \
             expected_post_identity_revision, reason_code, created_at) \
             VALUES ('auto-{album}', '{album}', '[]', 1, {revision}, 'OLD', 0); \
             INSERT INTO library_edition_choice_undo (id, local_album_id, action_id, \
             prior_tracks_json, expected_identity_revision, created_at) \
             VALUES ('choice-{album}', '{album}', 'action-old', '[]', {revision}, 0);"
        ));
    }

    /// Enqueue `job` for `album`, claim it, and run it through `service`.
    async fn attempt(
        &self,
        service: &IdentifyService,
        job: &str,
        album: &str,
    ) -> Option<identify::service::AttemptReport> {
        service
            .enqueue_album(
                job,
                album,
                IdentifyKind::Automatic,
                "rev-1",
                None,
                0,
                droppedneedle_kernel::db::Lane::Background,
            )
            .unwrap();
        self.store.claim(0, 60_000).unwrap();
        service.run_claimed_job(job, 0).await.unwrap()
    }
}

/// Recalls a scripted answer, and while it does, runs `sql` on the
/// database the way another writer would mid-attempt.
struct DuringRecall {
    recall: RecallResult,
    path: std::path::PathBuf,
    sql: String,
}

impl identify::providers::IdentifyProviders for DuringRecall {
    fn recall_candidates(
        &self,
        _facts: &LocalAlbumFacts,
        _named_group: Option<&str>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = identify::providers::RecallOutcome> + Send + '_>,
    > {
        droppedneedle_kernel::db::open_connection(&self.path)
            .expect("writer opens")
            .execute_batch(&self.sql)
            .expect("mid-attempt write lands");
        let result = self.recall.clone();
        Box::pin(async move {
            identify::providers::RecallOutcome {
                result,
                scored: Default::default(),
            }
        })
    }
}

fn service_during_recall(rig: &Rig, recall: RecallResult, sql: &str) -> IdentifyService {
    IdentifyService::new(IdentifyDeps {
        preferences: crate::common::library::default_preferences(&rig._dir),
        store: rig.store.clone(),
        providers: Arc::new(DuringRecall {
            recall,
            path: rig.path(),
            sql: sql.to_owned(),
        }),
    })
}

/// Identification seals over a match v2 took from the files' tags
/// (`embedded`): the album row turns automatic on the new release, the
/// supported files are placed on it, the unsure flag clears, the replaced
/// row is kept as the automatic-edition undo, the edition-choice undo is
/// left as it was, and the catalog revision moves.
#[tokio::test]
async fn seal_automatic_replaces_an_embedded_match() {
    let rig = rig_with_recall(recall(vec![release(
        GROUP_A,
        RELEASE_A1,
        &[RECORDING_1, RECORDING_2],
    )]));
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    rig.carried("album-1", RELEASE_A2, "embedded", 4);
    rig.run(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-1', 'unconfirmed', 'OLD_GUESS', '[]', 0);",
    );
    let before = rig.catalog_revision();

    let report = rig
        .attempt(&rig.service, "job-1", "album-1")
        .await
        .expect("report");

    assert_eq!(report.outcome, IdentificationOutcome::Identified);
    assert_eq!(report.job.state, JobState::Succeeded);
    assert_eq!(
        rig.identity_tables("album-1"),
        vec![
            format!("album {GROUP_A} {RELEASE_A1} automatic 5"),
            format!("track t1 {RECORDING_1} {RELEASE_A1} {RELEASE_A1}-0 -/- automatic 1"),
            format!("track t2 {RECORDING_2} {RELEASE_A1} {RELEASE_A1}-1 -/- automatic 1"),
            "automatic undo AUTOMATIC_EXACT_EDITION 5 embedded live".to_owned(),
            "choice undo 4".to_owned(),
        ]
    );
    assert!(
        rig.catalog_revision() > before,
        "the seal moves the catalog revision"
    );
}

/// New evidence contradicts a match v2 took from the files' tags: the
/// match goes like an automatic one, the album is flagged unmatched, both
/// undo rows kept for it go (one could otherwise match the album's next
/// match and put an older one back), the files' tags-carried rows leave
/// its release but keep their recording, and the catalog revision moves. The withdrawn match is kept as the album's
/// edition undo, keyed to the album having no match, and undo puts it
/// back.
#[tokio::test]
async fn a_withdrawn_match_keeps_one_undo() {
    let rig = rig_with_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_2])]));
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.carried("album-1", RELEASE_A1, "embedded", 2);
    rig.run(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A1}', 'embedded', 0);"
    ));
    let before = rig.catalog_revision();

    let report = rig
        .attempt(&rig.service, "job-1", "album-1")
        .await
        .expect("report");

    assert_eq!(report.outcome, IdentificationOutcome::Contradictory);
    assert_eq!(
        rig.identity_tables("album-1"),
        vec![
            format!("track t1 {RECORDING_1} - - -/- embedded 2"),
            "flag unmatched CONFLICTING_TRACK_EVIDENCE".to_owned(),
            "choice undo 0".to_owned(),
        ]
    );
    assert_eq!(
        rig.texts(
            "SELECT action_kind || ' ' || reason_code FROM library_catalog_actions \
             WHERE local_album_id = ?1",
            "album-1",
        ),
        vec!["automatic_match_withdrawn CONFLICTING_TRACK_EVIDENCE".to_owned()]
    );
    assert!(
        rig.catalog_revision() > before,
        "the retraction moves the catalog revision"
    );

    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    let undone = rig
        .change(|tx| droppedneedle_library::edition::choice::undo(tx, "album-1", "curator-1", 2.0));
    assert_eq!(undone, Ok(()));
    assert_eq!(
        rig.identity_tables("album-1")[..2],
        [
            format!(
                "album {GROUP_A} {RELEASE_A1} embedded {}",
                rig.edition_revision("album-1")
            ),
            format!("track t1 {RECORDING_1} {RELEASE_A1} - -/- embedded 3"),
        ]
    );
    assert!(
        rig.edition_revision("album-1") > 2,
        "the match comes back above the revision it was withdrawn at"
    );
}

/// Album A's ten-track release, its first track `first_ms` long, and B's
/// one-track single of that song: one file of the album fits both.
fn album_and_single(first_ms: u64) -> Vec<Release> {
    let recordings: Vec<String> = (0..10).map(|index| format!("rec-{index}")).collect();
    let recordings: Vec<&str> = recordings.iter().map(String::as_str).collect();
    let mut album = release(GROUP_A, RELEASE_A1, &recordings);
    album.tracks[0].length_ms = Some(first_ms);
    vec![album, release(GROUP_B, RELEASE_B1, &recordings[..1])]
}

fn group_only(rig: &Rig, album: &str, group: &str) {
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: album.to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(group.to_owned()),
            release_mbid: None,
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
}

/// One file of album A, matched to A's group without an edition, fits A
/// and B's single equally: the tie goes to A, the group its match names.
#[tokio::test]
async fn a_group_only_match_wins_its_tie() {
    let rig = rig_with_recall(recall(album_and_single(200_000)));
    rig.seed_album(&album_facts("album-1", &[("t1", None)]));
    group_only(&rig, "album-1", GROUP_A);

    let report = rig.attempt(&rig.service, "job-1", "album-1").await;

    assert_eq!(
        report.map(|report| report.outcome),
        Some(IdentificationOutcome::Identified)
    );
    assert_eq!(
        rig.identity_tables("album-1")[0],
        format!(
            "album {GROUP_A} {RELEASE_A1} automatic {}",
            rig.edition_revision("album-1")
        )
    );
}

/// When B's single fits clearly better than the album the match named, it
/// is sealed as a guess, and stays one on later passes, when no group is
/// named any more: through a pass that finds it only a loose fit, and one
/// that finds it exact again.
#[tokio::test]
async fn a_guess_outside_the_named_group_stays_a_guess() {
    let rig = rig_with_recall(recall(album_and_single(290_000)));
    rig.seed_album(&album_facts("album-1", &[("t1", None)]));
    group_only(&rig, "album-1", GROUP_A);
    let mut loose = album_and_single(290_000);
    loose[1] = live(loose[1].clone());
    loose[1].tracks[0].length_ms = Some(205_000);

    for (job, recalled) in [
        ("job-1", None),
        ("job-2", Some(loose)),
        ("job-3", Some(album_and_single(290_000))),
    ] {
        if let Some(recalled) = recalled {
            rig.providers.set_recall(recall(recalled));
        }
        let report = rig.attempt(&rig.service, job, "album-1").await;
        assert_eq!(
            report.map(|report| report.reason_code),
            Some("NAMED_GROUP_DIFFERS".to_owned()),
            "{job}"
        );
        let tables = rig.identity_tables("album-1");
        assert!(
            tables[0].starts_with(&format!("album {GROUP_B} {RELEASE_B1} automatic")),
            "{job}: {tables:?}"
        );
        assert!(
            tables.contains(&"flag unconfirmed NAMED_GROUP_DIFFERS".to_owned()),
            "{job}: {tables:?}"
        );
    }
}

/// An album confirmed on B's single whose files are all tagged with A's
/// group, which fits clearly worse: the confirmation is not kept quietly,
/// the single stays as a guess.
#[tokio::test]
async fn a_confirmed_match_outside_the_tagged_group_becomes_a_guess() {
    let rig = rig_with_recall(recall(album_and_single(290_000)));
    let mut facts = album_facts("album-1", &[("t1", None)]);
    facts.tracks[0].release_group_mbid = Some(GROUP_A.to_owned());
    rig.seed_album(&facts);
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: "album-1".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(GROUP_B.to_owned()),
            release_mbid: Some(RELEASE_B1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();

    let report = rig.attempt(&rig.service, "job-1", "album-1").await;

    assert_eq!(
        report.map(|report| report.reason_code),
        Some("NAMED_GROUP_DIFFERS".to_owned())
    );
    let tables = rig.identity_tables("album-1");
    assert!(
        tables[0].starts_with(&format!("album {GROUP_B} {RELEASE_B1} automatic")),
        "{tables:?}"
    );
    assert!(
        tables.contains(&"flag unconfirmed NAMED_GROUP_DIFFERS".to_owned()),
        "{tables:?}"
    );
}

/// MusicBrainz as recall sees it for one group-tagged album: the old group
/// id lists nothing and was merged into `GROUP_B`, which lists `RELEASE_B1`;
/// a group it no longer has is not found.
struct MergedGroups;

const MERGED_GROUP: &str = "0e1d2c3b-4a59-4687-9a1b-2c3d4e5f6a7b";
const GONE_GROUP: &str = "9f8e7d6c-5b4a-4392-8a1b-0c9d8e7f6a5b";

impl identify::sources::ReleaseSource for MergedGroups {
    fn search<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Vec<identify::sources::ReleaseHit>, identify::sources::SourceError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn release<'a>(
        &'a self,
        mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<Release>, identify::sources::SourceError>>
    {
        Box::pin(async move {
            Ok((mbid == RELEASE_B1).then(|| release(GROUP_B, RELEASE_B1, &[RECORDING_1])))
        })
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, identify::sources::SourceError>>
    {
        Box::pin(async move { Ok(Some(mbid.to_owned())) })
    }

    fn search_editions<'a>(
        &'a self,
        query: &'a identify::sources::EditionQuery,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<identify::sources::EditionPage, identify::sources::SourceError>,
    > {
        Box::pin(async move {
            let items = if query.release_group_mbid.as_deref() == Some(GROUP_B) {
                vec![identify::sources::Edition {
                    release_mbid: RELEASE_B1.to_owned(),
                    release_group_mbid: GROUP_B.to_owned(),
                    track_count: 1,
                    ..identify::sources::Edition::default()
                }]
            } else {
                Vec::new()
            };
            Ok(identify::sources::EditionPage {
                total: items.len() as u64,
                offset: 0,
                items,
            })
        })
    }

    fn canonical_release_group<'a>(
        &'a self,
        mbid: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<Option<String>, identify::sources::SourceError>>
    {
        Box::pin(async move { Ok((mbid == MERGED_GROUP).then(|| GROUP_B.to_owned())) })
    }
}

/// A group id MusicBrainz merged is followed to the group it was kept
/// under, whose editions are recalled; one it no longer has names nothing.
#[tokio::test]
async fn a_merged_group_is_followed() {
    use identify::providers::IdentifyProviders as _;

    let rig = rig_with_recall(RecallResult::default());
    let providers = identify::providers::LiveProviders::new(
        identify::sources::Prioritised::new(MergedGroups, MergedGroups),
        rig.store.clone(),
        identify::sources::NoFingerprints,
        droppedneedle_library::scan::BlockingPool::new(2),
    );
    let facts = album_facts("album-1", &[("t1", None)]);

    let merged = providers
        .recall_candidates(
            &facts,
            Some(MERGED_GROUP),
            droppedneedle_providers::RequestPriority::BackgroundSync,
        )
        .await
        .result;
    assert_eq!(merged.named_group.as_deref(), Some(GROUP_B));
    assert!(merged.releases.iter().any(|found| found.id == RELEASE_B1));

    let gone = providers
        .recall_candidates(
            &facts,
            Some(GONE_GROUP),
            droppedneedle_providers::RequestPriority::BackgroundSync,
        )
        .await
        .result;
    assert_eq!(gone.named_group, None);
    assert!(!gone.provider_deferred);
}

/// Files whose release id names a release MusicBrainz now files under
/// group B, while their group tag still says A: the release's group is
/// the one they name, and the release confirms.
#[tokio::test]
async fn a_moved_release_names_its_own_group() {
    use identify::providers::IdentifyProviders as _;

    let rig = rig_with_recall(RecallResult::default());
    let providers = Arc::new(identify::providers::LiveProviders::new(
        identify::sources::Prioritised::new(MergedGroups, MergedGroups),
        rig.store.clone(),
        identify::sources::NoFingerprints,
        droppedneedle_library::scan::BlockingPool::new(2),
    ));
    let mut facts = album_facts("album-1", &[("t1", Some(RECORDING_1))]);
    facts.tracks[0].release_mbid = Some(RELEASE_B1.to_owned());
    facts.tracks[0].release_group_mbid = Some(GROUP_A.to_owned());

    let named = identify::evidence::named_group(&facts, None);
    let recall = providers
        .recall_candidates(
            &facts,
            named.as_deref(),
            droppedneedle_providers::RequestPriority::BackgroundSync,
        )
        .await
        .result;
    assert_eq!(recall.named_group.as_deref(), Some(GROUP_B));
    let service = IdentifyService::new(IdentifyDeps {
        preferences: crate::common::library::default_preferences(&rig._dir),
        store: rig.store.clone(),
        providers,
    });
    let ranking = service.rank(&facts, &recall).expect("default preferences");
    assert!(ranking.lead_identified, "{}", ranking.reason_code);
}

/// A recheck's automatic acceptance never replaces an edition carried over
/// from v2. On an automatic match it places the files on the accepted
/// release, unplaces the rest, clears the flag and the waiting placement,
/// keeps both undo rows, and moves the catalog revision.
#[test]
fn accept_automatic_keeps_a_v2_choice_and_seals_an_automatic_match() {
    use droppedneedle_library::edition::choice::accept_automatic;
    use droppedneedle_library::identify::models::{EvidenceClass, TrackEvidence};
    use droppedneedle_library::reidentify::models::CandidateTrack;
    use droppedneedle_library::reidentify::models::ReidentificationCandidate;

    let rig = rig_with_recall(RecallResult::default());
    for album in ["album-1", "album-2"] {
        let tracks = if album == "album-1" {
            [("t1", None), ("t2", None)]
        } else {
            [("t3", None), ("t4", None)]
        };
        rig.seed_album(&album_facts(album, &tracks));
    }
    rig.carried("album-1", RELEASE_A2, "legacy_import", 3);
    rig.carried("album-2", RELEASE_A2, "automatic", 3);
    rig.run(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t4', 'musicbrainz', '{RECORDING_2}', '{RELEASE_A2}', 'old-rt', \
         'automatic', 0); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-2', 'unconfirmed', 'OLD_GUESS', '[]', 0); \
         INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, origin, \
         queued_at) VALUES ('album-2', '{RELEASE_A2}', 'place_only', 0);"
    ));
    let candidate = |track: &str, other: &str| ReidentificationCandidate {
        candidate_key: RELEASE_A1.to_owned(),
        automatic_safe: true,
        evidence: identify::models::CandidateEvidence {
            candidate_key: RELEASE_A1.to_owned(),
            release_group_mbid: GROUP_A.to_owned(),
            release_mbid: Some(RELEASE_A1.to_owned()),
            album_title: "Some Album".to_owned(),
            album_artist_name: "Some Artist".to_owned(),
            track_evidence: vec![TrackEvidence {
                local_track_id: track.to_owned(),
                classification: EvidenceClass::Supported,
                evidence_kinds: Vec::new(),
                recording_mbid: Some(RECORDING_1.to_owned()),
                release_track_mbid: Some("rt-1".to_owned()),
                diff: None,
            }],
            score: 1.0,
            reason_code: "SUPPORTED".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        },
        artist_mbid: None,
        release_type: None,
        release_date: None,
        local_album_title: "Some Album".to_owned(),
        local_album_artist_name: "Some Artist".to_owned(),
        album_title_classification: EvidenceClass::Supported,
        album_artist_classification: EvidenceClass::Supported,
        tracks: [track, other]
            .iter()
            .enumerate()
            .map(|(index, id)| CandidateTrack {
                local_track_id: (*id).to_owned(),
                title: None,
                disc_number: Some(1),
                position: Some(index as u32 + 1),
            })
            .collect(),
        unmatched_expected_tracks: Vec::new(),
        unmatched_expected_track_ids: Vec::new(),
    };
    let before = rig.catalog_revision();
    let kept = rig.identity_tables("album-1");
    let db = droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens");

    let accepted = db
        .write_blocking(
            droppedneedle_kernel::db::Lane::Background,
            "test.accept",
            |tx| {
                Ok::<_, droppedneedle_library::jobs::models::OperationError>((
                    accept_automatic(tx, "album-1", &candidate("t1", "t2"), "R", None, None, 1.0)?,
                    accept_automatic(tx, "album-2", &candidate("t3", "t4"), "R", None, None, 1.0)?,
                ))
            },
        )
        .unwrap();

    assert!(accepted.0.is_none(), "a v2 choice is a person's");
    assert!(accepted.1.is_some());
    assert_eq!(rig.identity_tables("album-1"), kept);
    assert_eq!(
        rig.identity_tables("album-2"),
        vec![
            format!("album {GROUP_A} {RELEASE_A1} automatic 4"),
            format!("track t3 {RECORDING_1} {RELEASE_A1} rt-1 1/1 automatic 1"),
            format!("track t4 {RECORDING_2} - - -/- automatic 2"),
            "automatic undo R 4 automatic live".to_owned(),
            "choice undo 4".to_owned(),
        ]
    );
    assert_eq!(
        rig.texts(
            "SELECT local_album_id FROM library_edition_remap_queue WHERE local_album_id = ?1",
            "album-2"
        ),
        Vec::<String>::new()
    );
    assert!(
        rig.catalog_revision() > before,
        "the acceptance moves the catalog revision"
    );
}

/// A recheck accepting an exact edition never rewrites a file a person
/// matched by hand: the placed file keeps its recording and release
/// track, and a file left off the release keeps its placement, both still
/// `manual`.
#[test]
fn an_automatic_accept_leaves_a_persons_track_rows() {
    use droppedneedle_library::edition::choice::accept_automatic;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", None), ("t2", None)]));
    rig.carried("album-1", RELEASE_A2, "automatic", 3);
    rig.run(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A2}', 'rt-a2-1', \
         'manual', 0), ('t2', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A2}', 'rt-a2-2', \
         'manual', 0);"
    ));
    let mut candidate = offering(RELEASE_A1, &["t1"], &["t2"]);
    candidate.evidence.track_evidence[0].recording_mbid = Some(RECORDING_2.to_owned());

    let accepted =
        rig.change(|tx| accept_automatic(tx, "album-1", &candidate, "R", None, None, 1.0));

    assert!(matches!(accepted, Ok(Some(_))), "{accepted:?}");
    assert_eq!(
        rig.identity_tables("album-1")[..3],
        [
            format!("album {GROUP_A} {RELEASE_A1} automatic 4"),
            format!("track t1 {RECORDING_1} {RELEASE_A2} rt-a2-1 -/- manual 1"),
            format!("track t2 {RECORDING_1} {RELEASE_A2} rt-a2-2 -/- manual 1"),
        ]
    );
}

/// Identification sealing the match an album already holds writes
/// nothing: no row revision moves, the automatic-edition undo stays the
/// one the first seal kept, a best guess's flag stays as it was, and the
/// catalog revision stays put. A person's hand-back undo still carried
/// through identification answers to the match from then on: the seal
/// clears its carried mark even when the match is unchanged.
#[test]
fn resealing_an_unchanged_match_writes_nothing() {
    use droppedneedle_library::identify::models::{MatchFlag, MatchFlagState};

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    let seal = AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A2.to_owned()),
        tracks: [("t1", RECORDING_1), ("t2", RECORDING_2)]
            .iter()
            .map(|(file, recording)| TrackIdentity {
                local_track_id: (*file).to_owned(),
                provider: "musicbrainz".to_owned(),
                recording_mbid: Some((*recording).to_owned()),
                release_mbid: None,
                release_track_mbid: Some(format!("rt-{file}")),
                decision_source: DecisionSource::Automatic,
                row_revision: 0,
            })
            .collect(),
        flag: Some(MatchFlag {
            state: MatchFlagState::Unconfirmed,
            reason_code: "BEST_GUESS".to_owned(),
            release_mbid: Some(RELEASE_A2.to_owned()),
            candidates: Vec::new(),
        }),
    };
    assert!(rig.store.seal_automatic(&seal).expect("seal lands"));
    let state = || {
        let mut lines = rig.identity_tables("album-1");
        lines.extend(rig.texts(
            "SELECT 'undo ' || id || ' ' || created_at FROM library_automatic_edition_undo \
             WHERE local_album_id = ?1 \
             UNION ALL SELECT 'flag at ' || updated_at FROM library_album_match_state \
             WHERE local_album_id = ?1",
            "album-1",
        ));
        lines
    };
    let sealed = state();
    let revision = rig.catalog_revision();

    assert!(rig.store.seal_automatic(&seal).expect("seal lands"));

    assert_eq!(state(), sealed);
    assert_eq!(rig.catalog_revision(), revision);

    rig.run(
        "INSERT INTO library_edition_choice_undo (id, local_album_id, action_id, \
         prior_tracks_json, prior_hold_json, expected_identity_revision, created_at) \
         SELECT 'choice-album-1', 'album-1', 'action-old', '[]', '{\"carried\":true}', \
         row_revision, 0 FROM local_album_external_identities WHERE local_album_id = 'album-1';",
    );
    assert!(rig.store.seal_automatic(&seal).expect("seal lands"));
    assert!(
        rig.identity_tables("album-1")
            .contains(&format!("choice undo {}", rig.edition_revision("album-1"))),
        "the carried mark clears: {:?}",
        rig.identity_tables("album-1")
    );
}

/// An album already on an automatic match, with the bookkeeping a repair
/// and an acceptance leave on its rows: a matcher stamp and an attempt on
/// the album row, and a disc and position on each file's release track.
fn stamped_match(rig: &Rig, album: &str, files: &[(&str, &str)]) {
    rig.carried(album, RELEASE_A2, "automatic", 3);
    rig.run(&format!(
        "INSERT INTO library_identification_attempts (id, local_album_id, trigger, \
         input_tag_revision, input_policy_revision, input_file_revision, matcher_version, \
         state, terminal_reason_code, started_at, completed_at) VALUES ('attempt-{album}', \
         '{album}', 'scan', 'r', 'r', 'r', 'quiet-reconfirm-v1', 'identified', 'OK', 0, 0); \
         UPDATE local_album_external_identities SET matcher_version = 'quiet-reconfirm-v1', \
         attempt_id = 'attempt-{album}' WHERE local_album_id = '{album}';"
    ));
    for (position, (file, recording)) in files.iter().enumerate() {
        rig.run(&format!(
            "INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, attempt_id, selected_at) \
             VALUES ('{file}', 'musicbrainz', '{recording}', '{RELEASE_A2}', 'rt-{file}', \
             1, {}, 'automatic', 'attempt-{album}', 0);",
            position + 1
        ));
    }
}

/// Everything about the album's match a re-identification could move,
/// bookkeeping included, one line each.
fn match_rows(rig: &Rig, album: &str) -> Vec<String> {
    let mut lines = rig.identity_tables(album);
    lines.extend(rig.texts(
        "SELECT 'stamp ' || COALESCE(matcher_version, '-') || ' ' \
         || COALESCE(attempt_id, '-') || ' ' || selected_at \
         FROM local_album_external_identities WHERE local_album_id = ?1 \
         UNION ALL SELECT 'track stamp ' || i.local_track_id || ' ' \
         || COALESCE(i.attempt_id, '-') || ' ' || i.selected_at \
         FROM local_track_external_identities i JOIN local_tracks t \
         ON t.id = i.local_track_id WHERE t.local_album_id = ?1 \
         UNION ALL SELECT 'undo ' || id || ' ' || created_at \
         FROM library_automatic_edition_undo WHERE local_album_id = ?1",
        album,
    ));
    lines
}

/// Identification sealing the release and tracks an album already holds
/// changes nothing, even where only bookkeeping differs (a repair's matcher
/// stamp, an attempt, the disc and position an acceptance placed): no row
/// revision moves, so an Undo keyed to them still applies, and the earlier
/// automatic-edition undo stays live.
#[test]
fn resealing_the_held_release_keeps_its_bookkeeping_and_revisions() {
    let rig = rig_with_recall(RecallResult::default());
    let files = [("t1", RECORDING_1), ("t2", RECORDING_2)];
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    stamped_match(&rig, "album-1", &files);
    let held = match_rows(&rig, "album-1");
    let seal = AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A2.to_owned()),
        tracks: files
            .iter()
            .map(|(file, recording)| TrackIdentity {
                local_track_id: (*file).to_owned(),
                provider: "musicbrainz".to_owned(),
                recording_mbid: Some((*recording).to_owned()),
                release_mbid: None,
                release_track_mbid: Some(format!("rt-{file}")),
                decision_source: DecisionSource::Automatic,
                row_revision: 0,
            })
            .collect(),
        flag: None,
    };

    assert!(rig.store.seal_automatic(&seal).expect("seal lands"));

    assert_eq!(match_rows(&rig, "album-1"), held);
}

/// A recheck accepting the edition an album already holds, its files
/// already on the tracks it would place them on, writes nothing: no row
/// revision moves and the live automatic-edition undo stays the one kept
/// before.
#[test]
fn accepting_the_held_edition_writes_nothing() {
    use droppedneedle_library::edition::choice::accept_automatic;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", None), ("t2", None)]));
    stamped_match(&rig, "album-1", &[("t1", RECORDING_1), ("t2", RECORDING_1)]);
    let held = match_rows(&rig, "album-1");
    let revision = rig.catalog_revision();

    let accepted = rig.change(|tx| {
        accept_automatic(
            tx,
            "album-1",
            &offering(RELEASE_A2, &["t1", "t2"], &[]),
            "R",
            None,
            None,
            1.0,
        )
    });

    assert_eq!(accepted, Ok(None));
    assert_eq!(match_rows(&rig, "album-1"), held);
    assert_eq!(rig.catalog_revision(), revision);
}

/// Undoing an automatic acceptance on an album that had no match before
/// takes the album back to no match, and leaves neither undo row behind:
/// one kept for the acceptance could otherwise put its match back over
/// the album's next one.
#[test]
fn undoing_back_to_no_match_leaves_no_undo() {
    use droppedneedle_library::edition::choice;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", None), ("t2", None)]));
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    let candidate = offering(RELEASE_A1, &["t1", "t2"], &[]);
    let accepted =
        rig.change(|tx| choice::accept_automatic(tx, "album-1", &candidate, "R", None, None, 1.0));
    assert!(matches!(accepted, Ok(Some(_))), "{accepted:?}");

    let undone = rig.change(|tx| choice::undo(tx, "album-1", "curator-1", 2.0));

    assert_eq!(undone, Ok(()));
    assert_eq!(rig.identity_tables("album-1"), Vec::<String>::new());
}

/// An automatic placement never takes a release track that a person's row
/// of another file holds on that release: an acceptance and a seal leave
/// that file off the release, keeping its recording, so no release track
/// is held twice.
#[test]
fn an_automatic_placement_never_takes_a_persons_track() {
    use droppedneedle_library::edition::choice::accept_automatic;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", None), ("t2", None)]));
    rig.carried("album-1", RELEASE_A1, "automatic", 3);
    rig.run(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A1}', 'RT-T2', 'manual', 0);"
    ));
    let tracks = || -> Vec<String> {
        rig.identity_tables("album-1")
            .into_iter()
            .filter(|line| line.starts_with("track "))
            .collect()
    };
    let persons = format!("track t1 {RECORDING_1} {RELEASE_A1} RT-T2 -/- manual 1");

    let candidate = offering(RELEASE_A1, &["t1", "t2"], &[]);
    let accepted =
        rig.change(|tx| accept_automatic(tx, "album-1", &candidate, "R", None, None, 1.0));
    assert!(matches!(accepted, Ok(Some(_))), "{accepted:?}");
    assert_eq!(
        tracks(),
        vec![
            persons.clone(),
            format!("track t2 {RECORDING_1} - - -/- automatic 1")
        ]
    );

    let sealed = rig.store.seal_automatic(&AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A1.to_owned()),
        tracks: vec![TrackIdentity {
            local_track_id: "t2".to_owned(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some(RECORDING_2.to_owned()),
            release_mbid: None,
            release_track_mbid: Some("rt-t2".to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        }],
        flag: None,
    });
    assert_eq!(sealed.ok(), Some(true));
    assert_eq!(
        tracks(),
        vec![
            persons,
            format!("track t2 {RECORDING_2} - - -/- automatic 2")
        ]
    );
}

/// An administrator's undo of an automatic seal uses up only an
/// acceptance's own undo. A person's undo the seal carried (a hand back's,
/// a repair's detach) is keyed to what the administrator's undo leaves, so
/// it still brings the person's edition back: when the earlier match comes
/// back and when the album is left with none. An automatic acceptance
/// before the seal keeps the person's undo instead of its own.
#[test]
fn an_admin_undo_keeps_the_persons_undo() {
    use droppedneedle_library::edition::choice;
    use droppedneedle_library::edition::decisions;

    let rig = rig_with_recall(RecallResult::default());
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    let seal = |album: &str, track: &str| {
        rig.store
            .seal_automatic(&AutomaticSeal {
                local_album_id: album.to_owned(),
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: Some(RELEASE_A1.to_owned()),
                tracks: vec![TrackIdentity {
                    local_track_id: track.to_owned(),
                    provider: "musicbrainz".to_owned(),
                    recording_mbid: Some(RECORDING_1.to_owned()),
                    release_mbid: None,
                    release_track_mbid: Some(format!("rt-{track}")),
                    decision_source: DecisionSource::Automatic,
                    row_revision: 1,
                }],
                flag: None,
            })
            .expect("seal lands")
    };
    let admin_undo = |album: &str| {
        let (album_revision, identity_revision) =
            decisions::live_automatic_edition_undo(&rig.db, album)
                .expect("reads")
                .expect("an automatic undo is live");
        rig.change(|tx| {
            decisions::undo_automatic_edition(
                tx,
                album,
                album_revision,
                identity_revision,
                "curator-1",
                2.0,
            )
            .map(|undone| undone.outcome)
        })
    };

    // Handed back, sealed on A1, the administrator undoes the seal: the
    // automatic A2 comes back, and the person's undo brings back their A2.
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-1', 'musicbrainz', '{GROUP_A}', '{RELEASE_A2}', 'manual', 0, 3); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A2}', 'rt-a2', 'manual', 0);"
    ));
    let handed =
        rig.change(|tx| choice::hand_back(tx, &rig.management, "album-1", "curator-1", 1.0));
    assert_eq!(handed, Ok(()));
    assert!(seal("album-1", "t1"));
    assert_eq!(
        admin_undo("album-1"),
        Ok(droppedneedle_library::identity::AutomaticUndone::Restored)
    );
    let undone = rig.change(|tx| choice::undo(tx, "album-1", "curator-1", 3.0));
    assert_eq!(undone, Ok(()));
    assert_eq!(
        rig.identity_tables("album-1")[..2],
        [
            format!("album {GROUP_A} {RELEASE_A2} manual 7"),
            format!("track t1 {RECORDING_1} {RELEASE_A2} rt-a2 -/- manual 5"),
        ]
    );

    // A repair took an exact match off, identification sealed it again,
    // and the administrator's undo leaves no match: the repair's undo
    // still brings the exact match back.
    rig.seed_album(&album_facts("album-2", &[("t2", Some(RECORDING_1))]));
    assert!(seal("album-2", "t2"));
    let detached =
        rig.change(|tx| choice::detach(tx, "album-2", "IDENTITY_FAILED_RECHECK", None, None, 1.0));
    assert!(matches!(detached, Ok(Some(_))), "{detached:?}");
    assert!(seal("album-2", "t2"));
    assert_eq!(
        admin_undo("album-2"),
        Ok(droppedneedle_library::identity::AutomaticUndone::ClearedToReview)
    );
    let undone = rig.change(|tx| choice::undo(tx, "album-2", "curator-1", 3.0));
    assert_eq!(undone, Ok(()));
    assert_eq!(
        rig.identity_tables("album-2")[..2],
        [
            format!(
                "album {GROUP_A} {RELEASE_A1} automatic {}",
                rig.edition_revision("album-2")
            ),
            format!("track t2 {RECORDING_1} {RELEASE_A1} rt-t2 -/- automatic 1"),
        ]
    );

    // Handed back, an identity check accepts A1 before identification
    // seals A3: the acceptance keeps the person's undo instead of its own,
    // so it still brings back their A2.
    rig.seed_album(&album_facts("album-3", &[("t3", Some(RECORDING_1))]));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-3', 'musicbrainz', '{GROUP_A}', '{RELEASE_A2}', 'manual', 0, 3); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t3', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A2}', 'rt-a2', 'manual', 0);"
    ));
    let handed =
        rig.change(|tx| choice::hand_back(tx, &rig.management, "album-3", "curator-1", 1.0));
    assert_eq!(handed, Ok(()));
    let candidate = offering(RELEASE_A1, &["t3"], &[]);
    let accepted =
        rig.change(|tx| choice::accept_automatic(tx, "album-3", &candidate, "R", None, None, 1.0));
    assert!(matches!(accepted, Ok(Some(_))), "{accepted:?}");
    let sealed = rig.store.seal_automatic(&AutomaticSeal {
        local_album_id: "album-3".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A3.to_owned()),
        tracks: vec![TrackIdentity {
            local_track_id: "t3".to_owned(),
            provider: "musicbrainz".to_owned(),
            recording_mbid: Some(RECORDING_1.to_owned()),
            release_mbid: None,
            release_track_mbid: Some("rt-t3".to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        }],
        flag: None,
    });
    assert_eq!(sealed.ok(), Some(true));
    let undone = rig.change(|tx| choice::undo(tx, "album-3", "curator-1", 3.0));
    assert_eq!(undone, Ok(()));
    assert_eq!(
        rig.identity_tables("album-3")[..2],
        [
            format!("album {GROUP_A} {RELEASE_A2} manual 7"),
            format!("track t3 {RECORDING_1} {RELEASE_A2} rt-a2 -/- manual 5"),
        ]
    );
}

/// Whether acquisition counts `group` as in the library.
fn library_holds(rig: &Rig, group: &str) -> bool {
    let db = droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(droppedneedle_acquire::edition::library_holds(&db, group))
        .expect("holdings read")
}

/// An album whose files all name `group`, as a scan leaves it.
fn tagged_album(rig: &Rig, album: &str, track: &str, group: &str) {
    let mut facts = album_facts(album, &[(track, Some(RECORDING_1))]);
    facts.tracks[0].release_group_mbid = Some(group.to_owned());
    rig.seed_album(&facts);
}

/// An administrator undoes the automatic edition of an album that had no
/// match before: the album is left unmatched, flagged, and the files' tags
/// do not make it own the group again.
#[test]
fn an_undone_automatic_edition_does_not_return_through_its_tags() {
    use droppedneedle_library::edition::decisions;

    let rig = rig_with_recall(RecallResult::default());
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    tagged_album(&rig, "album-1", "t1", GROUP_A);
    let sealed = rig.store.seal_automatic(&AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A1.to_owned()),
        tracks: Vec::new(),
        flag: None,
    });
    assert_eq!(sealed.ok(), Some(true));
    assert!(library_holds(&rig, GROUP_A));
    let (album_revision, identity_revision) =
        decisions::live_automatic_edition_undo(&rig.db, "album-1")
            .expect("reads")
            .expect("an automatic undo is live");
    let undone = rig.change(|tx| {
        decisions::undo_automatic_edition(
            tx,
            "album-1",
            album_revision,
            identity_revision,
            "curator-1",
            2.0,
        )
        .map(|undone| undone.outcome)
    });
    assert_eq!(
        undone,
        Ok(droppedneedle_library::identity::AutomaticUndone::ClearedToReview)
    );
    assert!(
        rig.identity_tables("album-1")
            .contains(&"flag unmatched AUTOMATIC_EDITION_UNDONE".to_owned()),
        "{:?}",
        rig.identity_tables("album-1")
    );
    assert!(!library_holds(&rig, GROUP_A));
}

/// A track that lands on an album after its automatic edition leaves that
/// edition's undo live: the album's track list is not its identity.
#[test]
fn an_automatic_edition_undo_outlives_a_later_track() {
    use droppedneedle_library::edition::decisions;

    let rig = rig_with_recall(RecallResult::default());
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    tagged_album(&rig, "album-1", "t1", GROUP_A);
    let sealed = rig.store.seal_automatic(&AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A1.to_owned()),
        tracks: Vec::new(),
        flag: None,
    });
    assert_eq!(sealed.ok(), Some(true));
    rig.run(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) \
         SELECT 't2', local_album_id, root_id, file_path || '2', relative_path || '2', \
             path_hash || '2', file_size_bytes, file_mtime_ns, stat_revision, title, \
             title_folded, album_title, album_title_folded, file_format, ingest_source, \
             imported_at, membership_source, 'indexed' FROM local_tracks WHERE id = 't1';",
    );
    let (album_revision, identity_revision) =
        decisions::live_automatic_edition_undo(&rig.db, "album-1")
            .expect("reads")
            .expect("the automatic undo is still live");
    let undone = rig.change(|tx| {
        decisions::undo_automatic_edition(
            tx,
            "album-1",
            album_revision,
            identity_revision,
            "curator-1",
            2.0,
        )
        .map(|undone| undone.outcome)
    });
    assert!(undone.is_ok(), "{undone:?}");
}

/// A download landing on an album a person detached, or on a guess the
/// files' tags contradict, keeps the album's row and flag as they are: the
/// landing adds its files and their recordings only, dropping a placement
/// left from an earlier match. A landing on an album with no flag places
/// its file on the release it names.
#[test]
fn a_landing_keeps_a_detach_and_a_named_group_flag() {
    use droppedneedle_library::identity::{ImportedFile, ReleaseIdentity, adopt_import};

    let rig = rig_with_recall(RecallResult::default());
    let landed = ReleaseIdentity {
        release_mbid: RELEASE_A1.to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        recording_mbid: RECORDING_1.to_owned(),
        release_track_mbid: "rt-landed".to_owned(),
        album_identity_revision: 1,
        mapping_revision: 1,
    };
    // The guess is the very release the download lands, which a landing
    // would otherwise take as confirming it.
    tagged_album(&rig, "album-1", "t1", GROUP_A);
    tagged_album(&rig, "album-2", "t2", GROUP_B);
    tagged_album(&rig, "album-3", "t3", GROUP_A);
    rig.run(&format!(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES \
         ('album-1', 'unmatched', 'DETACHED_BY_PERSON', '[]', 0), \
         ('album-2', 'unconfirmed', 'NAMED_GROUP_DIFFERS', '[]', 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-2', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'automatic', 0, 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at, \
         row_revision) VALUES ('t2', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A1}', \
         'rt-old', 'automatic', 0, 1);"
    ));
    for (album, track, placed) in [
        ("album-1", "t1", "- - -/- automatic 1"),
        ("album-2", "t2", "- - -/- automatic 2"),
        (
            "album-3",
            "t3",
            &format!("{RELEASE_A1} rt-landed -/- automatic 1"),
        ),
    ] {
        let before: Vec<String> = rig
            .identity_tables(album)
            .into_iter()
            .filter(|line| !line.starts_with("track "))
            .collect();
        let adopted = rig.change(|tx| {
            adopt_import(
                tx,
                &[ImportedFile {
                    track_id: track,
                    identity: &landed,
                    joined: false,
                    set_aside: false,
                }],
                1.0,
            )
            .map_err(Into::into)
        });
        assert_eq!(adopted, Ok(()));
        let tables = rig.identity_tables(album);
        assert!(
            tables.contains(&format!("track {track} {RECORDING_1} {placed}")),
            "{album}: {tables:?}"
        );
        if album == "album-3" {
            continue;
        }
        let after: Vec<String> = tables
            .iter()
            .filter(|line| !line.starts_with("track "))
            .cloned()
            .collect();
        assert_eq!(after, before, "{album}");
    }
}

/// A re-seal on another release takes the revisable rows of the files it
/// did not write off the old release, keeping their recording, and the
/// administrator's undo puts them back. A retraction deletes the automatic
/// rows on the release it withdrew, leaves rows on another release, and
/// the person's undo brings the deleted rows back. A seal that leaves the
/// album row as it was keeps no undo, so it moves no other file's row.
#[test]
fn no_revisable_row_is_left_on_a_release_the_album_left() {
    use droppedneedle_library::edition::choice;
    use droppedneedle_library::edition::decisions;
    use droppedneedle_library::identify::models::{MatchFlag, MatchFlagState};
    use droppedneedle_library::identity::{AutomaticUndone, Inputs, retract};

    let rig = rig_with_recall(RecallResult::default());
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    let identity = |file: &str, recording: &str| TrackIdentity {
        local_track_id: file.to_owned(),
        provider: "musicbrainz".to_owned(),
        recording_mbid: Some(recording.to_owned()),
        release_mbid: None,
        release_track_mbid: Some(format!("rt-{file}")),
        decision_source: DecisionSource::Automatic,
        row_revision: 1,
    };
    let tracks = |album: &str| -> Vec<String> {
        rig.identity_tables(album)
            .into_iter()
            .filter(|line| line.starts_with("track "))
            .collect()
    };

    rig.seed_album(&album_facts(
        "album-1",
        &[
            ("t1", Some(RECORDING_1)),
            ("t2", Some(RECORDING_2)),
            ("t3", Some(RECORDING_3)),
        ],
    ));
    rig.run(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, decision_source, selected_at) \
         VALUES ('t3', 'musicbrainz', '{RECORDING_3}', '{RELEASE_A1}', 'embedded', 0);"
    ));
    let seal = |release: &str, tracks: Vec<TrackIdentity>| {
        rig.store
            .seal_automatic(&AutomaticSeal {
                local_album_id: "album-1".to_owned(),
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: Some(release.to_owned()),
                tracks,
                flag: None,
            })
            .expect("seal lands")
    };
    assert!(seal(
        RELEASE_A1,
        vec![identity("t1", RECORDING_1), identity("t2", RECORDING_2)]
    ));
    assert!(seal(RELEASE_A2, vec![identity("t1", RECORDING_1)]));
    assert_eq!(
        tracks("album-1"),
        vec![
            format!("track t1 {RECORDING_1} {RELEASE_A2} rt-t1 -/- automatic 2"),
            format!("track t2 {RECORDING_2} - - -/- automatic 2"),
            format!("track t3 {RECORDING_3} - - -/- automatic 2"),
        ]
    );
    let (album_revision, identity_revision) =
        decisions::live_automatic_edition_undo(&rig.db, "album-1")
            .expect("reads")
            .expect("an automatic undo is live");
    let undone = rig.change(|tx| {
        decisions::undo_automatic_edition(
            tx,
            "album-1",
            album_revision,
            identity_revision,
            "curator-1",
            2.0,
        )
        .map(|undone| undone.outcome)
    });
    assert_eq!(undone, Ok(AutomaticUndone::Restored));
    assert_eq!(
        tracks("album-1"),
        vec![
            format!("track t1 {RECORDING_1} {RELEASE_A1} rt-t1 -/- automatic 3"),
            format!("track t2 {RECORDING_2} {RELEASE_A1} rt-t2 -/- automatic 3"),
            format!("track t3 {RECORDING_3} {RELEASE_A1} - -/- embedded 3"),
        ]
    );

    rig.seed_album(&album_facts(
        "album-2",
        &[("u1", Some(RECORDING_1)), ("u2", Some(RECORDING_2))],
    ));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-2', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'automatic', 0, 2); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('u1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A1}', 'rt-u1', 'automatic', 0), \
         ('u2', 'musicbrainz', '{RECORDING_2}', '{RELEASE_A2}', 'rt-u2', 'automatic', 0);"
    ));
    let flag = MatchFlag {
        state: MatchFlagState::Unmatched,
        reason_code: "CONFLICTING_TRACK_EVIDENCE".to_owned(),
        release_mbid: None,
        candidates: Vec::new(),
    };
    let retracted = rig.change(|tx| {
        let revision = identify::queue::album_input_revision(tx, "album-2")?;
        let inputs = Inputs {
            input_revision: &revision,
            decline: droppedneedle_library::identity::DeclinePolicy::Respect,
            now: 1.0,
        };
        Ok(retract(tx, "album-2", true, &flag, inputs)?)
    });
    assert!(retracted.is_ok(), "{retracted:?}");
    let on_a2 = format!("track u2 {RECORDING_2} {RELEASE_A2} rt-u2 -/- automatic 1");
    assert_eq!(tracks("album-2"), vec![on_a2.clone()]);
    let undone = rig.change(|tx| choice::undo(tx, "album-2", "curator-1", 2.0));
    assert_eq!(undone, Ok(()));
    assert_eq!(
        tracks("album-2"),
        vec![
            format!("track u1 {RECORDING_1} {RELEASE_A1} rt-u1 -/- automatic 1"),
            format!("track u2 {RECORDING_2} {RELEASE_A2} rt-u2 -/- automatic 2"),
        ]
    );

    rig.seed_album(&album_facts(
        "album-3",
        &[("v1", Some(RECORDING_1)), ("v2", Some(RECORDING_2))],
    ));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-3', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'automatic', 0, 2); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, decision_source, selected_at) \
         VALUES ('v2', 'musicbrainz', '{RECORDING_2}', '{RELEASE_A2}', 'embedded', 0);"
    ));
    let resealed = rig.store.seal_automatic(&AutomaticSeal {
        local_album_id: "album-3".to_owned(),
        release_group_mbid: GROUP_A.to_owned(),
        release_mbid: Some(RELEASE_A1.to_owned()),
        tracks: vec![identity("v1", RECORDING_1)],
        flag: None,
    });
    assert_eq!(resealed.ok(), Some(true));
    assert_eq!(
        tracks("album-3"),
        vec![
            format!("track v1 {RECORDING_1} {RELEASE_A1} rt-v1 -/- automatic 1"),
            format!("track v2 {RECORDING_2} {RELEASE_A2} - -/- embedded 1"),
        ]
    );
    assert_eq!(
        decisions::live_automatic_edition_undo(&rig.db, "album-3").expect("reads"),
        None
    );
}

/// A match by hand stands only on the album's current release. Once a
/// curator approves another edition, placing the files on it takes the
/// file off the release the album left and ends its match by hand.
#[test]
fn a_match_by_hand_ends_once_the_album_leaves_its_release() {
    use droppedneedle_library::identity::remap::{PendingRemap, RemapOrigin, place_choice};
    use droppedneedle_library::identity::{Approved, Offer, Placed, approve};

    let rig = rig_with_recall(RecallResult::default());
    rig.run(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0);",
    );
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-1', 'musicbrainz', '{GROUP_A}', '{RELEASE_A2}', 'manual', 0, 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A2}', 'rt-a2-1', 'manual', 0); \
         INSERT INTO library_track_hand_matches (local_track_id, release_mbid, \
         release_track_mbid, matched_at) VALUES ('t1', '{RELEASE_A2}', 'rt-a2-1', 0);"
    ));
    let approved = rig.change(|tx| {
        Ok(approve(
            tx,
            "album-1",
            &Approved {
                release_group_mbid: GROUP_A,
                release_mbid: Some(RELEASE_A1),
                by_user_id: "curator-1",
                now: 1.0,
            },
            &droppedneedle_library::wiring::NoopTrackRetargeter,
        )?)
    });
    assert_eq!(approved, Ok(()));
    let spot = |file: &str, recording: &str, position: u32| Placed {
        local_track_id: file.to_owned(),
        recording_mbid: recording.to_owned(),
        release_track_mbid: format!("rt-{file}"),
        disc: 1,
        position,
    };
    let placed = rig.change(|tx| {
        Ok(place_choice(
            tx,
            &PendingRemap {
                local_album_id: "album-1".to_owned(),
                release_mbid: RELEASE_A1.to_owned(),
                chosen_by_user_id: Some("curator-1".to_owned()),
                attempts: 0,
                origin: RemapOrigin::AlbumPin,
            },
            &Offer {
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: RELEASE_A1.to_owned(),
                spots: vec![spot("t1", RECORDING_1, 1), spot("t2", RECORDING_2, 2)],
                weighed: vec!["t1".to_owned(), "t2".to_owned()],
                use_anyway: false,
            },
            2.0,
            &droppedneedle_library::wiring::NoopTrackRetargeter,
        )?)
    });
    assert_eq!(placed, Ok((2, 0)));
    assert_eq!(
        rig.identity_tables("album-1")
            .into_iter()
            .filter(|line| line.starts_with("track t1") || line.starts_with("hand match"))
            .collect::<Vec<_>>(),
        vec![format!(
            "track t1 {RECORDING_1} {RELEASE_A1} rt-t1 1/1 manual 2"
        )]
    );
}

/// Album history lists each edition identification moved the album to
/// and the match it took off, newest first. Sealing the match the album
/// already holds writes no audit row.
#[test]
fn album_history_lists_sealed_editions_and_a_withdrawn_match() {
    use droppedneedle_library::catalog_actions::history::HistoryKind;
    use droppedneedle_library::catalog_actions::history::album_history;
    use droppedneedle_library::identify::models::{MatchFlag, MatchFlagState};
    use droppedneedle_library::identity::{Inputs, retract};

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    let seal = |release: &str| {
        rig.store
            .seal_automatic(&AutomaticSeal {
                local_album_id: "album-1".to_owned(),
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: Some(release.to_owned()),
                tracks: vec![TrackIdentity {
                    local_track_id: "t1".to_owned(),
                    provider: "musicbrainz".to_owned(),
                    recording_mbid: Some(RECORDING_1.to_owned()),
                    release_mbid: None,
                    release_track_mbid: Some("rt-t1".to_owned()),
                    decision_source: DecisionSource::Automatic,
                    row_revision: 1,
                }],
                flag: None,
            })
            .expect("seal lands")
    };
    let actions = || {
        rig.texts(
            "SELECT CAST(count(*) AS TEXT) FROM library_catalog_actions \
             WHERE local_album_id = ?1",
            "album-1",
        )
    };
    for release in [RELEASE_A1, RELEASE_A2, RELEASE_A3] {
        assert!(seal(release));
    }
    let audited = actions();
    assert!(seal(RELEASE_A3));
    assert_eq!(actions(), audited, "an unchanged reseal is not audited");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs_f64();
    let flag = MatchFlag {
        state: MatchFlagState::Unmatched,
        reason_code: "CONFLICTING_TRACK_EVIDENCE".to_owned(),
        release_mbid: None,
        candidates: Vec::new(),
    };
    let retracted = rig.change(|tx| {
        let revision = identify::queue::album_input_revision(tx, "album-1")?;
        let inputs = Inputs {
            input_revision: &revision,
            decline: droppedneedle_library::identity::DeclinePolicy::Respect,
            now,
        };
        Ok(retract(tx, "album-1", true, &flag, inputs)?)
    });
    assert!(retracted.is_ok(), "{retracted:?}");

    let kinds: Vec<HistoryKind> = album_history(&rig.db, "album-1", "listener", now)
        .expect("history reads")
        .expect("album live")
        .into_iter()
        .map(|entry| entry.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            HistoryKind::MatchWithdrawn,
            HistoryKind::EditionChanged,
            HistoryKind::EditionChanged,
        ]
    );
}

/// Merging an album into one whose match a person took off moves the
/// merged album's edition across, and the undo rows the target kept go:
/// they name revisions the moved match could reach, so either could put
/// the removed match back over it.
#[test]
fn a_moved_edition_drops_the_targets_undo_rows() {
    use droppedneedle_library::corrections::Corrections;
    use droppedneedle_library::corrections::models::{
        ApplyMeta, MembershipKind, MembershipRequest,
    };

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("album-2", &[("t2", Some(RECORDING_2))]));
    rig.carried("album-1", RELEASE_A1, "automatic", 1);
    rig.run(
        "DELETE FROM library_automatic_edition_undo WHERE local_album_id = 'album-1'; \
         DELETE FROM library_edition_choice_undo WHERE local_album_id = 'album-1'; \
         INSERT INTO library_automatic_edition_undo (id, local_album_id, \
         prior_track_identities_json, expected_post_album_revision, \
         expected_post_identity_revision, reason_code, created_at) \
         VALUES ('auto-album-2', 'album-2', '[]', 1, 1, 'OLD', 0); \
         INSERT INTO library_edition_choice_undo (id, local_album_id, action_id, \
         prior_tracks_json, expected_identity_revision, created_at) \
         VALUES ('choice-album-2', 'album-2', 'action-old', '[]', 1, 0);",
    );
    let corrections = Corrections::new(
        droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens"),
        droppedneedle_library::settings::LibrarySettings::new(
            &crate::common::config_store(&rig._dir.join("settings")),
            None,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let request = MembershipRequest {
        kind: MembershipKind::Merge,
        album_id: None,
        track_ids: vec!["t1".to_owned()],
        expected_album_revisions: Default::default(),
        target_album_id: Some("album-2".to_owned()),
        title: None,
        album_artist_name: None,
        identity_choice: Default::default(),
    };
    let preview = corrections
        .preview_membership(&request, "admin")
        .expect("previewed");

    corrections
        .apply_membership(
            &request,
            &ApplyMeta {
                preview_token: preview.token,
                idempotency_key: None,
                actor: "admin".to_owned(),
            },
        )
        .expect("merged");

    assert_eq!(
        rig.identity_tables("album-2")
            .into_iter()
            .filter(|line| line.contains("undo") || line.starts_with("album"))
            .collect::<Vec<_>>(),
        vec![format!("album {GROUP_A} {RELEASE_A1} automatic 2")]
    );
}

/// An edition action from a page that showed an earlier guess is refused
/// once that guess was taken off and another sealed: the new guess never
/// takes a revision the album had before. The page's current revision
/// still works.
#[tokio::test]
async fn a_new_guess_never_takes_an_earlier_guess_revision() {
    use droppedneedle_library::edition::choice;
    use droppedneedle_library::identify::models::{MatchFlag, MatchFlagState};
    use droppedneedle_library::jobs::models::OperationError;
    use droppedneedle_library::reasons;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    let guess = |group: &str, release: &str| AutomaticSeal {
        local_album_id: "album-1".to_owned(),
        release_group_mbid: group.to_owned(),
        release_mbid: Some(release.to_owned()),
        tracks: Vec::new(),
        flag: Some(MatchFlag {
            state: MatchFlagState::Unconfirmed,
            reason_code: "BEST_GUESS".to_owned(),
            release_mbid: Some(release.to_owned()),
            candidates: Vec::new(),
        }),
    };
    let db = droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens");
    let platform = crate::common::TestPlatform::on(&db, &rig._dir)
        .settings(crate::common::config_store(&rig._dir.join("settings")))
        .build()
        .await;
    let library = crate::common::library::library_asking(&platform, rig.providers.clone());
    let operations = crate::common::library::operations(&library);
    let shown = || {
        operations
            .edition_status("album-1")
            .expect("edition status reads")
            .map_or(0, |status| status.identity_revision)
    };

    assert!(
        rig.store
            .seal_automatic(&guess(GROUP_A, RELEASE_A1))
            .expect("first guess lands")
    );
    let earlier = shown();
    rig.change(|tx| choice::detach(tx, "album-1", "RECHECK_FAILED", None, None, 2.0))
        .expect("guess taken off");
    assert!(
        rig.store
            .seal_automatic(&guess(GROUP_B, RELEASE_B1))
            .expect("second guess lands")
    );

    for refused in [
        operations
            .confirm_match("album-1", earlier, "curator-1")
            .map(|_| ()),
        operations.undo_edition_choice("album-1", earlier, "curator-1", None),
    ] {
        assert!(
            matches!(
                refused,
                Err(OperationError::Conflict(reason)) if reason == reasons::EDITION_CHANGED
            ),
            "{refused:?}"
        );
    }
    let identity = rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("identity");
    assert_eq!(identity.decision_source, DecisionSource::Automatic);
    assert_eq!(identity.release_mbid.as_deref(), Some(RELEASE_B1));

    operations
        .confirm_match("album-1", shown(), "curator-1")
        .expect("the current guess confirms");

    // A match carried from v2 can sit far above the catalog revision: the
    // guess after it still starts above it.
    rig.seed_album(&album_facts("album-2", &[("t2", Some(RECORDING_1))]));
    rig.carried("album-2", RELEASE_A1, "automatic", 1000);
    rig.change(|tx| choice::detach(tx, "album-2", "RECHECK_FAILED", None, None, 3.0))
        .expect("carried match taken off");
    assert!(
        rig.store
            .seal_automatic(&AutomaticSeal {
                local_album_id: "album-2".to_owned(),
                ..guess(GROUP_B, RELEASE_B1)
            })
            .expect("guess lands")
    );
    assert!(rig.edition_revision("album-2") > 1000);
    let refused = operations.confirm_match("album-2", 1000, "curator-1");
    assert!(
        matches!(
            refused,
            Err(OperationError::Conflict(reason)) if reason == reasons::EDITION_CHANGED
        ),
        "{refused:?}"
    );
}

/// A merge previewed while the album it joins held an automatic edition is
/// refused once that edition is dropped and the same release is chosen by
/// hand: the edition is on the same release, so only its source and
/// revision tell the two apart.
#[test]
fn a_rechosen_edition_makes_a_merge_preview_stale() {
    use droppedneedle_library::corrections::Corrections;
    use droppedneedle_library::corrections::models::{
        ApplyMeta, CorrectionError, MembershipKind, MembershipRequest,
    };
    use droppedneedle_library::edition::choice;

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("album-2", &[("t2", Some(RECORDING_2))]));
    // The merged file already sits on the release. Otherwise a person's
    // edition queues a placement for it, which changes the outcome for a
    // reason that has nothing to do with the token.
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('album-2', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'automatic', 0, 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', '{RELEASE_A1}', 'rt-t1', 'automatic', 0);"
    ));
    let corrections = Corrections::new(
        droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens"),
        droppedneedle_library::settings::LibrarySettings::new(
            &crate::common::config_store(&rig._dir.join("settings")),
            None,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let request = MembershipRequest {
        kind: MembershipKind::Merge,
        album_id: None,
        track_ids: vec!["t1".to_owned()],
        expected_album_revisions: Default::default(),
        target_album_id: Some("album-2".to_owned()),
        title: None,
        album_artist_name: None,
        identity_choice: Default::default(),
    };
    let preview = corrections
        .preview_membership(&request, "admin")
        .expect("previewed");

    let dropped = rig.change(|tx| {
        choice::detach(tx, "album-2", "IDENTIFY_FAILED_RECHECK", None, None, 1.0).map(|_| ())
    });
    assert_eq!(dropped, Ok(()));
    let chosen = rig.change(|tx| {
        choice::choose(
            tx,
            "album-2",
            &offering(RELEASE_A1, &["t2"], &[]),
            Some("curator-1"),
            false,
            1.0,
        )
        .map(|_| ())
    });
    assert_eq!(chosen, Ok(()));
    assert!(
        rig.identity_tables("album-2").contains(&format!(
            "album {GROUP_A} {RELEASE_A1} manual {}",
            rig.edition_revision("album-2")
        )),
        "the edition is chosen by hand"
    );

    let refused = corrections.apply_membership(
        &request,
        &ApplyMeta {
            preview_token: preview.token,
            idempotency_key: None,
            actor: "admin".to_owned(),
        },
    );
    assert!(
        matches!(refused, Err(CorrectionError::Conflict(_))),
        "a preview from before the drop is stale"
    );
}

/// The existing-matches repair never rechecks an edition carried over from
/// v2 for removal, and reports one whose files contradict its release as a
/// person's identity, never as safe to detach.
#[test]
fn the_existing_matches_repair_reports_a_v2_choice_as_a_persons() {
    use droppedneedle_library::identify::models::{EvidenceClass, TrackEvidence};
    use droppedneedle_library::reidentify::models::CandidateTrack;
    use droppedneedle_library::reidentify::models::ReidentificationCandidate;
    use droppedneedle_library::repairs::{classify, store};

    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.carried("album-1", RELEASE_A1, "legacy_import", 1);

    let estimate = store::estimate_repair(&rig.db, &[]).expect("estimate reads");
    assert_eq!(
        estimate.identity_count, 0,
        "a v2 choice is not rechecked for removal"
    );

    let subject = store::subject(&rig.db, "album-1")
        .expect("subject reads")
        .expect("album checked");
    let identity = subject.identity.expect("identity");
    let contradicted = ReidentificationCandidate {
        candidate_key: RELEASE_A1.to_owned(),
        automatic_safe: false,
        evidence: identify::models::CandidateEvidence {
            candidate_key: RELEASE_A1.to_owned(),
            release_group_mbid: GROUP_A.to_owned(),
            release_mbid: Some(RELEASE_A1.to_owned()),
            album_title: "Some Album".to_owned(),
            album_artist_name: "Some Artist".to_owned(),
            track_evidence: vec![TrackEvidence {
                local_track_id: "t1".to_owned(),
                classification: EvidenceClass::Contradictory,
                evidence_kinds: Vec::new(),
                recording_mbid: None,
                release_track_mbid: None,
                diff: None,
            }],
            score: 0.0,
            reason_code: "CONFLICTING_TRACK_EVIDENCE".to_owned(),
            distance: 1.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        },
        artist_mbid: None,
        release_type: None,
        release_date: None,
        local_album_title: "Some Album".to_owned(),
        local_album_artist_name: "Some Artist".to_owned(),
        album_title_classification: EvidenceClass::Supported,
        album_artist_classification: EvidenceClass::Supported,
        tracks: vec![CandidateTrack {
            local_track_id: "t1".to_owned(),
            title: None,
            disc_number: Some(1),
            position: Some(1),
        }],
        unmatched_expected_tracks: Vec::new(),
        unmatched_expected_track_ids: Vec::new(),
    };
    let verdict = classify::existing_match(&identity, Some(&contradicted), 1, 1);
    assert_eq!(
        verdict.finding_code,
        droppedneedle_library::repairs::models::FindingCode::ManualIdentity
    );
}

/// A rescan changes the album's files while identification is recalling
/// candidates: the attempt writes nothing for files it never read, lands
/// as `INPUT_MOVED`, and the album is queued again on its new files.
#[tokio::test]
async fn an_attempt_on_files_that_moved_writes_nothing_and_queues_them() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    let service = service_during_recall(
        &rig,
        recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]),
        "UPDATE local_tracks SET stat_revision = 'stat-2' WHERE local_album_id = 'album-1'",
    );

    let report = rig
        .attempt(&service, "job-1", "album-1")
        .await
        .expect("report");

    assert_eq!(report.reason_code, "INPUT_MOVED");
    assert_eq!(report.job.state, JobState::Failed);
    assert_eq!(rig.identity_tables("album-1"), Vec::<String>::new());
    let queued = rig.texts(
        "SELECT id FROM library_identify_jobs WHERE local_album_id = ?1 AND state = 'queued'",
        "album-1",
    );
    assert_eq!(queued.len(), 1, "the new files are queued: {queued:?}");
    assert_ne!(queued[0], "job-1");
    let activity = droppedneedle_library::activity::store::identification_snapshot(&rig.db, 0.0)
        .expect("activity reads");
    assert_eq!(
        (activity.failed, activity.failure),
        (0, None),
        "files that moved are no failure"
    );
}

/// The attempt's lease lapsed and another worker claimed the job while it
/// was recalling: the attempt lands nothing, its seal included, and the
/// job stays with the worker that holds it now.
#[tokio::test]
async fn an_attempt_whose_lease_was_taken_over_lands_nothing() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    let service = service_during_recall(
        &rig,
        recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]),
        "UPDATE library_identify_jobs SET lease_expires_at = 120000 WHERE id = 'job-1'",
    );

    let report = rig.attempt(&service, "job-1", "album-1").await;

    assert!(report.is_none(), "{report:?}");
    assert_eq!(rig.identity_tables("album-1"), Vec::<String>::new());
    assert_eq!(
        rig.texts(
            "SELECT state || ' ' || lease_expires_at FROM library_identify_jobs WHERE id = ?1",
            "job-1"
        ),
        vec!["running 120000".to_owned()]
    );
}

/// After a person takes an album's match off, or its automatic edition is
/// undone with nothing put back, identification no person asked for
/// leaves the album alone: it asks MusicBrainz nothing, writes no match
/// and keeps the flag, even when the decline lands during the attempt. A
/// person asking to look again still identifies it, also when their ask
/// folds into a job that was already waiting.
#[tokio::test]
async fn a_declined_album_waits_for_a_person() {
    let rig = rig_with_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    let flag = |album: &str| {
        rig.texts(
            "SELECT state || ' ' || reason_code || ' ' || updated_at \
             FROM library_album_match_state WHERE local_album_id = ?1",
            album,
        )
    };

    // (i) Declined before the attempt: nothing is recalled or written.
    rig.seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    rig.run(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-1', 'unmatched', 'DETACHED_BY_PERSON', \
         '[]', 7)",
    );
    let report = rig
        .attempt(&rig.service, "job-1", "album-1")
        .await
        .expect("report");
    assert_eq!(
        (
            report.outcome,
            report.reason_code.as_str(),
            report.job.state
        ),
        (
            IdentificationOutcome::KeptTagged,
            "PERSON_DECLINED",
            JobState::Succeeded
        )
    );
    assert!(rig.providers.recalled.lock().unwrap().is_empty());
    assert_eq!(
        rig.identity_tables("album-1"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()]
    );
    assert_eq!(flag("album-1"), vec!["unmatched DETACHED_BY_PERSON 7"]);

    // (ii) Declined while the attempt recalls: the seal writes nothing.
    rig.seed_album(&album_facts("album-2", &[("t2", Some(RECORDING_1))]));
    let service = service_during_recall(
        &rig,
        recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]),
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-2', 'unmatched', \
         'AUTOMATIC_EDITION_UNDONE', '[]', 7)",
    );
    let report = rig
        .attempt(&service, "job-2", "album-2")
        .await
        .expect("report");
    assert_eq!(
        (report.outcome, report.reason_code.as_str()),
        (IdentificationOutcome::KeptTagged, "PERSON_DECLINED")
    );
    assert_eq!(
        rig.identity_tables("album-2"),
        vec!["flag unmatched AUTOMATIC_EDITION_UNDONE".to_owned()]
    );
    assert_eq!(
        flag("album-2"),
        vec!["unmatched AUTOMATIC_EDITION_UNDONE 7"]
    );

    // (iii) A person's "look again" takes over the waiting automatic job,
    // which then runs as theirs and identifies the album.
    rig.seed_album(&album_facts("album-3", &[("t3", Some(RECORDING_1))]));
    rig.run(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
         VALUES ('curator-1', 'Curator', 'admin', 0); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-3', 'unmatched', 'DETACHED_BY_PERSON', \
         '[]', 7)",
    );
    rig.service
        .enqueue_album(
            "job-3",
            "album-3",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    let handed = rig.change(|tx| {
        droppedneedle_library::edition::choice::hand_back(
            tx,
            &rig.management,
            "album-3",
            "curator-1",
            1.0,
        )
    });
    assert_eq!(handed, Ok(()));
    assert_eq!(
        rig.texts(
            "SELECT id || ' ' || kind || ' ' || COALESCE(requested_by_user_id, '-') \
             FROM library_identify_jobs WHERE local_album_id = ?1",
            "album-3",
        ),
        vec!["job-3 manual curator-1"]
    );
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-3", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::Identified);
    let tables = rig.identity_tables("album-3");
    assert!(
        tables[0].starts_with(&format!("album {GROUP_A} {RELEASE_A1} automatic")),
        "{tables:?}"
    );
    assert!(flag("album-3").is_empty());

    // (iv) The files move while a person's attempt recalls: the job queued
    // for the new files is theirs too.
    rig.seed_album(&album_facts("album-4", &[("t4", Some(RECORDING_1))]));
    rig.run(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('album-4', 'unmatched', 'DETACHED_BY_PERSON', \
         '[]', 7)",
    );
    let service = service_during_recall(
        &rig,
        recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]),
        "UPDATE local_tracks SET stat_revision = 'stat-2' WHERE local_album_id = 'album-4'",
    );
    service
        .enqueue_album(
            "job-4",
            "album-4",
            IdentifyKind::Manual,
            "rev-1",
            Some("curator-1"),
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = service
        .run_claimed_job("job-4", 0)
        .await
        .unwrap()
        .expect("report");
    assert_eq!(report.reason_code, "INPUT_MOVED");
    assert_eq!(
        rig.texts(
            "SELECT kind || ' ' || COALESCE(requested_by_user_id, '-') \
             FROM library_identify_jobs WHERE local_album_id = ?1 AND state = 'queued'",
            "album-4",
        ),
        vec!["manual curator-1"]
    );
}

// ---------------------------------------------------------------------------
// A person's identity commands: what each leaves behind, and so what an
// undo can still bring back.
// ---------------------------------------------------------------------------

/// A candidate offering `release` of [`GROUP_A`], with `supported` placed
/// on disc 1 in order (release track `rt-<file>`) and `other` weighed but
/// not supported.
fn offering(
    release: &str,
    supported: &[&str],
    other: &[&str],
) -> droppedneedle_library::reidentify::models::ReidentificationCandidate {
    use droppedneedle_library::identify::models::{EvidenceClass, TrackEvidence};
    use droppedneedle_library::reidentify::models::CandidateTrack;
    use droppedneedle_library::reidentify::models::ReidentificationCandidate;
    let evidence = |file: &str, class: EvidenceClass| TrackEvidence {
        local_track_id: file.to_owned(),
        classification: class,
        evidence_kinds: Vec::new(),
        recording_mbid: Some(RECORDING_1.to_owned()),
        release_track_mbid: Some(format!("rt-{file}")),
        diff: None,
    };
    ReidentificationCandidate {
        candidate_key: key(GROUP_A, release),
        automatic_safe: true,
        evidence: identify::models::CandidateEvidence {
            candidate_key: key(GROUP_A, release),
            release_group_mbid: GROUP_A.to_owned(),
            release_mbid: Some(release.to_owned()),
            album_title: "Some Album".to_owned(),
            album_artist_name: "Some Artist".to_owned(),
            track_evidence: supported
                .iter()
                .map(|file| evidence(file, EvidenceClass::Supported))
                .chain(
                    other
                        .iter()
                        .map(|file| evidence(file, EvidenceClass::Contradictory)),
                )
                .collect(),
            score: 1.0,
            reason_code: "SUPPORTED".to_owned(),
            distance: 0.0,
            penalties: Vec::new(),
            release_date: None,
            country: None,
            media_formats: Vec::new(),
            disambiguation: None,
            total_tracks: None,
        },
        artist_mbid: None,
        release_type: None,
        release_date: None,
        local_album_title: "Some Album".to_owned(),
        local_album_artist_name: "Some Artist".to_owned(),
        album_title_classification: EvidenceClass::Supported,
        album_artist_classification: EvidenceClass::Supported,
        tracks: supported
            .iter()
            .chain(other)
            .enumerate()
            .map(|(index, file)| CandidateTrack {
                local_track_id: (*file).to_owned(),
                title: None,
                disc_number: Some(1),
                position: Some(index as u32 + 1),
            })
            .collect(),
        unmatched_expected_tracks: Vec::new(),
        unmatched_expected_track_ids: Vec::new(),
    }
}

/// Each person's command leaves exactly what its rule says in the album's
/// match, its files' matches, its flag, both undos, the queued placement,
/// the custom edition, "leave unmanaged" and its reviews:
///
/// - choosing places the files as the person's and keeps "leave
///   unmanaged"; confirming makes a best guess the person's but leaves a
///   v2 choice as it is;
/// - handing back ends the custom edition, keeps tags-carried rows, queues
///   identification, and its undo still brings the edition back after that
///   identification sealed;
/// - a repair's or a person's removal takes the match, its files' rows,
///   the custom edition and the queued placement, leaves no automatic undo
///   behind, and undo brings all of it back;
/// - undoing an automatic edition with nothing before it leaves no undo
///   for a later match to meet;
/// - approving a review settles only that review, leaves the track rows,
///   and queues the files to be placed as the curator's choice;
/// - a match by hand ends when a choice writes its file's row, and the
///   choice's undo brings it back; choosing the edition again keeps a
///   standing one and leaves its track out of the missing titles;
/// - placing the files on a chosen edition ends an old match by hand of a
///   file it writes.
///
/// Every row is checked and every difference reported together.
#[tokio::test]
async fn person_commands_leave_what_their_rule_says() {
    use droppedneedle_library::edition::choice;
    use droppedneedle_library::edition::decisions;

    let rig = rig_with_recall(recall(vec![release(
        GROUP_A,
        RELEASE_A1,
        &[RECORDING_1, RECORDING_2],
    )]));
    let mut differ: Vec<String> = Vec::new();
    let mut check = |row: &str, actual: Vec<String>, expected: Vec<String>| {
        if actual != expected {
            differ.push(format!("{row}:\n  got  {actual:?}\n  want {expected:?}"));
        }
    };
    let lines = |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };
    let without_reviews = |album: &str| -> Vec<String> {
        rig.identity_tables(album)
            .into_iter()
            .filter(|line| !line.starts_with("review "))
            .collect()
    };
    let seal = |album: &str, release: Option<&str>, track: Option<&str>| {
        rig.store
            .seal_automatic(&AutomaticSeal {
                local_album_id: album.to_owned(),
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: release.map(str::to_owned),
                tracks: track
                    .map(|track| TrackIdentity {
                        local_track_id: track.to_owned(),
                        provider: "musicbrainz".to_owned(),
                        recording_mbid: Some(RECORDING_1.to_owned()),
                        release_mbid: None,
                        release_track_mbid: Some(format!("rt-{track}")),
                        decision_source: DecisionSource::Automatic,
                        row_revision: 1,
                    })
                    .into_iter()
                    .collect(),
                flag: None,
            })
            .expect("seal lands")
    };

    // A repair takes off an exact automatic match: nothing of it is left
    // to match the album's next seal, and its carried undo follows that
    // seal and brings the exact match back.
    rig.seed_album(&album_facts("a", &[("a1", Some(RECORDING_1))]));
    assert!(seal("a", Some(RELEASE_A1), Some("a1")));
    let removed =
        rig.change(|tx| choice::detach(tx, "a", "IDENTITY_FAILED_RECHECK", None, None, 1.0));
    check(
        "repair removes",
        rig.identity_tables("a"),
        lines(&[
            "flag unmatched IDENTITY_FAILED_RECHECK",
            "choice undo 0 carried",
        ]),
    );
    assert!(removed.is_ok_and(|action| action.is_some()));
    assert!(seal("a", None, None));
    check(
        "a group-only seal after the repair meets no automatic undo",
        vec![format!(
            "{:?}",
            decisions::live_automatic_edition_undo(&rig.db, "a").expect("reads")
        )],
        lines(&["None"]),
    );
    let undone = rig.change(|tx| choice::undo(tx, "a", "curator-1", 2.0));
    check(
        "the repair's carried undo brings the exact match back",
        vec![format!("{undone:?}")]
            .into_iter()
            .chain(rig.identity_tables("a"))
            .collect(),
        vec![
            "Ok(())".to_owned(),
            format!(
                "album {GROUP_A} {RELEASE_A1} automatic {}",
                rig.edition_revision("a")
            ),
            format!("track a1 {RECORDING_1} {RELEASE_A1} rt-a1 -/- automatic 1"),
        ],
    );

    // A person takes off a group-only match with a custom edition and a
    // queued placement: all of it goes, and undo brings all of it back.
    rig.seed_album(&album_facts("b", &[("b1", Some(RECORDING_1))]));
    rig.manifest("b", "m-b");
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at, row_revision) \
         VALUES ('b', 'musicbrainz', '{GROUP_A}', 'manual', 0, 3); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, decision_source, selected_at) \
         VALUES ('b1', 'musicbrainz', '{RECORDING_1}', 'manual', 0); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
         activated_at) VALUES ('b', 'm-b', 0); \
         INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, origin, \
         queued_at) VALUES ('b', '{RELEASE_A1}', 'place_only', 0);"
    ));
    let removed = rig.change(|tx| choice::detach_by_person(tx, "b", "DETACHED", "curator-1", 1.0));
    assert!(removed.is_ok_and(|action| action.is_some()));
    check(
        "a person removes",
        rig.identity_tables("b"),
        lines(&["flag unmatched DETACHED", "choice undo 0"]),
    );
    let undone = rig.change(|tx| choice::undo(tx, "b", "curator-1", 2.0));
    check(
        "undo after a person removes",
        vec![format!("{undone:?}")]
            .into_iter()
            .chain(rig.identity_tables("b"))
            .collect(),
        vec![
            "Ok(())".to_owned(),
            format!("album {GROUP_A} - manual {}", rig.edition_revision("b")),
            format!("track b1 {RECORDING_1} - - -/- manual 1"),
            format!("remap place_only {RELEASE_A1} -"),
            "custom m-b".to_owned(),
        ],
    );

    // An automatic edition with nothing before it is undone: no undo row
    // is left, an older choice undo included, and the album is marked
    // undone, even when an acceptance's own undo gave a flag back (its
    // candidates stay).
    for (album, choice_undo, candidates) in [("c", 5, "[]"), ("d", 2, "[1]")] {
        rig.seed_album(&album_facts(album, &[(format!("{album}1").as_str(), None)]));
        rig.run(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{album}', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'automatic', 0, 2); \
             INSERT INTO library_automatic_edition_undo (id, local_album_id, \
             prior_track_identities_json, expected_post_album_revision, \
             expected_post_identity_revision, reason_code, created_at) \
             VALUES ('auto-{album}', '{album}', '[]', 1, 2, 'R', 0); \
             INSERT INTO library_catalog_actions (id, action_kind, local_album_id, \
             before_json, after_json, reason_code, created_at) \
             VALUES ('accept-{album}', 'automatic_exact_edition', '{album}', '{{}}', '{{}}', \
             'R', 0); \
             INSERT INTO library_edition_choice_undo (id, local_album_id, action_id, \
             prior_tracks_json, prior_match_state_json, expected_identity_revision, created_at) \
             VALUES ('choice-{album}', '{album}', 'accept-{album}', '[]', \
             '{{\"state\":\"unconfirmed\",\"reason_code\":\"OLD\",\"candidates_json\":\"[1]\"}}', \
             {choice_undo}, 0);"
        ));
        let undone = rig.change(|tx| {
            decisions::undo_automatic_edition(tx, album, 1, 2, "curator-1", 1.0)
                .map(|outcome| outcome.outcome)
        });
        check(
            &format!("undo automatic to review, choice undo at {choice_undo}"),
            vec![format!("{undone:?}")]
                .into_iter()
                .chain(without_reviews(album))
                .chain(rig.texts(
                    "SELECT 'candidates ' || candidates_json FROM library_album_match_state \
                     WHERE local_album_id = ?1",
                    album,
                ))
                .collect(),
            vec![
                format!(
                    "{:?}",
                    Ok::<_, String>(
                        droppedneedle_library::identity::AutomaticUndone::ClearedToReview
                    )
                ),
                "flag unmatched AUTOMATIC_EDITION_UNDONE".to_owned(),
                format!("candidates {candidates}"),
            ],
        );
    }

    // Handing back a custom edition: it ends, the person's rows go back to
    // automatic choice, the tags' rows keep their source, identification
    // is queued, and after it sealed, undo brings the edition back.
    rig.seed_album(&album_facts(
        "f",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    rig.manifest("f", "m-f");
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at, row_revision) \
         VALUES ('f', 'musicbrainz', '{GROUP_A}', 'manual', 0, 3); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, decision_source, selected_at) \
         VALUES ('t1', 'musicbrainz', '{RECORDING_1}', 'manual', 0), \
         ('t2', 'musicbrainz', '{RECORDING_2}', 'embedded', 0); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
         activated_at) VALUES ('f', 'm-f', 0);"
    ));
    let handed =
        rig.change(|tx| choice::hand_back(tx, &rig.management, "f", "curator-1", 1.0).map(|_| ()));
    check(
        "hand back",
        vec![format!("{handed:?}")]
            .into_iter()
            .chain(rig.identity_tables("f"))
            .chain(rig.waiting_jobs("f"))
            .collect(),
        vec![
            "Ok(())".to_owned(),
            format!("album {GROUP_A} - automatic 4"),
            format!("track t1 {RECORDING_1} - - -/- automatic 2"),
            format!("track t2 {RECORDING_2} - - -/- embedded 1"),
            "choice undo 4 carried".to_owned(),
            "job manual".to_owned(),
        ],
    );
    let report = rig
        .attempt(&rig.service, "job-f", "f")
        .await
        .expect("report");
    assert_eq!(report.outcome, IdentificationOutcome::Identified);
    let undone = rig.change(|tx| choice::undo(tx, "f", "curator-1", 2.0));
    check(
        "undo after the identification a hand back queued",
        vec![format!("{undone:?}")]
            .into_iter()
            .chain(
                rig.identity_tables("f")
                    .into_iter()
                    .filter(|line| !line.starts_with("track ")),
            )
            .collect(),
        vec![
            "Ok(())".to_owned(),
            format!("album {GROUP_A} - manual 6"),
            "custom m-f".to_owned(),
        ],
    );

    // A curator approves a release with evidence: the album is theirs, its
    // files wait to be placed as their choice, the track rows are left,
    // and only the approved review settles.
    rig.seed_album(&album_facts("g", &[("g1", Some(RECORDING_1))]));
    rig.manifest("g", "m-g");
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('g', 'musicbrainz', '{GROUP_A}', '{RELEASE_A2}', 'automatic', 0, 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('g', 'unconfirmed', 'OLD', '[]', 0); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, \
         activated_at) VALUES ('g', 'm-g', 0); \
         INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, origin, \
         queued_at) VALUES ('g', '{RELEASE_A2}', 'place_only', 0);"
    ));
    for review in ["rev-g", "rev-h"] {
        droppedneedle_library::test_support::file_review(
            rig.store.as_ref(),
            review,
            "g",
            "EDITION_UNCERTAIN",
            vec![offering(RELEASE_A1, &["g1"], &[]).evidence],
        )
        .unwrap();
    }
    assert_eq!(
        rig.service
            .approve_candidate("rev-g", "curator-1", &key(GROUP_A, RELEASE_A1)),
        Ok(true)
    );
    check(
        "approve a release",
        rig.identity_tables("g"),
        vec![
            format!("album {GROUP_A} {RELEASE_A1} manual 2"),
            "choice undo 2".to_owned(),
            format!("remap album_pin {RELEASE_A1} curator-1"),
            "review rev-g approved".to_owned(),
            "review rev-h pending".to_owned(),
        ],
    );

    // "Looks right" makes a best guess the person's; a v2 choice already
    // is one and keeps its source.
    for (album, source, after) in [
        ("h", "automatic", "manual 3"),
        ("i", "legacy_import", "legacy_import 2"),
    ] {
        rig.seed_album(&album_facts(
            album,
            &[(format!("{album}1").as_str(), Some(RECORDING_1))],
        ));
        rig.run(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
             VALUES ('{album}', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', '{source}', 0, 2); \
             INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES ('{album}', 'unconfirmed', 'GUESS', '[]', 0);"
        ));
        let confirmed = rig.change(|tx| choice::confirm(tx, album, "curator-1", 1.0));
        let undo = after.split(' ').next_back().unwrap_or_default();
        check(
            &format!("confirm a {source} match"),
            vec![format!("{confirmed:?}")]
                .into_iter()
                .chain(rig.identity_tables(album))
                .collect(),
            vec![
                format!("Ok({album:?})"),
                format!("album {GROUP_A} {RELEASE_A1} {after}"),
                format!("choice undo {undo}"),
            ],
        );
    }

    // Choosing places the supported file as the person's, leaves the other
    // unplaced as theirs, keeps "leave unmanaged", and settles the reviews.
    rig.seed_album(&album_facts(
        "j",
        &[("j1", Some(RECORDING_1)), ("j2", Some(RECORDING_2))],
    ));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('j', 'musicbrainz', '{GROUP_A}', '{RELEASE_A2}', 'automatic', 0, 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
         VALUES ('j2', 'musicbrainz', '{RECORDING_2}', '{RELEASE_A2}', 'old', 'automatic', 0); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('j', 'unconfirmed', 'GUESS', '[]', 0); \
         INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, origin, \
         queued_at) VALUES ('j', '{RELEASE_A2}', 'place_only', 0); \
         INSERT INTO library_management_exclusions (local_album_id, reason, \
         excluded_by_user_id, excluded_at) VALUES ('j', 'administrator_choice', 'curator-1', 0);"
    ));
    droppedneedle_library::test_support::file_review(
        rig.store.as_ref(),
        "rev-j",
        "j",
        "EDITION_UNCERTAIN",
        Vec::new(),
    )
    .unwrap();
    let chosen = rig.change(|tx| {
        choice::choose(
            tx,
            "j",
            &offering(RELEASE_A1, &["j1"], &["j2"]),
            Some("curator-1"),
            false,
            1.0,
        )
        .map(|choice| choice.extra_track_ids)
    });
    check(
        "choose",
        vec![format!("{chosen:?}")]
            .into_iter()
            .chain(rig.identity_tables("j"))
            .collect(),
        vec![
            format!("{:?}", Ok::<_, String>(vec!["j2".to_owned()])),
            format!("album {GROUP_A} {RELEASE_A1} manual 2"),
            format!("track j1 {RECORDING_1} {RELEASE_A1} rt-j1 1/1 manual 1"),
            format!("track j2 {RECORDING_2} - - -/- manual 2"),
            "choice undo 2".to_owned(),
            "exclusion administrator_choice".to_owned(),
            "review rev-j approved".to_owned(),
        ],
    );

    // A person matches k2 by hand on their edition. Choosing that edition
    // again keeps the match, and its track is not missing; choosing
    // another one ends it, and undo brings it back; choosing the first
    // edition again after another never brings an ended match back.
    rig.seed_album(&album_facts(
        "k",
        &[("k1", Some(RECORDING_1)), ("k2", Some(RECORDING_2))],
    ));
    let choose = |release: &str, supported: &[&str], other: &[&str]| {
        let mut candidate = offering(release, supported, other);
        candidate.unmatched_expected_tracks = vec!["track k2".to_owned()];
        candidate.unmatched_expected_track_ids = vec!["rt-k2".to_owned()];
        rig.change(|tx| choice::choose(tx, "k", &candidate, Some("curator-1"), false, 1.0))
            .map(|chosen| chosen.missing_titles)
    };
    let by_hand = || -> Vec<String> {
        rig.identity_tables("k")
            .into_iter()
            .filter(|line| line.starts_with("hand match") || line.starts_with("track k2"))
            .collect()
    };
    let matched = format!("track k2 {RECORDING_2} {RELEASE_A1} rt-k2 1/2");
    assert!(choose(RELEASE_A1, &["k1"], &["k2"]).is_ok());
    let hand = rig.change(|tx| {
        Ok(droppedneedle_library::identity::hand_match(
            tx,
            &droppedneedle_library::identity::Matched {
                album_id: "k",
                track_id: "k2",
                release_mbid: RELEASE_A1,
                release_track_mbid: "rt-k2",
                recording_mbid: RECORDING_2,
                disc: 1,
                position: 2,
                actor: "curator-1",
                now: 1.0,
                now_ms: 1_000,
            },
        )?)
    });
    assert_eq!(hand, Ok(()));
    let again = choose(RELEASE_A1, &["k1"], &["k2"]);
    check(
        "choosing the edition a match by hand stands on",
        vec![format!("{again:?}")]
            .into_iter()
            .chain(by_hand())
            .collect(),
        vec![
            format!("{:?}", Ok::<Vec<String>, String>(Vec::new())),
            format!("{matched} manual 1"),
            "hand match k2".to_owned(),
        ],
    );
    assert!(choose(RELEASE_A2, &["k1", "k2"], &[]).is_ok());
    check(
        "choosing another edition ends the match by hand",
        by_hand(),
        vec![format!(
            "track k2 {RECORDING_1} {RELEASE_A2} rt-k2 1/2 manual 2"
        )],
    );
    let undone = rig.change(|tx| choice::undo(tx, "k", "curator-1", 2.0));
    check(
        "undo brings the match by hand back",
        vec![format!("{undone:?}")]
            .into_iter()
            .chain(by_hand())
            .collect(),
        vec![
            "Ok(())".to_owned(),
            format!("{matched} manual 3"),
            "hand match k2".to_owned(),
        ],
    );
    assert!(choose(RELEASE_A2, &["k1", "k2"], &[]).is_ok());
    assert!(choose(RELEASE_A1, &["k1", "k2"], &[]).is_ok());
    check(
        "an ended match by hand does not come back",
        by_hand(),
        vec![format!(
            "track k2 {RECORDING_1} {RELEASE_A1} rt-k2 1/2 manual 5"
        )],
    );

    // A queued choice places the files: a file it writes loses the record
    // of a match by hand its row no longer stands for.
    rig.seed_album(&album_facts(
        "l",
        &[("l1", Some(RECORDING_1)), ("l2", Some(RECORDING_2))],
    ));
    rig.run(&format!(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at, row_revision) \
         VALUES ('l', 'musicbrainz', '{GROUP_A}', '{RELEASE_A1}', 'manual', 0, 2); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, decision_source, selected_at) \
         VALUES ('l1', 'musicbrainz', '{RECORDING_1}', 'manual', 0); \
         INSERT INTO library_track_hand_matches (local_track_id, release_mbid, \
         release_track_mbid, matched_at) VALUES ('l1', '{RELEASE_A1}', 'rt-l1', 0); \
         INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, origin, \
         queued_at) VALUES ('l', '{RELEASE_A1}', 'album_pin', 0);"
    ));
    let spot =
        |file: &str, recording: &str, position: u32| droppedneedle_library::identity::Placed {
            local_track_id: file.to_owned(),
            recording_mbid: recording.to_owned(),
            release_track_mbid: format!("rt-{file}"),
            disc: 1,
            position,
        };
    let placed = rig.change(|tx| {
        Ok(droppedneedle_library::identity::remap::place_choice(
            tx,
            &droppedneedle_library::identity::remap::PendingRemap {
                local_album_id: "l".to_owned(),
                release_mbid: RELEASE_A1.to_owned(),
                chosen_by_user_id: None,
                attempts: 0,
                origin: droppedneedle_library::identity::remap::RemapOrigin::AlbumPin,
            },
            &droppedneedle_library::identity::Offer {
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: RELEASE_A1.to_owned(),
                spots: vec![spot("l1", RECORDING_1, 1), spot("l2", RECORDING_2, 2)],
                weighed: vec!["l1".to_owned(), "l2".to_owned()],
                use_anyway: false,
            },
            1.0,
            &droppedneedle_library::wiring::NoopTrackRetargeter,
        )?)
    });
    check(
        "place_choice",
        vec![format!("{placed:?}")]
            .into_iter()
            .chain(rig.identity_tables("l"))
            .collect(),
        vec![
            format!("{:?}", Ok::<_, String>((2usize, 0usize))),
            format!("album {GROUP_A} {RELEASE_A1} manual 2"),
            format!("track l1 {RECORDING_1} {RELEASE_A1} rt-l1 1/1 manual 2"),
            format!("track l2 {RECORDING_2} {RELEASE_A1} rt-l2 1/2 manual 1"),
        ],
    );

    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

const RECORDING_3: &str = "0c3f7a52-6f0b-4a58-9e39-4d5f0f6c1a23";
const RELEASE_A3: &str = "6b2d1c8e-3f4a-4b5c-8d9e-0a1b2c3d4e5f";
const UNFETCHED: &str = "1f2e3d4c-5b6a-4798-8a7b-6c5d4e3f2a1b";
const MERGED_A1: &str = "7e6d5c4b-3a29-4180-9f8e-7d6c5b4a3928";

/// One file's release id tag, media, barcode, catalog number and country.
type FileTags = (
    Option<&'static str>,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    &'static str,
);

/// One shape of a confirmed album held on `held`, identified again with
/// the editions `recall` offers.
struct EditionIdCase {
    name: &'static str,
    held: Release,
    recall: Vec<Release>,
    files: [FileTags; 3],
    source: DecisionSource,
    live_loose: bool,
    expected: &'static str,
}

/// An edition of `GROUP_A` on `media` from `country`, with a barcode and
/// catalog number when given.
fn pressing(
    id: &str,
    media: &str,
    country: &str,
    barcode: Option<&str>,
    catalog: Option<&str>,
) -> Release {
    let mut release = release(GROUP_A, id, &[RECORDING_1, RECORDING_2, RECORDING_3]);
    release.media = vec![droppedneedle_library::matching::ReleaseMedium {
        position: 1,
        format: Some(media.to_owned()),
        title: None,
        track_count: 3,
    }];
    release.country = Some(country.to_owned());
    release.barcode = barcode.map(str::to_owned);
    release.catalog_numbers = catalog.map(str::to_owned).into_iter().collect();
    release
}

/// A confirmed album moves to another edition of its group when no file
/// carries a release ID for the group, the barcode or catalog number most
/// files carry names that edition while the held one states another, and
/// the new one fits as any confirmation must and contradicts no more of
/// the files' media and country. Every other shape keeps its edition.
#[tokio::test]
async fn a_confirmed_album_moves_to_the_edition_its_barcode_names() {
    let vinyl = || {
        pressing(
            RELEASE_A1,
            "12\" Vinyl",
            "GB",
            Some("5012345678900"),
            Some("WS 1768"),
        )
    };
    let cd = || {
        pressing(
            RELEASE_A2,
            "CD",
            "US",
            Some("075992717625"),
            Some("W2 1768"),
        )
    };
    let merged_vinyl = || {
        let mut held = vinyl();
        held.old_ids = vec![MERGED_A1.to_owned()];
        held
    };
    let cd_tags: FileTags = (None, "CD", Some("075992717625"), Some("W2 1768"), "US");
    let plain_cd: FileTags = (None, "CD", None, None, "US");
    let tagged = |id| -> FileTags { (Some(id), "CD", Some("075992717625"), Some("W2 1768"), "US") };
    let base = |name| EditionIdCase {
        name,
        held: vinyl(),
        recall: vec![vinyl(), cd()],
        files: [cd_tags; 3],
        source: DecisionSource::Automatic,
        live_loose: false,
        expected: RELEASE_A1,
    };
    let mut in_group_b = release(
        GROUP_B,
        RELEASE_B1,
        &[RECORDING_2, RECORDING_1, RECORDING_3],
    );
    in_group_b.title = "Another Album".to_owned();
    let mut short_cd = cd();
    short_cd.tracks.truncate(1);
    let cases = vec![
        EditionIdCase {
            expected: RELEASE_A2,
            ..base("untagged files move to the edition their barcode names")
        },
        EditionIdCase {
            files: [tagged(RELEASE_A1); 3],
            ..base("a release-ID tag naming the held edition wins")
        },
        EditionIdCase {
            files: [tagged(RELEASE_A1), cd_tags, cd_tags],
            ..base("so does one on a minority of files")
        },
        EditionIdCase {
            recall: vec![vinyl(), cd(), pressing(RELEASE_A3, "CD", "JP", None, None)],
            files: [tagged(RELEASE_A3), cd_tags, cd_tags],
            ..base("a file naming another edition of the group")
        },
        EditionIdCase {
            files: [tagged(UNFETCHED), cd_tags, cd_tags],
            ..base("a file naming a release recall did not fetch")
        },
        EditionIdCase {
            held: merged_vinyl(),
            recall: vec![merged_vinyl(), cd()],
            files: [tagged(MERGED_A1), cd_tags, cd_tags],
            ..base("a file naming the held edition by a merged id")
        },
        EditionIdCase {
            recall: vec![vinyl(), cd(), in_group_b],
            files: [tagged(RELEASE_B1), cd_tags, cd_tags],
            expected: RELEASE_A2,
            ..base("a file naming a release of another group does not hold it")
        },
        EditionIdCase {
            files: [plain_cd; 3],
            ..base("media and country alone never move it")
        },
        EditionIdCase {
            files: [(
                None,
                "12\" Vinyl",
                Some("075992717625"),
                Some("W2 1768"),
                "GB",
            ); 3],
            ..base("the named edition contradicts more of the files' tags")
        },
        EditionIdCase {
            recall: vec![vinyl(), short_cd],
            ..base("the named edition does not fit the files")
        },
        EditionIdCase {
            held: pressing(RELEASE_A1, "12\" Vinyl", "GB", Some("075992717625"), None),
            recall: vec![
                pressing(RELEASE_A1, "12\" Vinyl", "GB", Some("075992717625"), None),
                cd(),
            ],
            ..base("the held edition carries the barcode too")
        },
        EditionIdCase {
            held: pressing(RELEASE_A1, "12\" Vinyl", "GB", None, None),
            recall: vec![pressing(RELEASE_A1, "12\" Vinyl", "GB", None, None), cd()],
            ..base("the held edition is silent on both")
        },
        EditionIdCase {
            recall: vec![
                vinyl(),
                pressing(RELEASE_A2, "CD", "US", Some("075992717625"), Some("X 9")),
            ],
            ..base("the named edition states another catalog number")
        },
        EditionIdCase {
            files: [cd_tags, plain_cd, plain_cd],
            ..base("a barcode on fewer than half the files")
        },
        EditionIdCase {
            live_loose: true,
            ..base("a live edition that fits too loosely to confirm")
        },
        EditionIdCase {
            source: DecisionSource::Manual,
            ..base("a person's choice")
        },
        EditionIdCase {
            source: DecisionSource::LegacyImport,
            ..base("a choice carried from v2")
        },
    ];
    let mut wrong = Vec::new();
    for case in cases {
        let live_loose = case.live_loose;
        let releases = case
            .recall
            .into_iter()
            .map(|release| if live_loose { live(release) } else { release })
            .collect();
        let rig = rig_with_recall(recall(releases));
        let mut facts = album_facts(
            "album-1",
            &[
                ("t1", Some(RECORDING_1)),
                ("t2", Some(RECORDING_2)),
                ("t3", Some(RECORDING_3)),
            ],
        );
        if live_loose {
            facts.tracks[1].duration_secs = Some(215);
        }
        rig.seed_album(&facts);
        for (track, (release_id, media, barcode, catalog, country)) in
            facts.tracks.iter().zip(case.files)
        {
            rig.db
                .execute(
                    "UPDATE local_tracks SET embedded_release_mbid = ?2 WHERE id = ?1",
                    params![track.local_track_id, release_id],
                )
                .expect("release id tagged");
            rig.db
                .execute(
                    "INSERT INTO local_track_edition_tags (local_track_id, media, barcode, \
                     catalog_number, release_country) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![track.local_track_id, media, barcode, catalog, country],
                )
                .expect("edition tags read");
        }
        rig.store
            .save_album_identity(AlbumIdentity {
                local_album_id: "album-1".to_owned(),
                provider: "musicbrainz".to_owned(),
                release_group_mbid: Some(GROUP_A.to_owned()),
                release_mbid: Some(case.held.id.clone()),
                decision_source: case.source,
                row_revision: 1,
            })
            .unwrap();
        rig.attempt(&rig.service, "job-1", "album-1").await;
        let got = rig
            .store
            .album_identity("album-1")
            .unwrap()
            .and_then(|identity| identity.release_mbid);
        if got.as_deref() != Some(case.expected) {
            wrong.push(format!(
                "{}: expected {}, got {got:?}",
                case.name, case.expected
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Recalls a scripted answer that misses the held edition, and answers
/// the held edition's own recall with a second script.
struct HeldRecall {
    recall: RecallResult,
    held: RecallResult,
}

impl identify::providers::IdentifyProviders for HeldRecall {
    fn recall_candidates(
        &self,
        _facts: &LocalAlbumFacts,
        _named_group: Option<&str>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = identify::providers::RecallOutcome> + Send + '_>,
    > {
        let result = self.recall.clone();
        Box::pin(async move {
            identify::providers::RecallOutcome {
                result,
                scored: Default::default(),
            }
        })
    }

    fn recall_release(
        &self,
        _facts: &LocalAlbumFacts,
        _release_mbid: &str,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = identify::providers::RecallOutcome> + Send + '_>,
    > {
        let result = self.held.clone();
        Box::pin(async move {
            identify::providers::RecallOutcome {
                result,
                scored: Default::default(),
            }
        })
    }
}

/// An album whose held edition MusicBrainz cannot answer for stays on it:
/// the attempt waits as a busy recall does, even when recall offers
/// another edition of the group that fits.
#[tokio::test]
async fn a_held_edition_that_cannot_be_fetched_keeps_the_album() {
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RECORDING_2))],
    ));
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: "album-1".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(GROUP_A.to_owned()),
            release_mbid: Some(RELEASE_A1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    let service = IdentifyService::new(IdentifyDeps {
        preferences: crate::common::library::default_preferences(&rig._dir),
        store: rig.store.clone(),
        providers: Arc::new(HeldRecall {
            recall: recall(vec![release(
                GROUP_A,
                RELEASE_A2,
                &[RECORDING_1, RECORDING_2],
            )]),
            held: RecallResult {
                provider_deferred: true,
                failure_code: Some("musicbrainz_unavailable".to_owned()),
                ..RecallResult::default()
            },
        }),
    });

    let report = rig.attempt(&service, "job-1", "album-1").await;

    let held = rig.store.album_identity("album-1").unwrap();
    assert_eq!(
        held.and_then(|row| row.release_mbid).as_deref(),
        Some(RELEASE_A1)
    );
    assert_eq!(
        report.map(|report| report.outcome),
        Some(IdentificationOutcome::ProviderDeferred)
    );
    let job = rig.store.job("job-1").unwrap().expect("job");
    assert_eq!(job.state, JobState::Deferred);
}

/// A file carrying a recording id MusicBrainz merged, which only the held
/// edition's own recall resolved, does not count against the held edition:
/// recall offered another edition of the group (a stale document still
/// listing the retired id), and the album stays where it is.
#[tokio::test]
async fn a_merged_recording_the_held_edition_resolves_keeps_the_album() {
    const RETIRED: &str = "3c2b1a09-8f7e-4d6c-9b5a-4f3e2d1c0b9a";
    let rig = rig_with_recall(RecallResult::default());
    rig.seed_album(&album_facts(
        "album-1",
        &[("t1", Some(RECORDING_1)), ("t2", Some(RETIRED))],
    ));
    rig.store
        .save_album_identity(AlbumIdentity {
            local_album_id: "album-1".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(GROUP_A.to_owned()),
            release_mbid: Some(RELEASE_A1.to_owned()),
            decision_source: DecisionSource::Automatic,
            row_revision: 1,
        })
        .unwrap();
    let mut held = recall(vec![release(
        GROUP_A,
        RELEASE_A1,
        &[RECORDING_1, RECORDING_2],
    )]);
    held.recording_aliases
        .insert(RETIRED.to_owned(), RECORDING_2.to_owned());
    let service = IdentifyService::new(IdentifyDeps {
        preferences: crate::common::library::default_preferences(&rig._dir),
        store: rig.store.clone(),
        providers: Arc::new(HeldRecall {
            recall: recall(vec![release(GROUP_A, RELEASE_A2, &[RECORDING_1, RETIRED])]),
            held,
        }),
    });

    rig.attempt(&service, "job-1", "album-1").await;

    let kept = rig.store.album_identity("album-1").unwrap();
    assert_eq!(
        kept.and_then(|row| row.release_mbid).as_deref(),
        Some(RELEASE_A1)
    );
}

// ---------------------------------------------------------------------------
// Identification that waited out an outage is tried again by itself.
// ---------------------------------------------------------------------------

const OUTAGE_START: i64 = 1_800_000_000_000;
const CAP_MS: i64 = identify::queue::MAX_BACKOFF_SECONDS as i64 * 1000;

/// The identify loop as the app builds it, over a rig's database, on a
/// clock the test moves.
struct LoopRig {
    rig: Rig,
    library: droppedneedle_library::wiring::LibrarySetup,
    clock: droppedneedle_kernel::test_support::ManualClock,
}

async fn loop_rig() -> LoopRig {
    let dir = ScratchDir::new("lib-identify-outage");
    let path = dir.join("app.db");
    migrated_db(&path);
    let db = droppedneedle_kernel::db::Db::open_for_tests(&path).expect("database opens");
    let clock = droppedneedle_kernel::test_support::ManualClock::at(OUTAGE_START);
    let platform = crate::common::TestPlatform::on(&db, &dir)
        .clock(Arc::new(clock.clone()))
        .build()
        .await;
    let providers = Arc::new(FakeProviders::with_recall(musicbrainz_down()));
    let library = crate::common::library::library_asking(&platform, providers.clone());
    let rig = Rig {
        service: IdentifyService::new(IdentifyDeps {
            preferences: crate::common::library::default_preferences(&dir),
            store: library.identify_store.clone(),
            providers: providers.clone(),
        }),
        store: library.identify_store.clone(),
        db: droppedneedle_kernel::db::open_connection(&path).expect("side connection opens"),
        providers,
        management: library.settings.management.clone(),
        _dir: dir,
    };
    rig.seed_artist(ALBUM_ARTIST);
    LoopRig {
        rig,
        library,
        clock,
    }
}

fn musicbrainz_down() -> RecallResult {
    RecallResult {
        provider_deferred: true,
        failure_code: Some("musicbrainz_unavailable".to_owned()),
        ..RecallResult::default()
    }
}

impl LoopRig {
    async fn tick(&self) -> usize {
        self.library.identification.identify_tick().await
    }

    fn recalled(&self) -> Vec<String> {
        self.rig
            .providers
            .recalled
            .lock()
            .expect("recalled")
            .clone()
    }

    fn job(&self, job_id: &str) -> IdentifyJob {
        self.rig.store.job(job_id).unwrap().expect("job")
    }

    /// An album whose job ran out of deferrals at the start of the outage,
    /// landing in Attention with `code`.
    fn seed_waited_out(&self, album: &str, code: &str) {
        self.seed_waited_out_as(album, code, "automatic");
    }

    fn seed_waited_out_as(&self, album: &str, code: &str, kind: &str) {
        let track = format!("{album}-t1");
        self.rig
            .seed_album(&album_facts(album, &[(track.as_str(), Some(RECORDING_1))]));
        self.seed_job(
            &format!("job-{album}"),
            album,
            kind,
            "attention",
            Some(code),
            OUTAGE_START,
        );
    }

    fn seed_job(
        &self,
        job: &str,
        album: &str,
        kind: &str,
        state: &str,
        code: Option<&str>,
        at: i64,
    ) {
        self.rig
            .db
            .execute(
                "INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state, \
                 attempts, not_before_at, input_revision, idempotency_key, failure_code, \
                 created_at, updated_at) VALUES (?1, ?2, ?3, 20, ?4, 10, ?6, ?1, ?2 || ':' || ?1, \
                 ?5, ?6, ?6)",
                params![job, album, kind, state, code, at],
            )
            .expect("job seeds");
    }
}

/// An album added while MusicBrainz is down runs through its deferrals
/// and waits in Attention. While MusicBrainz stays down it is tried once
/// per step of the ladder's cap; once MusicBrainz answers it is
/// identified with nobody acting.
#[tokio::test]
async fn identification_that_waited_out_an_outage_is_tried_again() {
    use identify::queue::{MAX_DEFERRAL_ATTEMPTS, backoff_secs};

    let lp = loop_rig().await;
    lp.rig
        .seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    lp.rig
        .service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            OUTAGE_START as u64,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    for deferral in 1..=MAX_DEFERRAL_ATTEMPTS {
        assert_eq!(lp.tick().await, 1);
        if deferral < MAX_DEFERRAL_ATTEMPTS {
            lp.clock.advance(backoff_secs(deferral) as i64 * 1000);
        }
    }
    assert_eq!(lp.job("job-1").state, JobState::Attention);
    assert_eq!(lp.recalled().len(), 10);

    lp.clock.advance(CAP_MS - 1000);
    assert_eq!(lp.tick().await, 0, "tried again before the cap");
    lp.clock.advance(1000);
    assert_eq!(lp.tick().await, 1, "tried once at the cap");
    assert_eq!(lp.job("job-1").state, JobState::Attention);

    lp.rig
        .providers
        .set_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    assert_eq!(lp.tick().await, 0, "tried again before the cap");
    lp.clock.advance(CAP_MS);
    assert_eq!(lp.tick().await, 1);
    assert_eq!(lp.job("job-1").state, JobState::Succeeded);
    assert_eq!(
        lp.rig
            .store
            .album_identity("album-1")
            .unwrap()
            .and_then(|row| row.release_mbid)
            .as_deref(),
        Some(RELEASE_A1)
    );
}

/// While MusicBrainz stays down, the albums an outage left in Attention
/// cost one try per step of the ladder's cap however many there are. A
/// real failure is never tried again, and a release MusicBrainz refused
/// waits a day. Once MusicBrainz answers, all of them are tried and found.
#[tokio::test]
async fn retries_after_an_outage_stay_bounded() {
    let lp = loop_rig().await;
    let down = ["album-1", "album-2", "album-3"];
    for album in down {
        lp.seed_waited_out(album, "musicbrainz_unavailable");
    }
    lp.seed_waited_out("album-refused", "releases_unreadable");
    lp.seed_waited_out("album-broken", "matching_failed");
    // A person's own retry on an album whose match they then took off.
    lp.seed_waited_out_as("album-detached", "musicbrainz_unavailable", "manual");
    lp.rig
        .db
        .execute(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('album-detached', 'unmatched', 'DETACHED_BY_PERSON', 0)",
            [],
        )
        .expect("detach seeds");
    // Albums identified since, and one with a job already waiting.
    lp.seed_waited_out("album-done", "musicbrainz_unavailable");
    lp.seed_job(
        "job-done-later",
        "album-done",
        "automatic",
        "succeeded",
        None,
        OUTAGE_START + 1,
    );
    lp.seed_waited_out("album-live", "musicbrainz_unavailable");
    lp.seed_job(
        "job-live",
        "album-live",
        "automatic",
        "deferred",
        None,
        OUTAGE_START + 30 * 86_400_000,
    );

    let step = 600_000;
    let mut last_try: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut seen = 0;
    let mut now = OUTAGE_START;
    while now + step < OUTAGE_START + 86_400_000 {
        lp.clock.advance(step);
        now += step;
        lp.tick().await;
        let recalled = lp.recalled();
        for album in &recalled[seen..] {
            assert!(
                down.contains(&album.as_str()),
                "{album} tried within the day"
            );
            if let Some(before) = last_try.insert(album.clone(), now) {
                assert!(now - before >= CAP_MS, "{album} tried twice inside the cap");
            }
        }
        seen = recalled.len();
    }
    // One try every 13 steps (the cap, 7,680 s, rounded up to the step).
    assert_eq!(seen, 11, "tries in a day of outage");

    lp.rig
        .providers
        .set_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    lp.clock.advance(CAP_MS + step);
    assert_eq!(lp.tick().await, 4);
    for album in ["album-1", "album-2", "album-3", "album-refused"] {
        assert_eq!(lp.job(&format!("job-{album}")).state, JobState::Succeeded);
    }
    let broken = lp.job("job-album-broken");
    assert_eq!(broken.state, JobState::Attention);
    assert_eq!(broken.failure_code.as_deref(), Some("matching_failed"));
    for left in ["album-broken", "album-detached", "album-done", "album-live"] {
        assert!(
            !lp.recalled().iter().any(|album| album == left),
            "{left} was tried"
        );
    }
    assert_eq!(lp.job("job-album-detached").state, JobState::Attention);
}

/// An album identification found nothing for is looked at again by itself
/// a day after its last look, as backlog work, and matches once
/// MusicBrainz knows its release. An album whose match a person took off
/// is never looked at again.
#[tokio::test]
async fn an_unmatched_album_is_looked_at_again_by_itself() {
    use droppedneedle_kernel::clock::Clock as _;
    use identify::relook::look_again;

    const DAY_MS: i64 = 86_400_000;
    let lp = loop_rig().await;
    lp.rig.providers.set_recall(recall(Vec::new()));
    lp.rig
        .seed_album(&album_facts("album-1", &[("t1", Some(RECORDING_1))]));
    lp.rig
        .seed_album(&album_facts("album-declined", &[("d1", Some(RECORDING_1))]));
    lp.rig
        .db
        .execute(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('album-declined', 'unmatched', 'DETACHED_BY_PERSON', 0)",
            [],
        )
        .expect("declined");
    lp.rig
        .service
        .enqueue_album(
            "job-1",
            "album-1",
            IdentifyKind::Automatic,
            "rev-1",
            None,
            OUTAGE_START as u64,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    assert_eq!(lp.tick().await, 1);
    assert_eq!(lp.job("job-1").state, JobState::Succeeded);
    assert!(
        lp.rig.store.match_flag("album-1").unwrap().is_some(),
        "nothing was found"
    );
    let look = || look_again(&lp.library.db, lp.clock.now_ms()).expect("look again");

    lp.clock.advance(DAY_MS - 60_000);
    assert_eq!(look(), 0, "looked at again within a day");
    lp.clock.advance(120_000);
    assert_eq!(look(), 1, "due a day after its last look");
    let queued: (String, i64) = lp
        .rig
        .db
        .query_row(
            "SELECT kind, priority FROM library_identify_jobs \
             WHERE local_album_id = 'album-1' AND state = 'queued'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("queued as backlog");
    assert_eq!(
        queued,
        ("historical".to_owned(), PRIORITY_HISTORICAL_BACKLOG as i64)
    );

    lp.rig
        .providers
        .set_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    assert_eq!(lp.tick().await, 1);
    let matched = lp
        .rig
        .store
        .album_identity("album-1")
        .unwrap()
        .expect("matched");
    assert_eq!(matched.release_mbid.as_deref(), Some(RELEASE_A1));
    assert!(lp.rig.store.match_flag("album-1").unwrap().is_none());

    lp.clock.advance(400 * DAY_MS);
    assert_eq!(
        look(),
        0,
        "a matched album and a declined one stay as they are"
    );

    // Twenty-one albums found nothing long ago: a pass takes twenty, and
    // another pass the same day (a restart) takes none.
    for index in 0..21 {
        let (album, track) = (format!("old-{index}"), format!("old-{index}-t1"));
        lp.rig
            .seed_album(&album_facts(&album, &[(track.as_str(), Some(RECORDING_1))]));
        lp.rig
            .db
            .execute(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 updated_at) VALUES (?1, 'unmatched', 'NO_CANDIDATES', 0)",
                params![album],
            )
            .expect("unmatched");
    }
    assert_eq!(look(), 20, "at most twenty a day");
    lp.clock.advance(3_600_000);
    assert_eq!(look(), 0, "a second pass the same day offers nothing more");
}

#[tokio::test]
async fn cached_musicbrainz_reuses_provider_cache_across_methods() {
    use droppedneedle_kernel::runtime_config::{
        ConfigStore, Crypto,
        sections::{MbSourceMode, MusicBrainzSettings},
    };
    use droppedneedle_library::identify::sources::{
        AlbumQuery, ArtistAnswer, CachedMusicBrainz, ReleaseAnswer, ReleaseSource,
    };
    use droppedneedle_providers::musicbrainz::LiveSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{Providers, RequestPriority};

    const MB: &str = "https://musicbrainz.org/ws/2";
    const ARTIST: &str = "11111111-1111-4111-8111-111111111111";
    const RG: &str = "22222222-2222-4222-8222-222222222222";
    const REL: &str = "33333333-3333-4333-8333-333333333333";
    const REC: &str = "44444444-4444-4444-8444-444444444444";

    let dir = ScratchDir::new("cached-mb-identify");
    let crypto = Crypto::from_key_bytes(&[5; 32]).expect("crypto");
    let store = ConfigStore::scratch(&dir.join("cfg"), crypto).expect("config store");
    store
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("mb settings save");

    let wire = Arc::new(ScriptedWire::new());
    let json = [("content-type", "application/json")];
    wire.answer(
        &format!("{MB}/artist/{ARTIST}"),
        200,
        &json,
        format!(r#"{{"id":"{ARTIST}","name":"Radiohead","disambiguation":"UK rock band"}}"#),
    );
    wire.answer(
        &format!("{MB}/release-group/{RG}"),
        200,
        &json,
        format!(r#"{{"id":"{RG}","title":"OK Computer"}}"#),
    );
    wire.answer(
        &format!("{MB}/release"),
        200,
        &json,
        format!(
            r#"{{"count":1,"offset":0,"releases":[{{"id":"{REL}","score":100,"title":"OK Computer","release-group":{{"id":"{RG}"}},"media":[{{"track-count":1}}]}}]}}"#
        ),
    );
    wire.answer(
        &format!("{MB}/release/{REL}"),
        200,
        &json,
        format!(
            r#"{{"id":"{REL}","title":"OK Computer","date":"1997-06-16","artist-credit":[{{"name":"Radiohead","joinphrase":"","artist":{{"id":"{ARTIST}","name":"Radiohead"}}}}],"release-group":{{"id":"{RG}","title":"OK Computer","primary-type":"Album","secondary-types":[]}},"media":[{{"position":1,"track-count":1,"tracks":[{{"id":"55555555-5555-4555-8555-555555555555","position":1,"title":"Airbag","recording":{{"id":"{REC}","title":"Airbag"}}}}]}}]}}"#
        ),
    );

    let providers = Providers::unpaced(wire.clone());
    let source = LiveSource::new(store.live(), MB, MB);
    let mb = CachedMusicBrainz::new(
        &providers.musicbrainz,
        source,
        providers.cache.clone(),
        RequestPriority::BackgroundSync,
    );

    let a1 = mb.canonical_artist(ARTIST).await.unwrap();
    let a2 = mb.canonical_artist(ARTIST).await.unwrap();
    assert_eq!(a1, a2);
    assert_eq!(
        a1,
        ArtistAnswer::Current {
            disambiguation: Some("UK rock band".to_owned())
        }
    );

    let g1 = mb.canonical_release_group(RG).await.unwrap();
    let g2 = mb.canonical_release_group(RG).await.unwrap();
    assert_eq!(g1.as_deref(), Some(RG));
    assert_eq!(g1, g2);

    let e1 = mb.named_group_editions(RG).await.unwrap().unwrap();
    let e2 = mb.named_group_editions(RG).await.unwrap().unwrap();
    assert_eq!(e1.len(), 1);
    assert_eq!(e1, e2);

    // release and release_answer share one cached entry!
    let r1 = mb.release(REL).await.unwrap().unwrap();
    let r2 = mb.release_answer(REL).await.unwrap();
    assert_eq!(r2, ReleaseAnswer::Found(Box::new(r1)));

    let q = AlbumQuery {
        title: "OK Computer",
        artist: "Radiohead",
        track_count: 1,
        various: false,
        words: false,
    };
    let s1 = mb.search_album(q).await.unwrap();
    let s2 = mb.search_album(q).await.unwrap();
    assert_eq!(s1.len(), 1);
    assert_eq!(s1, s2);

    // 1 artist + 1 rg + 1 named_group_editions + 1 release + 1 search_album = 5 wire calls total
    assert_eq!(
        wire.sent().len(),
        5,
        "every repeated identify lookup must hit ProviderCacheStore: {:?}",
        wire.sent()
            .iter()
            .map(|s| s.url.as_str())
            .collect::<Vec<_>>()
    );

    // A 200 that does not decode (e.g. headerless HTML) is Unanswered, not
    // Refused, and is never kept in ProviderCacheStore: a following valid
    // JSON reply succeeds.
    const REL_DECODE: &str = "66666666-6666-4666-8666-666666666666";
    const ART_DECODE: &str = "77777777-7777-4777-8777-777777777777";
    wire.answer(&format!("{MB}/release/{REL_DECODE}"), 200, &[], "not json");
    wire.answer(
        &format!("{MB}/release/{REL_DECODE}"),
        200,
        &json,
        format!(
            r#"{{"id":"{REL_DECODE}","title":"Kid A","date":"2000-10-02","artist-credit":[{{"name":"Radiohead","joinphrase":"","artist":{{"id":"{ART_DECODE}","name":"Radiohead"}}}}],"release-group":{{"id":"{RG}","title":"Kid A","primary-type":"Album","secondary-types":[]}},"media":[{{"position":1,"track-count":1,"tracks":[{{"id":"55555555-5555-4555-8555-555555555556","position":1,"title":"Everything","recording":{{"id":"{REC}","title":"Everything"}}}}]}}]}}"#
        ),
    );
    wire.answer(&format!("{MB}/artist/{ART_DECODE}"), 200, &[], "not json");
    wire.answer(
        &format!("{MB}/artist/{ART_DECODE}"),
        200,
        &json,
        format!(r#"{{"id":"{ART_DECODE}","name":"Radiohead"}}"#),
    );
    assert!(
        mb.release_answer(REL_DECODE).await.is_err(),
        "undecodable 200 release must be Unanswered, not Refused"
    );
    assert!(
        mb.canonical_artist(ART_DECODE).await.is_err(),
        "undecodable 200 artist must be Unanswered, not Refused"
    );
    assert!(
        matches!(
            mb.release_answer(REL_DECODE).await,
            Ok(ReleaseAnswer::Found(_))
        ),
        "undecodable 200 release was not cached"
    );
    assert!(
        matches!(
            mb.canonical_artist(ART_DECODE).await,
            Ok(ArtistAnswer::Current { .. })
        ),
        "undecodable 200 artist was not cached"
    );

    // A 200 HTML web page is also Unanswered (with 30 s retry-after) and not
    // kept in ProviderCacheStore. Use a fresh un-rested Providers over the
    // same cache for the follow-up so the test does not wait 30 s.
    const REL_PAGE: &str = "88888888-8888-4888-8888-888888888888";
    const PAGE: &[(&str, &str)] = &[("content-type", "text/html; charset=utf-8")];
    wire.answer(
        &format!("{MB}/release/{REL_PAGE}"),
        200,
        PAGE,
        "<title>Verifying your browser</title>",
    );
    wire.answer(
        &format!("{MB}/release/{REL_PAGE}"),
        200,
        &json,
        format!(
            r#"{{"id":"{REL_PAGE}","title":"Amnesiac","date":"2001-06-04","artist-credit":[{{"name":"Radiohead","joinphrase":"","artist":{{"id":"{ARTIST}","name":"Radiohead"}}}}],"release-group":{{"id":"{RG}","title":"Amnesiac","primary-type":"Album","secondary-types":[]}},"media":[{{"position":1,"track-count":1,"tracks":[{{"id":"55555555-5555-4555-8555-555555555557","position":1,"title":"Packt","recording":{{"id":"{REC}","title":"Packt"}}}}]}}]}}"#
        ),
    );
    let page_providers = Providers::unpaced(wire.clone());
    let page_mb = CachedMusicBrainz::new(
        &page_providers.musicbrainz,
        LiveSource::new(store.live(), MB, MB),
        providers.cache.clone(),
        RequestPriority::BackgroundSync,
    );
    let page_err = page_mb
        .release_answer(REL_PAGE)
        .await
        .expect_err("200 HTML page must be Unanswered");
    assert_eq!(page_err.retry_after_secs, Some(30.0));
    assert!(
        matches!(
            mb.release_answer(REL_PAGE).await,
            Ok(ReleaseAnswer::Found(_))
        ),
        "200 HTML page was not cached"
    );

    // A genuine JSON 400 refusal and a valid JSON answer with a wrong-typed
    // field both stay Refused and ARE kept in ProviderCacheStore (a second
    // call does not hit the wire).
    const REL_BAD: &str = "99999999-9999-4999-8999-999999999999";
    const ART_BAD: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const REL_SHAPE: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const ART_SHAPE: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    wire.answer(
        &format!("{MB}/release/{REL_BAD}"),
        400,
        &json,
        r#"{"error":"Invalid mbid."}"#,
    );
    wire.answer(
        &format!("{MB}/artist/{ART_BAD}"),
        400,
        &json,
        r#"{"error":"Invalid mbid."}"#,
    );
    wire.answer(
        &format!("{MB}/release/{REL_SHAPE}"),
        200,
        &json,
        format!(r#"{{"id":"{REL_SHAPE}","media":"not-a-list"}}"#),
    );
    wire.answer(
        &format!("{MB}/artist/{ART_SHAPE}"),
        200,
        &json,
        r#"{"id":123,"name":"Wrong"}"#,
    );
    assert!(
        matches!(
            mb.release_answer(REL_BAD).await,
            Ok(ReleaseAnswer::Refused(_))
        ),
        "JSON 400 release is Refused"
    );
    assert!(
        matches!(
            mb.canonical_artist(ART_BAD).await,
            Ok(ArtistAnswer::Refused(_))
        ),
        "JSON 400 artist is Refused"
    );
    assert!(
        matches!(
            mb.release_answer(REL_SHAPE).await,
            Ok(ReleaseAnswer::Refused(_))
        ),
        "wrong-typed 200 release is Refused"
    );
    assert!(
        matches!(
            mb.canonical_artist(ART_SHAPE).await,
            Ok(ArtistAnswer::Refused(_))
        ),
        "wrong-typed 200 artist is Refused"
    );
    let sent_after_refusal = wire.sent().len();
    assert!(
        matches!(
            mb.release_answer(REL_BAD).await,
            Ok(ReleaseAnswer::Refused(_))
        ),
        "kept JSON 400 release stays Refused"
    );
    assert!(
        matches!(
            mb.canonical_artist(ART_BAD).await,
            Ok(ArtistAnswer::Refused(_))
        ),
        "kept JSON 400 artist stays Refused"
    );
    assert!(
        matches!(
            mb.release_answer(REL_SHAPE).await,
            Ok(ReleaseAnswer::Refused(_))
        ),
        "kept wrong-typed release stays Refused"
    );
    assert!(
        matches!(
            mb.canonical_artist(ART_SHAPE).await,
            Ok(ArtistAnswer::Refused(_))
        ),
        "kept wrong-typed artist stays Refused"
    );
    assert_eq!(
        wire.sent().len(),
        sent_after_refusal,
        "genuine JSON 400 and wrong-typed refusals are kept in ProviderCacheStore"
    );

    // named_group_editions and canonical_release_group propagate Decode,
    // Forbidden, and Unauthorized as errors (never setting the group aside
    // as cached None).
    const RG_ERR: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    for (label, status, body) in [
        ("decode", 200, "not json"),
        ("forbidden", 403, r#"{"error":"forbidden"}"#),
        ("unauthorized", 401, r#"{"error":"unauthorized"}"#),
    ] {
        let err_wire = Arc::new(ScriptedWire::new());
        err_wire.answer(&format!("{MB}/release"), status, &[], body);
        err_wire.answer(&format!("{MB}/release-group/{RG_ERR}"), status, &[], body);
        let err_providers = Providers::unpaced(err_wire);
        let err_mb = CachedMusicBrainz::new(
            &err_providers.musicbrainz,
            LiveSource::new(store.live(), MB, MB),
            providers.cache.clone(),
            RequestPriority::BackgroundSync,
        );
        assert!(
            err_mb.named_group_editions(RG_ERR).await.is_err(),
            "named_group_editions must error on {label}"
        );
        assert!(
            err_mb.canonical_release_group(RG_ERR).await.is_err(),
            "canonical_release_group must error on {label}"
        );
    }
}

/// Direct automatic identity writers, automatic queues, outage probes, and
/// track-ID backfill must never resurrect `DETACHED_BY_PERSON` or
/// `AUTOMATIC_EDITION_UNDONE`.
#[tokio::test]
async fn automatic_writers_and_queue_never_resurrect_declined_albums() {
    use droppedneedle_library::edition::choice;
    use droppedneedle_library::identify::models::{AlbumIdentity, AutomaticSeal};
    use droppedneedle_library::identify::queue::{offer_again, offer_album};
    use droppedneedle_library::identity::DecisionSource;
    use droppedneedle_library::management::automatic;
    use droppedneedle_library::repairs::store::track_id_backfill_albums;

    let rig = rig_with_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    for (suffix, reason) in [
        ("det", "DETACHED_BY_PERSON"),
        ("undo", "AUTOMATIC_EDITION_UNDONE"),
    ] {
        let album = format!("declined-{suffix}");
        let track = format!("t-{suffix}");
        rig.seed_album(&album_facts(&album, &[(&track, Some(RECORDING_1))]));
        let candidates_json = serde_json::json!([{
            "candidate_key": format!("{GROUP_A}:{RELEASE_A1}"),
            "release_group_mbid": GROUP_A,
            "release_mbid": RELEASE_A1,
            "album_title": "Test",
            "album_artist_name": "Artist",
            "track_evidence": [{
                "local_track_id": track,
                "classification": "contradictory",
                "evidence_kinds": ["release_track_mbid_conflict"]
            }],
            "score": 0.0,
            "reason_code": "CONFLICTING_TRACK_EVIDENCE",
            "distance": 1.0,
            "penalties": []
        }])
        .to_string();
        rig.db
            .execute(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES (?1, 'unmatched', ?2, ?3, 7)",
                params![&album, reason, &candidates_json],
            )
            .expect("seed decline");

        // 1. accept_automatic must refuse and preserve decline flag.
        let candidate = offering(RELEASE_A1, &[&track], &[]);
        let accepted = rig
            .change(|tx| {
                choice::accept_automatic(tx, &album, &candidate, "RECHECK", None, None, 10.0)
            })
            .expect("accept_automatic returns Ok");
        assert_eq!(
            accepted, None,
            "{suffix}: accept_automatic must not resurrect declined album"
        );

        // 2. Public SqliteIdentifyStore::seal_automatic must refuse.
        let sealed = rig
            .store
            .seal_automatic(&AutomaticSeal {
                local_album_id: album.clone(),
                release_group_mbid: GROUP_A.to_owned(),
                release_mbid: Some(RELEASE_A1.to_owned()),
                tracks: Vec::new(),
                flag: None,
            })
            .expect("seal_automatic returns Ok");
        assert!(
            !sealed,
            "{suffix}: SqliteIdentifyStore::seal_automatic must not resurrect declined album"
        );

        // 3. save_album_identity with revisable source must write nothing.
        for source in [DecisionSource::Automatic, DecisionSource::Embedded] {
            rig.store
                .save_album_identity(AlbumIdentity {
                    local_album_id: album.clone(),
                    provider: "musicbrainz".to_owned(),
                    release_group_mbid: Some(GROUP_A.to_owned()),
                    release_mbid: Some(RELEASE_A1.to_owned()),
                    decision_source: source,
                    row_revision: 1,
                })
                .expect("save_album_identity ok");
            assert!(
                rig.store.album_identity(&album).unwrap().is_none(),
                "{suffix} ({source:?}): revisable save_album must not write over decline"
            );
        }

        // 4. offer_album, offer_again, and management::automatic::queue must skip declined albums.
        let offered = rig
            .change(|tx| Ok(offer_album(tx, &album, 10_000)?))
            .expect("offer_album ok");
        assert!(!offered, "{suffix}: offer_album must skip declined album");
        let offered_again = rig
            .change(|tx| Ok(offer_again(tx, &album, 10_000)?))
            .expect("offer_again ok");
        assert!(
            !offered_again,
            "{suffix}: offer_again must skip declined album"
        );
        rig.change(|tx| {
            automatic::queue(tx, &album, 10.0)?;
            Ok(())
        })
        .expect("management::automatic::queue ok");
        let mgmt_rows: i64 = rig
            .db
            .query_row(
                "SELECT COUNT(*) FROM library_management_automatic_queue WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("mgmt queue count");
        assert_eq!(
            mgmt_rows, 0,
            "{suffix}: management::automatic::queue must skip declined album"
        );

        // 5. track_id_backfill_albums must exclude both decline reasons.
        let backfill = track_id_backfill_albums(&rig.db).expect("backfill query");
        assert!(
            !backfill.contains(&album),
            "{suffix}: track_id_backfill_albums must exclude declined album: {backfill:?}"
        );

        // Flag stayed completely untouched.
        assert_eq!(
            rig.identity_tables(&album),
            vec![format!("flag unmatched {reason}")],
            "{suffix}: decline flag intact"
        );
    }

    // 6. Outage probe must skip an automatic attention job on a declined album.
    let lp = loop_rig().await;
    lp.seed_waited_out("album-auto-undo", "musicbrainz_unavailable");
    lp.rig
        .db
        .execute(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('album-auto-undo', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', 0)",
            [],
        )
        .expect("seed undo");
    lp.rig
        .providers
        .set_recall(recall(vec![release(GROUP_A, RELEASE_A1, &[RECORDING_1])]));
    lp.clock.advance(CAP_MS + 600_000);
    assert_eq!(
        lp.tick().await,
        0,
        "outage probe must not requeue automatic job on declined album"
    );
    assert_eq!(lp.job("job-album-auto-undo").state, JobState::Attention);
}

/// Manual membership merges (`Corrections::apply_membership`) respect decline
/// precedence and never create corrupt hybrid rows (`automatic` + decline).
#[tokio::test]
async fn manual_membership_merge_preserves_decline_without_hybrid_rows() {
    use droppedneedle_library::corrections::Corrections;
    use droppedneedle_library::corrections::models::{
        ApplyMeta, MembershipKind, MembershipRequest,
    };

    let rig = rig_with_recall(RecallResult::default());
    let corrections = Corrections::new(
        droppedneedle_kernel::db::Db::open_for_tests(&rig.path()).expect("db opens"),
        droppedneedle_library::settings::LibrarySettings::new(
            &crate::common::config_store(&rig._dir.join("settings")),
            None,
        ),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let merge_tracks = |track_ids: &[&str], target: &str| {
        let request = MembershipRequest {
            kind: MembershipKind::Merge,
            album_id: None,
            track_ids: track_ids.iter().map(|id| (*id).to_owned()).collect(),
            expected_album_revisions: Default::default(),
            target_album_id: Some(target.to_owned()),
            title: None,
            album_artist_name: None,
            identity_choice: Default::default(),
        };
        let preview = corrections
            .preview_membership(&request, "admin")
            .expect("preview");
        corrections
            .apply_membership(
                &request,
                &ApplyMeta {
                    preview_token: preview.token,
                    idempotency_key: None,
                    actor: "admin".to_owned(),
                },
            )
            .expect("merge");
    };
    let merge = |track_id: &str, target: &str| merge_tracks(&[track_id], target);

    // Case 1: retired=Revisable merged into dest=Declined(DET) -> keeps DET, drops automatic.
    rig.seed_album(&album_facts("src-1", &[("t-src-1", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("dst-1", &[("t-dst-1", Some(RECORDING_2))]));
    rig.run(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('src-1', 'musicbrainz', 'rg-1', 'rel-1', 'automatic', 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         ('t-src-1', 'musicbrainz', 'rec-1', 'rel-1', 'rt-1', 'automatic', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('dst-1', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1);",
    );
    merge("t-src-1", "dst-1");
    assert_eq!(
        rig.identity_tables("dst-1"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()],
        "dest must keep DETACHED_BY_PERSON with no hybrid automatic album or track row"
    );

    // Case 2: retired=Declined(DET) merged into dest=Revisable -> decline wins, drops automatic.
    rig.seed_album(&album_facts("src-2", &[("t-src-2", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("dst-2", &[("t-dst-2", Some(RECORDING_2))]));
    rig.run(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('src-2', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('dst-2', 'musicbrainz', 'rg-2', 'rel-2', 'automatic', 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         ('t-dst-2', 'musicbrainz', 'rec-2', 'rel-2', 'rt-2', 'automatic', 1);",
    );
    merge("t-src-2", "dst-2");
    assert_eq!(
        rig.identity_tables("dst-2"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()],
        "incoming decline must win over dest revisable match"
    );

    // Case 3: retired=Persons merged into dest=Declined(UNDO) -> pin wins & clears decline.
    rig.seed_album(&album_facts("src-3", &[("t-src-3", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("dst-3", &[("t-dst-3", Some(RECORDING_2))]));
    rig.run(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('src-3', 'musicbrainz', 'rg-3', 'rel-3', 'manual', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES \
         ('dst-3', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 1); \
         INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) VALUES \
         ('rev-dst-3', 'dst-3', 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1);",
    );
    merge("t-src-3", "dst-3");
    assert!(
        rig.identity_tables("dst-3")
            .iter()
            .all(|line| !line.starts_with("flag ")),
        "manual pin must clear prior decline flag: {:?}",
        rig.identity_tables("dst-3")
    );
    assert!(
        rig.identity_tables("dst-3")
            .iter()
            .any(|line| line.starts_with("album rg-3 rel-3 manual")),
        "manual pin must move onto dest: {:?}",
        rig.identity_tables("dst-3")
    );
    let rev_state: String = rig
        .db
        .query_row(
            "SELECT state FROM library_identify_reviews WHERE id = 'rev-dst-3'",
            [],
            |row| row.get(0),
        )
        .expect("review state");
    assert_eq!(
        rev_state, "dismissed",
        "manual pin ending AUTOMATIC_EDITION_UNDONE must dismiss stale review"
    );

    let non_review_rows = |album: &str| {
        rig.identity_tables(album)
            .into_iter()
            .filter(|row| !row.starts_with("review "))
            .collect::<Vec<_>>()
    };

    // Case 4: retired=active custom edition (manual pin, DropAll) merged into
    // dest=Declined(DET) -> dest keeps DETACHED_BY_PERSON with zero automatic
    // jobs queued while opening a manual EDITION_CUSTOM_CLEARED conflict review.
    rig.seed_album(&album_facts("src-4", &[("t-src-4", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("dst-4", &[("t-dst-4", Some(RECORDING_2))]));
    rig.run(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
         VALUES ('admin', 'Admin', 'admin', 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('src-4', 'musicbrainz', 'rg-4', NULL, 'manual', 1); \
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version, \
         release_group_mbid, album_title, album_artist_name, source_album_revision, \
         input_revision, content_hash, sealed_by_user_id, sealed_at) VALUES \
         ('man-4', 'src-4', 1, 'rg-4', 'Custom', 'Artist', 1, 'in-4', 'hash-4', 'admin', 1); \
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) \
         VALUES ('src-4', 'man-4', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('dst-4', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1);",
    );
    merge("t-src-4", "dst-4");
    assert_eq!(
        non_review_rows("dst-4"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()],
        "custom-edition DropAll must preserve dest DETACHED_BY_PERSON with no hybrid row"
    );
    let jobs_dst4: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = 'dst-4'",
            [],
            |row| row.get(0),
        )
        .expect("jobs count");
    assert_eq!(
        jobs_dst4, 0,
        "custom-edition DropAll on declined dest must not queue identification"
    );
    let review_dst4: String = rig
        .db
        .query_row(
            "SELECT reason_code FROM library_identify_reviews \
             WHERE local_album_id = 'dst-4' AND state = 'pending'",
            [],
            |row| row.get(0),
        )
        .expect("conflict review opened");
    assert_eq!(review_dst4, "EDITION_CLEARED_CUSTOM");

    // Case 5a: two competing manual pins merged into dest=Declined(DET) ->
    // DropAll preserves dest's DETACHED_BY_PERSON, queues 0 identify jobs, and
    // opens an EDITION_AMBIGUOUS conflict review with both pins.
    rig.seed_album(&album_facts("src-5a", &[("t-src-5a", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("src-5b", &[("t-src-5b", Some(RECORDING_2))]));
    rig.seed_album(&album_facts("dst-5", &[("t-dst-5", Some(RECORDING_1))]));
    rig.run(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('src-5a', 'musicbrainz', 'rg-5a', 'rel-5a', 'manual', 1), \
         ('src-5b', 'musicbrainz', 'rg-5b', 'rel-5b', 'manual', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES ('dst-5', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1);",
    );
    merge_tracks(&["t-src-5a", "t-src-5b"], "dst-5");
    assert_eq!(
        non_review_rows("dst-5"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()],
        "competing-pins DropAll must preserve dest DETACHED_BY_PERSON"
    );
    let jobs_dst5: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = 'dst-5'",
            [],
            |row| row.get(0),
        )
        .expect("jobs count");
    assert_eq!(
        jobs_dst5, 0,
        "competing-pins DropAll on declined dest must not queue identification"
    );
    let (rev_code_5, rev_cands_5): (String, String) = rig
        .db
        .query_row(
            "SELECT reason_code, candidates_json FROM library_identify_reviews \
             WHERE local_album_id = 'dst-5' AND state = 'pending'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("ambiguous conflict review opened");
    assert_eq!(rev_code_5, "EDITION_CLEARED_AMBIGUOUS");
    assert!(
        rev_cands_5.contains("rel-5a") && rev_cands_5.contains("rel-5b"),
        "conflict review keeps both dropped pins: {rev_cands_5}"
    );

    // Case 5b: dest=Pin(A), retired=[Pin(B), Declined(DET)] -> DropAll drops
    // dest's pin and carries retired decline onto dest with zero hybrid rows.
    rig.seed_album(&album_facts("src-5c", &[("t-src-5c", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("src-5d", &[("t-src-5d", Some(RECORDING_2))]));
    rig.seed_album(&album_facts("dst-5b", &[("t-dst-5b", Some(RECORDING_1))]));
    rig.run(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('dst-5b', 'musicbrainz', 'rg-5e', 'rel-5e', 'manual', 1), \
         ('src-5d', 'musicbrainz', 'rg-5d', 'rel-5d', 'manual', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES \
         ('src-5c', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1);",
    );
    merge_tracks(&["t-src-5c", "t-src-5d"], "dst-5b");
    assert_eq!(
        non_review_rows("dst-5b"),
        vec!["flag unmatched DETACHED_BY_PERSON".to_owned()],
        "competing-pins DropAll with retired decline must drop dest pin and carry decline"
    );
    let jobs_dst5b: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = 'dst-5b'",
            [],
            |row| row.get(0),
        )
        .expect("jobs count");
    assert_eq!(
        jobs_dst5b, 0,
        "competing-pins DropAll with retired decline must not queue identification"
    );
    let (rev_code_5b, rev_cands_5b): (String, String) = rig
        .db
        .query_row(
            "SELECT reason_code, candidates_json FROM library_identify_reviews \
             WHERE local_album_id = 'dst-5b' AND state = 'pending'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("ambiguous conflict review opened for dst-5b");
    assert_eq!(rev_code_5b, "EDITION_CLEARED_CONFLICT");
    assert!(
        rev_cands_5b.contains("rel-5e") && rev_cands_5b.contains("rel-5d"),
        "conflict review keeps both dropped pins: {rev_cands_5b}"
    );

    // Case 6: pre-existing hybrid on dest (automatic row + AUTOMATIC_EDITION_UNDONE +
    // pending review) with winning incoming manual pin -> move_edition dismisses the
    // stale review without a premature drop_edition wiping the decline first.
    rig.seed_album(&album_facts("src-6", &[("t-src-6", Some(RECORDING_1))]));
    rig.seed_album(&album_facts("dst-6", &[("t-dst-6", Some(RECORDING_2))]));
    rig.run(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('src-6', 'musicbrainz', 'rg-6', 'rel-6', 'manual', 1), \
         ('dst-6', 'musicbrainz', 'rg-old', 'rel-old', 'automatic', 1); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES \
         ('dst-6', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 1); \
         INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) VALUES \
         ('rev-dst-6', 'dst-6', 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1);",
    );
    merge("t-src-6", "dst-6");
    let rev_state_6: String = rig
        .db
        .query_row(
            "SELECT state FROM library_identify_reviews WHERE id = 'rev-dst-6'",
            [],
            |row| row.get(0),
        )
        .expect("review state");
    assert_eq!(
        rev_state_6, "dismissed",
        "winning manual pin over hybrid declined dest must still dismiss stale review"
    );
}

/// An album with zero indexed tracks (or a retired album) returns `None` from
/// `album_facts` and lands terminal `Failed` / `ALBUM_GONE` with zero provider
/// calls, excluded from Activity failure banners; if indexed files return
/// later, `offer_album` enqueues a fresh job.
#[tokio::test]
async fn zero_track_album_skips_mb_recall() {
    use droppedneedle_library::identify::queue::offer_album;

    let rig = rig_with_recall(RecallResult::default());
    // Seed an album whose only track is missing (0 indexed tracks).
    rig.seed_album(&album_facts("album-empty", &[("t-miss", None)]));
    rig.run("UPDATE local_tracks SET availability = 'missing' WHERE id = 't-miss'");

    assert!(
        rig.store.album_facts("album-empty").unwrap().is_none(),
        "0-track album must return None from album_facts"
    );

    rig.service
        .enqueue_album(
            "job-empty",
            "album-empty",
            IdentifyKind::Automatic,
            "rev-empty",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .unwrap();
    rig.store.claim(0, 60_000).unwrap();
    let report = rig
        .service
        .run_claimed_job("job-empty", 1_000)
        .await
        .unwrap()
        .expect("attempt report");
    assert_eq!(report.outcome, IdentificationOutcome::Failed);
    assert_eq!(report.reason_code, "ALBUM_GONE");
    assert!(
        rig.providers.recalled.lock().unwrap().is_empty(),
        "0-track album must make zero MusicBrainz recall calls"
    );

    let (state, failure_code): (String, Option<String>) = rig
        .db
        .query_row(
            "SELECT state, failure_code FROM library_identify_jobs WHERE id = 'job-empty'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("job row");
    assert_eq!(state, "failed");
    assert_eq!(failure_code.as_deref(), Some("ALBUM_GONE"));

    // Activity failures exclude ALBUM_GONE.
    let active_failures: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs \
             WHERE state = 'failed' AND COALESCE(failure_code, '') <> 'ALBUM_GONE'",
            [],
            |row| row.get(0),
        )
        .expect("activity failures");
    assert_eq!(active_failures, 0);

    // When an indexed file returns on disk, album_facts succeeds again and
    // offer_album enqueues a fresh identification job.
    rig.run("UPDATE local_tracks SET availability = 'indexed' WHERE id = 't-miss'");
    assert!(rig.store.album_facts("album-empty").unwrap().is_some());
    let offered = rig.change(|tx| Ok(offer_album(tx, "album-empty", 2_000)?));
    assert_eq!(
        offered,
        Ok(true),
        "returning file must allow re-offering the album"
    );
    let queued: i64 = rig
        .db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs \
             WHERE local_album_id = 'album-empty' AND state = 'queued'",
            [],
            |row| row.get(0),
        )
        .expect("queued count");
    assert_eq!(queued, 1);
}

/// Files seated on a video disc (including files locally tagged `disc = 1`
/// that sit on edition disc 2 DVD) are excluded from `EditionPlan::kept()` and
/// `EditionPlanView.kept_count`, keeping `kept_count + missing_count == audio_track_count`.
#[test]
fn video_disc_tracks_excluded_from_edition_kept_count() {
    use droppedneedle_library::edition::plan::{self, PlanReading, StoredPlacement};
    use droppedneedle_library::http::edition::EditionPlanView;
    use droppedneedle_library::matching::ReleaseMedium;
    use droppedneedle_library::reidentify::models::ReidentificationCandidate;

    let release = Release {
        id: RELEASE_A1.to_owned(),
        release_group_id: GROUP_A.to_owned(),
        title: "Deluxe Box".to_owned(),
        artists: vec![CreditedArtist {
            id: ARTIST_MBID.to_owned(),
            name: "Artist".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        media: vec![
            ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 2,
            },
            ReleaseMedium {
                position: 2,
                format: Some("DVD".to_owned()),
                title: None,
                track_count: 2,
            },
        ],
        tracks: vec![
            ReleaseTrack {
                id: "rt-cd-1".to_owned(),
                recording_id: RECORDING_1.to_owned(),
                title: "Audio One".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(200_000),
                ..ReleaseTrack::default()
            },
            ReleaseTrack {
                id: "rt-cd-2".to_owned(),
                recording_id: RECORDING_2.to_owned(),
                title: "Audio Two".to_owned(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: Some(210_000),
                ..ReleaseTrack::default()
            },
            ReleaseTrack {
                id: "rt-dvd-1".to_owned(),
                recording_id: "33333333-3333-4333-8333-333333333331".to_owned(),
                title: "Concert Film 1".to_owned(),
                disc: 2,
                position: 1,
                absolute_position: 3,
                length_ms: Some(300_000),
                ..ReleaseTrack::default()
            },
            ReleaseTrack {
                id: "rt-dvd-2".to_owned(),
                recording_id: "33333333-3333-4333-8333-333333333332".to_owned(),
                title: "Concert Film 2".to_owned(),
                disc: 2,
                position: 2,
                absolute_position: 4,
                length_ms: Some(310_000),
                ..ReleaseTrack::default()
            },
        ],
        ..Release::default()
    };

    // Local files: 1 CD track + 2 DVD-rip files whose local disc tag is still 1
    // (must check `edition_track` disc 2, not raw local `file.disc` 1!).
    let facts = LocalAlbumFacts {
        local_album_id: "album-dvd".to_owned(),
        title: "Deluxe Box".to_owned(),
        album_artist_name: "Artist".to_owned(),
        tracks: vec![
            LocalTrackFacts {
                local_track_id: "f-cd-1".to_owned(),
                title: "Audio One".to_owned(),
                artist_name: "Artist".to_owned(),
                disc_number: 1,
                track_number: 1,
                duration_secs: Some(200),
                duration_exact: Some(200.0),
                duration_measured: true,
                ..LocalTrackFacts::default()
            },
            LocalTrackFacts {
                local_track_id: "f-dvd-1".to_owned(),
                title: "Concert Film 1".to_owned(),
                artist_name: "Artist".to_owned(),
                disc_number: 1,
                track_number: 2,
                duration_secs: Some(300),
                duration_exact: Some(300.0),
                duration_measured: true,
                ..LocalTrackFacts::default()
            },
            LocalTrackFacts {
                local_track_id: "f-dvd-2".to_owned(),
                title: "Concert Film 2".to_owned(),
                artist_name: "Artist".to_owned(),
                disc_number: 1,
                track_number: 3,
                duration_secs: Some(310),
                duration_exact: Some(310.0),
                duration_measured: true,
                ..LocalTrackFacts::default()
            },
        ],
        ..LocalAlbumFacts::default()
    };

    let candidate: ReidentificationCandidate = serde_json::from_value(serde_json::json!({
        "candidate_key": "c-dvd",
        "automatic_safe": true,
        "evidence": {
            "candidate_key": "c-dvd",
            "release_group_mbid": GROUP_A,
            "release_mbid": RELEASE_A1,
            "album_title": "Deluxe Box",
            "album_artist_name": "Artist",
            "track_evidence": [],
            "score": 1.0,
            "reason_code": "SUPPORTED",
        },
        "artist_mbid": ARTIST_MBID,
        "release_type": null,
        "release_date": null,
        "local_album_title": "Deluxe Box",
        "local_album_artist_name": "Artist",
        "album_title_classification": "supported",
        "album_artist_classification": "supported",
        "tracks": [],
        "unmatched_expected_tracks": [],
    }))
    .expect("candidate");

    let indexed = vec![
        "f-cd-1".to_owned(),
        "f-dvd-1".to_owned(),
        "f-dvd-2".to_owned(),
    ];
    let stored = vec![
        StoredPlacement {
            local_track_id: "f-cd-1".to_owned(),
            release_mbid: Some(RELEASE_A1.to_owned()),
            release_track_mbid: "rt-cd-1".to_owned(),
            by_hand: false,
            matched_at: None,
        },
        StoredPlacement {
            local_track_id: "f-dvd-1".to_owned(),
            release_mbid: Some(RELEASE_A1.to_owned()),
            release_track_mbid: "rt-dvd-1".to_owned(),
            by_hand: false,
            matched_at: None,
        },
        StoredPlacement {
            local_track_id: "f-dvd-2".to_owned(),
            release_mbid: Some(RELEASE_A1.to_owned()),
            release_track_mbid: "rt-dvd-2".to_owned(),
            by_hand: false,
            matched_at: None,
        },
    ];
    let (plan, _) = plan::build(
        &facts,
        &release,
        &candidate,
        &indexed,
        &stored,
        (Some(RELEASE_A1), Some(GROUP_A)),
    );
    assert_eq!(plan.edition.video_discs, vec![2]);
    assert_eq!(plan.edition.track_count, 2);
    assert_eq!(plan.missing().count(), 1);
    assert_eq!(
        plan.kept().count(),
        1,
        "video-disc rips seated on edition disc 2 must not count in kept()"
    );

    let view = EditionPlanView::from(PlanReading {
        plan,
        identity_revision: 1,
        matched_by_hand: Vec::new(),
        match_written: Vec::new(),
    });
    assert_eq!(view.kept_count, 1);
    assert_eq!(view.missing_count, 1);
    assert_eq!(
        view.kept_count + view.missing_count,
        view.edition.track_count as usize,
        "kept_count + missing_count must equal audio track_count"
    );
}
