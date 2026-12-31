//! Contribution briefs: the submission path and the verification worker,
//! on the SQLite store over a private copy of the migrated database.
//!
//! The outside world is scripted (`contrib::scripted`): no network, no live
//! provider writes. The seed form is POSTed to `FakeReleaseEditor`, which
//! stands in for the MusicBrainz release editor. Albums, identities and
//! freshness are rows a test seeds; attachments are decided by the library
//! matcher.

use droppedneedle_library::contrib;

use std::sync::{Arc, Mutex};

use contrib::error::ContribError;
use contrib::models::*;
use contrib::rules::*;
use contrib::seams::*;
use contrib::service::ContributionService;
use contrib::sqlite::SqliteContributions;
use contrib::worker::{Claim, SPEC, VERIFY, Verdict, VerificationWorker};
use droppedneedle_kernel::db::{Db, Lane};
use droppedneedle_kernel::jobs::queue::{JobQueue, Outcome};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_library::test_support::*;
use droppedneedle_providers::RequestPriority;
use futures_util::future::BoxFuture;
use rusqlite::{OptionalExtension as _, params};

use crate::common::{ScratchDir, migrated_db};

const NOW: f64 = 1_800_000_000.0;
const ALBUM: &str = "album-1";
const ARTIST: &str = "artist-1";
const ACTOR: &str = "user-1";
const POLICY: &str = "policy-1";

/// Unix seconds as the clock's milliseconds.
fn millis(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}

const MBID_RELEASE: &str = "11111111-1111-4111-8111-111111111111";
const MBID_GROUP: &str = "22222222-2222-4222-8222-222222222222";
const MBID_ARTIST: &str = "33333333-3333-4333-8333-333333333333";
const MBID_OTHER: &str = "44444444-4444-4444-8444-444444444444";

/// What identification was told, in place of the port to it.
#[derive(Default)]
struct RecordingCatalog {
    scopes: Mutex<Vec<(Vec<String>, Vec<String>)>>,
    sweeps: Mutex<usize>,
    identified: Mutex<Vec<(String, String)>>,
}

impl RecordingCatalog {
    fn scopes(&self) -> Vec<(Vec<String>, Vec<String>)> {
        self.scopes.lock().unwrap().clone()
    }

    fn sweeps(&self) -> usize {
        *self.sweeps.lock().unwrap()
    }

    fn identified_calls(&self) -> Vec<(String, String)> {
        self.identified.lock().unwrap().clone()
    }
}

impl ContributionCatalog for RecordingCatalog {
    fn invalidate_identity_scope<'a>(
        &'a self,
        album_mbids: &'a [String],
        artist_mbids: &'a [String],
    ) -> BoxFuture<'a, ()> {
        self.scopes
            .lock()
            .unwrap()
            .push((album_mbids.to_vec(), artist_mbids.to_vec()));
        Box::pin(async {})
    }

    fn invalidate_identification<'a>(&'a self) -> BoxFuture<'a, ()> {
        *self.sweeps.lock().unwrap() += 1;
        Box::pin(async {})
    }

    fn after_identified<'a>(
        &'a self,
        local_album_id: &'a str,
        input_policy_revision: &'a str,
    ) -> BoxFuture<'a, ()> {
        self.identified
            .lock()
            .unwrap()
            .push((local_album_id.to_owned(), input_policy_revision.to_owned()));
        Box::pin(async {})
    }
}

/// A verification job as its row holds it.
struct Job {
    state: String,
}

/// A contribution verification attempt as its row holds it.
struct Attempt {
    state: String,
    reason: String,
    candidate_count: i64,
}

struct Rig {
    db: rusqlite::Connection,
    handle: Db,
    store: Arc<SqliteContributions>,
    discogs: Arc<ScriptedDiscogs>,
    musicbrainz: Arc<ScriptedMusicBrainz>,
    catalog: Arc<RecordingCatalog>,
    clock: ManualClock,
    service: Arc<ContributionService>,
    _dir: ScratchDir,
}

impl Rig {
    /// One curator, and one two-track album by an artist MusicBrainz knows.
    fn new() -> Self {
        let dir = ScratchDir::new("lib-contrib");
        let path = dir.join("app.db");
        migrated_db(&path);
        let db = droppedneedle_kernel::db::open_connection(&path).unwrap();
        let handle = Db::open_for_tests(&path).unwrap();
        let clock = ManualClock::at(millis(NOW));
        let queue = JobQueue::new(handle.clone(), Arc::new(clock.clone()));
        let store = Arc::new(SqliteContributions::new(handle.clone(), queue));
        let discogs = Arc::new(ScriptedDiscogs::new());
        let musicbrainz = Arc::new(ScriptedMusicBrainz::new());
        let catalog = Arc::new(RecordingCatalog::default());
        let service = Arc::new(ContributionService::new(
            store.clone(),
            contrib::ContribProviders {
                discogs: discogs.clone(),
                musicbrainz: musicbrainz.clone(),
            },
            catalog.clone(),
            Arc::new(clock.clone()),
        ));
        let rig = Self {
            db,
            handle,
            store,
            discogs,
            musicbrainz,
            catalog,
            clock,
            service,
            _dir: dir,
        };
        rig.db
            .execute(
                "INSERT INTO auth_users (id, display_name, created_at) \
                 VALUES (?1, 'Curator', 0)",
                params![ACTOR],
            )
            .unwrap();
        rig.seed_album(ALBUM, ARTIST, 7, ["t1", "t2"]);
        rig.db
            .execute(
                "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                 provider_artist_id, decision_source, selected_at) \
                 VALUES (?1, 'musicbrainz', ?2, 'automatic', ?3)",
                params![ARTIST, MBID_ARTIST, NOW],
            )
            .unwrap();
        rig
    }

    /// A live album at `revision` with two indexed tracks and its own artist.
    fn seed_album(&self, album: &str, artist: &str, revision: i64, tracks: [&str; 2]) {
        self.db
            .execute(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES (?1, 'Test Artist', 'test artist', 'person', ?2, ?2)",
                params![artist, NOW],
            )
            .unwrap();
        self.db
            .execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_id, year, original_release_date, \
                 grouping_source, created_at, updated_at, row_revision) \
                 VALUES (?1, 'root-1', ?1, 'Test Album', 'test album', 'Test Artist', ?2, 2024, \
                 '2024-03-07', 'automatic', ?3, ?3, ?4)",
                params![album, artist, NOW, revision],
            )
            .unwrap();
        let rows = [
            (tracks[0], 1, "First Song", 200.1234),
            (tracks[1], 2, "Second Song", 180.0),
        ];
        for (id, number, title, seconds) in rows {
            self.db
                .execute(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     tag_revision, title, title_folded, artist_name, album_title, \
                     album_title_folded, disc_number, track_number, duration_seconds, \
                     duration_measured, file_format, ingest_source, imported_at, \
                     membership_source, applied_policy_revision) \
                     VALUES (?1, ?2, 'root-1', '/music/' || ?1 || '.flac', ?1 || '.flac', ?1, 1, \
                     1, 'stat-1', 'tag-1', ?3, lower(?3), 'Test Artist', 'Test Album', \
                     'test album', 1, ?4, ?5, 1, 'flac', 'scan', ?6, 'automatic', ?7)",
                    params![id, album, title, number, seconds, NOW, POLICY],
                )
                .unwrap();
        }
    }

    /// The album already carries this MusicBrainz release.
    fn seed_album_identity(&self, album: &str, group: &str, release: &str) {
        self.db
            .execute(
                "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) \
                 VALUES (?1, 'musicbrainz', ?2, ?3, 'automatic', ?4)",
                params![album, group, release, NOW],
            )
            .unwrap();
    }

    /// The management policy was applied again: the album's input moved.
    fn set_policy_revision(&self, album: &str, policy: &str) {
        self.db
            .execute(
                "UPDATE local_tracks SET applied_policy_revision = ?2 WHERE local_album_id = ?1",
                params![album, policy],
            )
            .unwrap();
    }

    /// `missing` takes every file of the album away, `indexed` brings them back.
    fn set_availability(&self, album: &str, availability: &str) {
        self.db
            .execute(
                "UPDATE local_tracks SET availability = ?2 WHERE local_album_id = ?1",
                params![album, availability],
            )
            .unwrap();
    }

    fn set_album_revision(&self, album: &str, revision: i64) {
        self.db
            .execute(
                "UPDATE local_albums SET row_revision = ?2 WHERE id = ?1",
                params![album, revision],
            )
            .unwrap();
    }

    async fn raw(&self, contribution_id: &str) -> ContributionRow {
        self.store.get(contribution_id).await.unwrap().unwrap()
    }

    fn jobs_for(&self, contribution_id: &str) -> Vec<Job> {
        self.db
            .prepare(
                "SELECT state FROM durable_jobs WHERE kind = ?1 AND idempotency_key = ?2 \
                 ORDER BY id",
            )
            .unwrap()
            .query_map(params![VERIFY.name(), contribution_id], |row| {
                Ok(Job { state: row.get(0)? })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn attempts(&self) -> Vec<Attempt> {
        self.db
            .prepare(
                "SELECT state, terminal_reason_code, candidate_count \
                 FROM library_identification_attempts \
                 WHERE trigger = 'contribution_submission' ORDER BY started_at, rowid",
            )
            .unwrap()
            .query_map([], |row| {
                Ok(Attempt {
                    state: row.get(0)?,
                    reason: row.get(1)?,
                    candidate_count: row.get(2)?,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn live_tokens(&self) -> i64 {
        self.db
            .query_row(
                "SELECT COUNT(*) FROM library_contribution_callback_tokens \
                 WHERE consumed_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// The album's MusicBrainz identity: release, release group, who decided.
    fn album_identity(&self, album: &str) -> Option<(String, String, String)> {
        self.db
            .query_row(
                "SELECT release_mbid, release_group_mbid, decision_source \
                 FROM local_album_external_identities WHERE local_album_id = ?1",
                params![album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .unwrap()
    }

    fn worker(&self) -> Arc<VerificationWorker> {
        Arc::new(VerificationWorker::new(
            self.service.clone(),
            self.musicbrainz.clone(),
        ))
    }

    fn now(&self) -> f64 {
        self.service.now()
    }
}

/// A run's contribution outcome.
fn outcome(verdict: Option<Verdict>) -> Option<VerificationOutcome> {
    verdict.map(|verdict| verdict.outcome)
}

/// When a retry asked to run again, in seconds, and its code.
fn retry(verdict: Option<Verdict>) -> (f64, &'static str) {
    match verdict.map(|verdict| verdict.job) {
        Some(Outcome::Retry { code, at: Some(at) }) => (at as f64 / 1000.0, code),
        other => panic!("expected a timed retry, got {other:?}"),
    }
}

/// The input revision of a seeded album whose tracks carry `policy`.
fn input_revision(tracks: [&str; 2], policy: &str) -> (String, String, String) {
    let input = TrackInput {
        tag_revision: Some("tag-1".to_owned()),
        stat_revision: "stat-1".to_owned(),
        applied_policy_revision: policy.to_owned(),
        applied_policy: "automatic".to_owned(),
    };
    album_input_revisions(tracks.iter().map(|id| (*id, &input)))
}

fn discogs_release() -> DiscogsRelease {
    DiscogsRelease {
        release_id: "12345".to_string(),
        master_id: Some("999".to_string()),
        canonical_release_url: "https://www.discogs.com/release/12345-Test-Artist-Test-Album"
            .to_string(),
        canonical_master_url: Some("https://www.discogs.com/master/999-Test-Artist".to_string()),
        title: "Test Album".to_string(),
        artist_name: "Test Artist".to_string(),
        released_date: Some("2024-03-07".to_string()),
        year: Some(2024),
        country: Some("UK".to_string()),
        labels: vec![DiscogsLabel {
            name: "Test Label".to_string(),
            catalogue_number: Some("TL-001".to_string()),
            ..Default::default()
        }],
        barcode: Some("0123456789012".to_string()),
        media: vec![DiscogsMedium {
            position: 1,
            title: None,
            format: Some("Vinyl".to_string()),
            tracks: vec![
                DiscogsTrack {
                    source_position: Some("A1".to_string()),
                    number: Some(1),
                    title: "First Song".to_string(),
                    duration_seconds: Some(200.0),
                    heading: false,
                    artists: Vec::new(),
                },
                DiscogsTrack {
                    source_position: Some("A2".to_string()),
                    number: Some(2),
                    title: "Second Song".to_string(),
                    duration_seconds: Some(180.0),
                    heading: false,
                    artists: Vec::new(),
                },
            ],
        }],
        source_fetched_at: NOW,
        ..Default::default()
    }
}

/// The release MusicBrainz returns for the seeded album: same titles, artist
/// and lengths, so the matcher accepts it.
fn verified_release(mbid: &str, group: &str) -> MusicBrainzVerifiedRelease {
    MusicBrainzVerifiedRelease {
        release_mbid: mbid.to_string(),
        release_group_mbid: group.to_string(),
        title: "Test Album".to_string(),
        artist_name: "Test Artist".to_string(),
        artist_mbid: Some(MBID_ARTIST.to_string()),
        date: Some("2024-03-07".to_string()),
        country: Some("GB".to_string()),
        status: Some("Official".to_string()),
        packaging: None,
        barcode: Some("0123456789012".to_string()),
        label: Some("Test Label".to_string()),
        catalogue_number: Some("TL-001".to_string()),
        tracks: vec![
            MusicBrainzVerifiedTrack {
                title: "First Song".to_string(),
                position: 1,
                disc_number: 1,
                duration_seconds: Some(200.123),
                recording_mbid: None,
                release_track_mbid: None,
            },
            MusicBrainzVerifiedTrack {
                title: "Second Song".to_string(),
                position: 2,
                disc_number: 1,
                duration_seconds: Some(180.0),
                recording_mbid: None,
                release_track_mbid: None,
            },
        ],
    }
}

fn entered(value: &str) -> ReleaseTextField {
    ReleaseTextField {
        value: Some(value.to_string()),
        source: ContributionFieldSource::EnteredHere,
    }
}

/// Drive a contribution to `ready` through a no-op edit (local draft already
/// validates clean for the person-kind fixture).
async fn to_ready(rig: &Rig) -> ContributionRecord {
    let created = rig.service.create(ALBUM, ACTOR).await.unwrap();
    rig.service
        .update(&created.id, created.row_revision, &created.draft, ACTOR)
        .await
        .unwrap()
}

async fn to_checked(rig: &Rig) -> ContributionRecord {
    let ready = to_ready(rig).await;
    rig.service
        .check_duplicates(&ready.id, ready.row_revision, ACTOR, false)
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// Lifecycle briefs
// ---------------------------------------------------------------------------

/// The service's refusals, each on a rig of its own: an album with an exact
/// release, a changed value still marked local, a moved or dropped track,
/// a duplicate check on an incomplete draft, an attach outside the check's
/// result, a seed before the check, with a bad base URL or after the
/// release got linked, and a search too short or too long. The search
/// also defaults its query and runs at user priority.
#[tokio::test]
async fn contribution_refusals() {
    {
        let rig = Rig::new();
        rig.seed_album_identity(ALBUM, MBID_GROUP, MBID_RELEASE);
        let error = rig.service.create(ALBUM, ACTOR).await.unwrap_err();
        assert_eq!(
            error,
            ContribError::State(
                "This local album already has an exact MusicBrainz release.".into()
            ),
            "exact release"
        );
    }

    {
        let rig = Rig::new();
        let created = rig.service.create(ALBUM, ACTOR).await.unwrap();
        // Changed value still marked `local` is rejected...
        let mut bad = created.draft.clone();
        bad.title = ReleaseTextField::local(Some("Renamed".to_string()));
        let error = rig
            .service
            .update(&created.id, created.row_revision, &bad, ACTOR)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation("A changed value must be marked as entered here.".into()),
            "provenance"
        );
        // ...but passes once marked entered-here.
        let mut good = created.draft.clone();
        good.title = entered("Renamed");
        let updated = rig
            .service
            .update(&created.id, created.row_revision, &good, ACTOR)
            .await
            .unwrap();
        assert_eq!(updated.draft.title.text(), "Renamed", "provenance");
        assert_eq!(updated.state, ContributionState::Ready, "provenance");
    }

    {
        let rig = Rig::new();
        let created = rig.service.create(ALBUM, ACTOR).await.unwrap();
        let mut moved = created.draft.clone();
        moved.media[0].tracks.swap(0, 1);
        moved.media[0].tracks[0].track_number = 99;
        let error = rig
            .service
            .update(&created.id, created.row_revision, &moved, ACTOR)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation("Track positions cannot be changed in this step.".into()),
            "moved track"
        );
        let mut dropped = created.draft.clone();
        dropped.media[0].tracks.pop();
        let error = rig
            .service
            .update(&created.id, created.row_revision, &dropped, ACTOR)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation(
                "The contribution track list does not match the album.".into()
            ),
            "dropped track"
        );
    }

    {
        let rig = Rig::new();
        let created = rig.service.create(ALBUM, ACTOR).await.unwrap();
        let error = rig
            .service
            .check_duplicates(&created.id, created.row_revision, ACTOR, false)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::State(
                "Complete the contribution draft before checking MusicBrainz.".into()
            ),
            "check on a draft"
        );
    }

    {
        let rig = Rig::new();
        let checked = to_checked(&rig).await;
        let error = rig
            .service
            .attach_existing(&checked.id, MBID_RELEASE, checked.row_revision, ACTOR)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::ResultMismatch(
                "That release is not in the current duplicate-check result.".into()
            ),
            "attach outside the result"
        );
    }

    {
        let rig = Rig::new();
        let ready = to_ready(&rig).await;
        let error = rig
            .service
            .create_seed(
                &ready.id,
                ready.row_revision,
                ACTOR,
                "https://needle.example.com",
            )
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::DuplicateCheckRequired(
                "Run the MusicBrainz duplicate check first.".into()
            ),
            "seed before the check"
        );
        let checked = to_checked(&rig).await;
        let error = rig
            .service
            .create_seed(
                &checked.id,
                checked.row_revision,
                ACTOR,
                "https://user@evil.example",
            )
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation("The public DroppedNeedle URL is not valid.".into()),
            "seed base URL"
        );
        // Fresh-link race: the release got linked after the check -> abort.
        rig.discogs.insert_release(discogs_release());
        let release = discogs_release();
        rig.musicbrainz.insert_resolution(
            &release.canonical_release_url,
            UrlRelation::Release,
            MusicBrainzUrlResolution {
                resource_url: release.canonical_release_url.clone(),
                release_mbids: vec![MBID_RELEASE.to_string()],
                release_group_mbids: Vec::new(),
            },
        );
        to_ready(&rig).await;
        // A second album, to avoid the still-open contribution above. Its
        // artist has no MusicBrainz identity: one MusicBrainz artist belongs
        // to one local artist.
        rig.seed_album("album-2", "artist-2", 3, ["u1", "u2"]);
        let created = rig.service.create("album-2", ACTOR).await.unwrap();
        let ready2 = rig
            .service
            .update(&created.id, created.row_revision, &created.draft, ACTOR)
            .await
            .unwrap();
        let selected = rig
            .service
            .select_discogs(&ready2.id, "12345", ready2.row_revision, ACTOR)
            .await
            .unwrap();
        let edited = rig
            .service
            .update(&selected.id, selected.row_revision, &selected.draft, ACTOR)
            .await
            .unwrap();
        // Bypass the check's exact hit by scripting empty at check time...
        rig.musicbrainz.insert_resolution(
            &release.canonical_release_url,
            UrlRelation::Release,
            MusicBrainzUrlResolution {
                resource_url: release.canonical_release_url.clone(),
                release_mbids: Vec::new(),
                release_group_mbids: Vec::new(),
            },
        );
        let checked = rig
            .service
            .check_duplicates(&edited.id, edited.row_revision, ACTOR, false)
            .await
            .unwrap();
        // ...then the link lands before seeding.
        rig.musicbrainz.insert_resolution(
            &release.canonical_release_url,
            UrlRelation::Release,
            MusicBrainzUrlResolution {
                resource_url: release.canonical_release_url.clone(),
                release_mbids: vec![MBID_RELEASE.to_string()],
                release_group_mbids: Vec::new(),
            },
        );
        let error = rig
            .service
            .create_seed(
                &checked.id,
                checked.row_revision,
                ACTOR,
                "https://needle.example.com",
            )
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::ExactDuplicate(
                "This Discogs release is now linked to MusicBrainz. Run the duplicate check again."
                    .into()
            ),
            "fresh-link race"
        );
    }

    {
        let rig = Rig::new();
        rig.discogs
            .set_search_results(vec![DiscogsReleaseCandidate {
                release_id: "12345".to_string(),
                title: "Test Album".to_string(),
                artist_name: "Test Artist".to_string(),
                canonical_url: "https://www.discogs.com/release/12345".to_string(),
                year: Some(2024),
                country: None,
                label: None,
                catalogue_number: None,
                track_count: None,
                master_id: None,
                fetched_at: NOW,
                ..Default::default()
            }]);
        let ready = to_ready(&rig).await;
        let hits = rig.service.search_discogs(&ready.id, None).await.unwrap();
        assert_eq!(hits.len(), 1, "default search");
        assert_eq!(
            rig.discogs.queries(),
            vec!["Test Artist Test Album".to_string()],
            "default search"
        );
        let error = rig
            .service
            .search_discogs(&ready.id, Some("x"))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation("Enter a release title, artist, barcode, URL, or ID.".into()),
            "short search"
        );
        let error = rig
            .service
            .search_discogs(&ready.id, Some(&"y".repeat(201)))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            ContribError::Validation("The Discogs search is too long.".into()),
            "long search"
        );
        for call in rig.discogs.calls() {
            assert_eq!(call.priority, RequestPriority::UserInitiated, "search");
        }
    }
}

#[tokio::test]
async fn brief_stale_marks_on_read_and_rebuilds_fresh() {
    let rig = Rig::new();
    let ready = to_ready(&rig).await;
    let (tag, file, policy) = input_revision(["t1", "t2"], POLICY);
    assert_eq!(ready.input_revision, format!("{tag}:{file}:{policy}"));
    // The policy is applied again: the album's input moved under the draft.
    rig.set_policy_revision(ALBUM, "policy-2");
    let stale = rig.service.get(&ready.id).await.unwrap();
    assert_eq!(stale.state, ContributionState::Stale);
    assert!(!stale.input_is_current);
    assert_eq!(stale.next_actions, vec![ContributionNextAction::Rebuild]);
    // A stale contribution for a live album offers rebuild; for a gone
    // album it offers NOTHING (v2 quirk).
    rig.set_availability(ALBUM, "missing");
    let gone = rig.service.get(&ready.id).await.unwrap();
    assert!(gone.next_actions.is_empty());
    assert!(rig.service.active_for_album(ALBUM).await.unwrap().is_none());
    // The files come back and the album row has moved on: rebuild makes a
    // NEW row from the album as it is now.
    rig.set_availability(ALBUM, "indexed");
    rig.set_album_revision(ALBUM, 8);
    let rebuilt = rig
        .service
        .rebuild(&ready.id, gone.row_revision, ACTOR)
        .await
        .unwrap();
    assert_ne!(rebuilt.id, ready.id);
    assert_eq!(rebuilt.state, ContributionState::Draft);
    let (tag, file, policy) = input_revision(["t1", "t2"], "policy-2");
    assert_eq!(rebuilt.input_revision, format!("{tag}:{file}:{policy}"));
    assert_eq!(rebuilt.local_snapshot.album_row_revision, 8);
    let old = rig.service.get(&ready.id).await.unwrap();
    assert_eq!(old.state, ContributionState::Stale);
}

// ---------------------------------------------------------------------------
// Discogs source briefs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn brief_select_aligns_and_expiry_redacts() {
    let rig = Rig::new();
    rig.discogs.insert_release(discogs_release());
    let ready = to_ready(&rig).await;
    let selected = rig
        .service
        .select_discogs(&ready.id, "12345", ready.row_revision, ACTOR)
        .await
        .unwrap();
    let source = selected.discogs_source.as_ref().unwrap();
    assert!(!source.expired);
    assert_eq!(selected.source_selection.sources.len(), 2); // release + master
    let classes: Vec<AlignmentClassification> = selected
        .source_selection
        .alignments
        .iter()
        .map(|a| a.classification)
        .collect();
    assert_eq!(
        classes,
        vec![
            AlignmentClassification::Exact,
            AlignmentClassification::Exact
        ]
    );
    // Expired provider data redacts values but keeps source markers.
    rig.clock.advance(7 * 60 * 60 * 1000);
    let expired = rig.service.get(&selected.id).await.unwrap();
    assert!(expired.discogs_source.as_ref().unwrap().expired);
    assert_eq!(
        expired.next_actions.first(),
        Some(&ContributionNextAction::EditDraft)
    );
    assert!(
        expired
            .next_actions
            .contains(&ContributionNextAction::RefreshDiscogs)
    );
    // Purge drops the snapshot and clears alignments.
    let purged = rig
        .service
        .purge_expired_provider_data(rig.now(), 200)
        .await
        .unwrap();
    assert_eq!(purged, 1);
    let raw = rig.raw(&selected.id).await;
    assert!(raw.provider_snapshot_expires_at.is_none());
    assert!(raw.source_selection.alignments.is_empty());
}

// ---------------------------------------------------------------------------
// Duplicate + attach briefs
// ---------------------------------------------------------------------------

#[tokio::test]
async fn brief_duplicate_check_orders_evidence_and_forces_review() {
    let rig = Rig::new();
    rig.discogs.insert_release(discogs_release());
    let release = discogs_release();
    rig.musicbrainz.insert_resolution(
        &release.canonical_release_url,
        UrlRelation::Release,
        MusicBrainzUrlResolution {
            resource_url: release.canonical_release_url.clone(),
            release_mbids: vec![MBID_RELEASE.to_string()],
            release_group_mbids: Vec::new(),
        },
    );
    rig.musicbrainz.insert_resolution(
        release.canonical_master_url.as_deref().unwrap(),
        UrlRelation::ReleaseGroup,
        MusicBrainzUrlResolution {
            resource_url: release.canonical_master_url.clone().unwrap(),
            release_mbids: Vec::new(),
            release_group_mbids: vec![MBID_GROUP.to_string()],
        },
    );
    let mut exact = verified_release(MBID_RELEASE, MBID_GROUP);
    exact.title = "Different Title".to_string();
    rig.musicbrainz
        .insert_verification(MBID_RELEASE, Ok(Some(exact)));
    let mut barcode_hit = verified_release(MBID_OTHER, MBID_GROUP);
    barcode_hit.barcode = Some("0123456789012".to_string());
    let mut similar = verified_release(
        "55555555-5555-4555-8555-555555555555",
        "66666666-6666-4666-8666-666666666666",
    );
    similar.barcode = None; // no shared barcode -> Similar, not Barcode
    rig.musicbrainz.set_duplicates(vec![similar, barcode_hit]);
    let ready = to_ready(&rig).await;
    let selected = rig
        .service
        .select_discogs(&ready.id, "12345", ready.row_revision, ACTOR)
        .await
        .unwrap();
    let mut draft = selected.draft.clone();
    draft.barcode = entered("0123456789012");
    let edited = rig
        .service
        .update(&selected.id, selected.row_revision, &draft, ACTOR)
        .await
        .unwrap();
    assert_eq!(edited.state, ContributionState::Ready);
    let checked = rig
        .service
        .check_duplicates(&edited.id, edited.row_revision, ACTOR, true)
        .await
        .unwrap();
    assert_eq!(checked.state, ContributionState::NeedsReview);
    let result = checked.duplicate_result.as_ref().unwrap();
    let kinds: Vec<DuplicateEvidenceKind> =
        result.candidates.iter().map(|c| c.evidence_kind).collect();
    assert_eq!(
        kinds,
        vec![
            DuplicateEvidenceKind::ExactDiscogsUrl,
            DuplicateEvidenceKind::ReleaseGroup,
            DuplicateEvidenceKind::Barcode,
            DuplicateEvidenceKind::Similar,
        ]
    );
    assert!(result.candidates[0].exact);
    assert!(
        result.candidates[0]
            .differences
            .iter()
            .any(|d| d.starts_with("Different title:"))
    );
    // v2 quirk: the different-edition confirmation is dropped on exact hits.
    assert!(!result.different_edition_confirmed);
    assert!(
        checked
            .next_actions
            .contains(&ContributionNextAction::AttachExisting)
    );
    for call in rig.musicbrainz.calls() {
        assert_eq!(call.priority, RequestPriority::UserInitiated);
    }
}

#[tokio::test]
async fn brief_attach_existing_links_and_scopes_invalidation() {
    let rig = Rig::new();
    rig.discogs.insert_release(discogs_release());
    let release = discogs_release();
    rig.musicbrainz.insert_resolution(
        &release.canonical_release_url,
        UrlRelation::Release,
        MusicBrainzUrlResolution {
            resource_url: release.canonical_release_url.clone(),
            release_mbids: vec![MBID_RELEASE.to_string()],
            release_group_mbids: Vec::new(),
        },
    );
    rig.musicbrainz.insert_verification(
        MBID_RELEASE,
        Ok(Some(verified_release(MBID_RELEASE, MBID_GROUP))),
    );
    let ready = to_ready(&rig).await;
    let selected = rig
        .service
        .select_discogs(&ready.id, "12345", ready.row_revision, ACTOR)
        .await
        .unwrap();
    let edited = rig
        .service
        .update(&selected.id, selected.row_revision, &selected.draft, ACTOR)
        .await
        .unwrap();
    let checked = rig
        .service
        .check_duplicates(&edited.id, edited.row_revision, ACTOR, false)
        .await
        .unwrap();
    let linked = rig
        .service
        .attach_existing(&checked.id, MBID_RELEASE, checked.row_revision, ACTOR)
        .await
        .unwrap();
    assert_eq!(linked.state, ContributionState::Linked);
    assert!(linked.next_actions.is_empty());
    // Exactly the touched identity keys, before returning.
    assert_eq!(
        rig.catalog.scopes(),
        vec![(vec![MBID_GROUP.to_string()], vec![MBID_ARTIST.to_string()])]
    );
    assert_eq!(
        rig.catalog.identified_calls(),
        vec![(ALBUM.to_string(), input_revision(["t1", "t2"], POLICY).2)]
    );
    // The curator named this release: the album takes it as a manual identity.
    assert_eq!(
        rig.album_identity(ALBUM),
        Some((
            MBID_RELEASE.to_string(),
            MBID_GROUP.to_string(),
            "manual".to_string()
        ))
    );
    let attempts = rig.attempts();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].state, "identified");
    let raw = rig.raw(&linked.id).await;
    assert!(raw.provider_snapshot_expires_at.is_none());
    let verify_calls = rig.musicbrainz.verify_calls();
    assert_eq!(verify_calls.len(), 2);
    assert!(
        verify_calls
            .iter()
            .all(|c| c.priority == RequestPriority::UserInitiated)
    );
    assert!(verify_calls.iter().any(|c| c.bypass_cache)); // attach bypasses
}

/// Attach the album to `MBID_RELEASE`, whose artist is `MBID_ARTIST`, the
/// way a curator does from the duplicate check.
async fn attach_release(rig: &Rig) -> Result<ContributionRecord, ContribError> {
    attach_verified(rig, verified_release(MBID_RELEASE, MBID_GROUP)).await
}

/// [`attach_release`] with MusicBrainz verifying the release as `verified`.
async fn attach_verified(
    rig: &Rig,
    verified: MusicBrainzVerifiedRelease,
) -> Result<ContributionRecord, ContribError> {
    rig.discogs.insert_release(discogs_release());
    let release = discogs_release();
    rig.musicbrainz.insert_resolution(
        &release.canonical_release_url,
        UrlRelation::Release,
        MusicBrainzUrlResolution {
            resource_url: release.canonical_release_url.clone(),
            release_mbids: vec![MBID_RELEASE.to_string()],
            release_group_mbids: Vec::new(),
        },
    );
    rig.musicbrainz
        .insert_verification(MBID_RELEASE, Ok(Some(verified)));
    let ready = to_ready(rig).await;
    let selected = rig
        .service
        .select_discogs(&ready.id, "12345", ready.row_revision, ACTOR)
        .await?;
    let edited = rig
        .service
        .update(&selected.id, selected.row_revision, &selected.draft, ACTOR)
        .await?;
    let checked = rig
        .service
        .check_duplicates(&edited.id, edited.row_revision, ACTOR, false)
        .await?;
    rig.service
        .attach_existing(&checked.id, MBID_RELEASE, checked.row_revision, ACTOR)
        .await
}

/// Every MusicBrainz link of local artists: (artist, id, decision source).
fn artist_links(rig: &Rig) -> Vec<(String, String, String)> {
    rig.db
        .prepare(
            "SELECT local_artist_id, provider_artist_id, decision_source \
             FROM local_artist_external_identities ORDER BY local_artist_id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// A curator's link replaces one the app made: the album's artist, linked
/// by the app to another MusicBrainz artist, takes the curator's.
#[tokio::test]
async fn brief_attach_replaces_the_apps_link_of_the_artist() {
    let rig = Rig::new();
    rig.db
        .execute(
            "UPDATE local_artist_external_identities SET provider_artist_id = ?2 \
             WHERE local_artist_id = ?1",
            params![ARTIST, MBID_OTHER],
        )
        .unwrap();
    let linked = attach_release(&rig).await.expect("not refused");
    assert_eq!(linked.state, ContributionState::Linked);
    assert_eq!(
        artist_links(&rig),
        vec![(
            ARTIST.to_owned(),
            MBID_ARTIST.to_owned(),
            "manual".to_owned()
        )]
    );
}

/// Open merge offers between two records, as `left right reason`.
fn merge_offers(rig: &Rig) -> Vec<String> {
    rig.db
        .prepare(
            "SELECT left_artist_id || ' ' || right_artist_id || ' ' || reason_code \
             FROM local_artist_merge_candidates WHERE state = 'open' ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// A curator's link never groups records: when another record holds the
/// MusicBrainz artist, by the app's link or by its files, the contribution
/// is saved but the artist link is not written, and the two records are
/// listed together in Duplicate artists for an admin to merge.
#[tokio::test]
async fn brief_attach_leaves_an_id_another_record_holds_and_offers_a_merge() {
    use droppedneedle_library::reconcile::groups::build;
    use droppedneedle_library::reconcile::store::inputs;

    for held_by in ["link", "files"] {
        let rig = Rig::new();
        rig.seed_album("album-2", "artist-2", 1, ["t3", "t4"]);
        rig.db
            .execute(
                "UPDATE local_artists SET display_name = 'Other Name', \
                 folded_name = 'other name' WHERE id = 'artist-2'",
                [],
            )
            .unwrap();
        rig.db
            .execute("DELETE FROM local_artist_external_identities", [])
            .unwrap();
        let hold = match held_by {
            "link" => format!(
                "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                 provider_artist_id, decision_source, selected_at) \
                 VALUES ('artist-2', 'musicbrainz', '{MBID_ARTIST}', 'automatic', 1)"
            ),
            _ => format!(
                "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, \
                 role, credited_name, join_phrase, artist_mbid) \
                 VALUES ('album-2', 0, 'artist-2', 'main', 'Test Artist', '', '{MBID_ARTIST}')"
            ),
        };
        rig.db.execute(&hold, []).unwrap();
        let linked = attach_release(&rig).await.expect("not refused");
        assert_eq!(linked.state, ContributionState::Linked, "{held_by}");
        let expected: Vec<(String, String, String)> = match held_by {
            "link" => vec![(
                "artist-2".to_owned(),
                MBID_ARTIST.to_owned(),
                "automatic".to_owned(),
            )],
            _ => Vec::new(),
        };
        assert_eq!(artist_links(&rig), expected, "{held_by}");
        assert_eq!(
            merge_offers(&rig),
            vec![format!("{ARTIST} artist-2 SHARED_PROVIDER_IDENTITY")],
            "{held_by}"
        );
        let listed: Vec<(&str, Vec<String>)> = build(&inputs(&rig.db).expect("groups read"))
            .into_iter()
            .filter(|group| group.state.needs_review())
            .map(|group| {
                let mut ids: Vec<String> = group.members.into_iter().map(|m| m.id).collect();
                ids.sort_unstable();
                (group.state.as_str(), ids)
            })
            .collect();
        assert_eq!(
            listed,
            vec![(
                "shared_provider_identity",
                vec![ARTIST.to_owned(), "artist-2".to_owned()]
            )],
            "{held_by}: Duplicate artists lists the pair"
        );
    }
}

/// A curator's link never lets records of one name join: when the link
/// would make the album's artist sit out and leave its two namesakes one
/// id between them, the contribution is saved without the artist link and
/// the records are offered for an admin to merge.
#[tokio::test]
async fn brief_attach_leaves_a_link_that_would_join_namesakes() {
    const LINK_Z: &str = "aaaaaaaa-0000-4000-8000-00000000000c";
    const LINK_W: &str = "aaaaaaaa-0000-4000-8000-00000000000d";
    let rig = Rig::new();
    rig.seed_album("album-3", "artist-c", 1, ["t5", "t6"]);
    rig.db
        .execute_batch(&format!(
            "DELETE FROM local_artist_external_identities; \
             UPDATE local_artists SET display_name = 'Nirvana', folded_name = 'nirvana' \
             WHERE id = '{ARTIST}'; \
             UPDATE local_artists SET display_name = 'NIRVANA', folded_name = 'nirvana' \
             WHERE id = 'artist-c'; \
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('artist-b', 'nirvana', 'nirvana', 'person', 1, 1); \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role, \
             credited_name, join_phrase, artist_mbid) VALUES \
             ('{ALBUM}', 0, '{ARTIST}', 'main', 'Nirvana', '', '{LINK_Z}'), \
             ('album-3', 0, 'artist-c', 'main', 'NIRVANA', '', '{LINK_W}');"
        ))
        .unwrap();
    let linked = attach_release(&rig).await.expect("not refused");
    assert_eq!(linked.state, ContributionState::Linked);
    assert_eq!(artist_links(&rig), Vec::new());
    assert_eq!(
        merge_offers(&rig),
        vec![
            format!("{ARTIST} artist-b NAMESAKE_LINK_CONFLICT"),
            format!("{ARTIST} artist-c NAMESAKE_LINK_CONFLICT"),
        ]
    );
    let namesake_groups: Vec<_> = droppedneedle_library::reconcile::groups::build(
        &droppedneedle_library::reconcile::store::inputs(&rig.db).expect("groups read"),
    )
    .into_iter()
    .filter(|group| group.reason_code == "NAMESAKE_LINK_CONFLICT")
    .collect();
    assert_eq!(
        namesake_groups.len(),
        1,
        "Duplicate artists must surface the namesake conflict offer: {namesake_groups:?}"
    );
    assert_eq!(
        namesake_groups[0].state.as_str(),
        "shared_provider_identity"
    );
    assert!(
        namesake_groups[0]
            .reason
            .message
            .to_lowercase()
            .contains("share a name"),
        "namesake conflict must carry namesake copy, not shared-provider copy: {:?}",
        namesake_groups[0].reason
    );
}

/// The recording and release-track ids MusicBrainz gives the release's
/// two tracks in [`recorded_release`].
const RECORDINGS: [(&str, &str); 2] = [
    (
        "55555555-5555-4555-8555-555555555551",
        "66666666-6666-4666-8666-666666666661",
    ),
    (
        "55555555-5555-4555-8555-555555555552",
        "66666666-6666-4666-8666-666666666662",
    ),
];

/// [`verified_release`] with recording and release-track ids on its tracks.
fn recorded_release() -> MusicBrainzVerifiedRelease {
    let mut release = verified_release(MBID_RELEASE, MBID_GROUP);
    for (track, (recording, release_track)) in release.tracks.iter_mut().zip(RECORDINGS) {
        track.recording_mbid = Some(recording.to_owned());
        track.release_track_mbid = Some(release_track.to_owned());
    }
    release
}

/// A file's MusicBrainz track identity: recording, release, release
/// track, medium, position, decision source and attempt.
type TrackIdentity = (String, String, String, i64, i64, String, String);

fn track_identities(rig: &Rig) -> Vec<(String, TrackIdentity)> {
    rig.db
        .prepare(
            "SELECT local_track_id, recording_mbid, release_mbid, release_track_mbid, \
             medium_position, release_track_position, decision_source, attempt_id \
             FROM local_track_external_identities ORDER BY local_track_id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                (
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ),
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The one contribution attempt's id.
fn attempt_id(rig: &Rig) -> String {
    rig.db
        .query_row(
            "SELECT id FROM library_identification_attempts \
             WHERE trigger = 'contribution_submission'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// A curator's link of a release with recording ids writes each file's
/// track on it as the curator's decision, and the album artist's
/// MusicBrainz link as the curator's, both under the link's attempt.
#[tokio::test]
async fn brief_attach_writes_each_files_track_and_the_artist_link() {
    let rig = Rig::new();
    let linked = attach_verified(&rig, recorded_release())
        .await
        .expect("not refused");
    assert_eq!(linked.state, ContributionState::Linked);
    let attempt = attempt_id(&rig);
    let expected: Vec<(String, TrackIdentity)> = ["t1", "t2"]
        .into_iter()
        .zip(RECORDINGS)
        .zip(1..)
        .map(|((file, (recording, release_track)), position)| {
            (
                file.to_owned(),
                (
                    recording.to_owned(),
                    MBID_RELEASE.to_owned(),
                    release_track.to_owned(),
                    1,
                    position,
                    "manual".to_owned(),
                    attempt.clone(),
                ),
            )
        })
        .collect();
    assert_eq!(track_identities(&rig), expected);
    let artist: (String, String, Option<String>, Option<String>) = rig
        .db
        .query_row(
            "SELECT provider_artist_id, decision_source, attempt_id, selected_by_user_id \
             FROM local_artist_external_identities WHERE local_artist_id = ?1",
            params![ARTIST],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        artist,
        (
            MBID_ARTIST.to_owned(),
            "manual".to_owned(),
            Some(attempt),
            Some(ACTOR.to_owned())
        )
    );
}

/// When a person already linked the MusicBrainz artist to another record,
/// the curator's link leaves that record's link as it is, gives the album
/// artist none, and suggests merging the two.
#[tokio::test]
async fn brief_attach_suggests_a_merge_with_a_persons_link_elsewhere() {
    let rig = Rig::new();
    rig.db
        .execute_batch(&format!(
            "DELETE FROM local_artist_external_identities; \
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('artist-2', 'Test Artist', 'test artist', 'person', 1, 1); \
             INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES ('artist-2', 'musicbrainz', '{MBID_ARTIST}', 'manual', 1);"
        ))
        .unwrap();
    let linked = attach_verified(&rig, recorded_release())
        .await
        .expect("not refused");
    assert_eq!(linked.state, ContributionState::Linked);
    assert_eq!(
        artist_links(&rig),
        vec![(
            "artist-2".to_owned(),
            MBID_ARTIST.to_owned(),
            "manual".to_owned()
        )]
    );
    let candidates: Vec<(String, String, String, String)> = rig
        .db
        .prepare(
            "SELECT id, left_artist_id, right_artist_id, reason_code \
             FROM local_artist_merge_candidates",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        candidates,
        vec![(
            format!("provider:{ARTIST}:artist-2"),
            ARTIST.to_owned(),
            "artist-2".to_owned(),
            "SHARED_PROVIDER_IDENTITY".to_owned()
        )]
    );
}

// ---------------------------------------------------------------------------
// Submission briefs (mocked editor - never a live provider write)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn brief_seed_builds_exact_editor_form() {
    let rig = Rig::new();
    rig.discogs.insert_release(discogs_release());
    let release = discogs_release();
    rig.musicbrainz.insert_resolution(
        release.canonical_master_url.as_deref().unwrap(),
        UrlRelation::ReleaseGroup,
        MusicBrainzUrlResolution {
            resource_url: release.canonical_master_url.clone().unwrap(),
            release_mbids: Vec::new(),
            release_group_mbids: vec![MBID_GROUP.to_string()],
        },
    );
    let ready = to_ready(&rig).await;
    let selected = rig
        .service
        .select_discogs(&ready.id, "12345", ready.row_revision, ACTOR)
        .await
        .unwrap();
    let mut draft = selected.draft.clone();
    draft.country = entered("UK");
    draft.label = entered("Test Label");
    draft.catalogue_number = entered("TL-001");
    draft.barcode = entered("0123456789012");
    draft.packaging = entered("Jewel Case");
    draft.media[0].format = entered("CD");
    draft.media[0].tracks[1].artist_name = entered("Guest Singer");
    let edited = rig
        .service
        .update(&selected.id, selected.row_revision, &draft, ACTOR)
        .await
        .unwrap();
    let checked = rig
        .service
        .check_duplicates(&edited.id, edited.row_revision, ACTOR, false)
        .await
        .unwrap();
    let seed = rig
        .service
        .create_seed(
            &checked.id,
            checked.row_revision,
            ACTOR,
            "https://needle.example.com/",
        )
        .await
        .unwrap();
    assert_eq!(seed.action_url, MUSICBRAINZ_RELEASE_EDITOR);
    assert_eq!(seed.method, "POST");
    assert_eq!(seed.fields.first().unwrap().name, "name");
    assert_eq!(seed.fields.first().unwrap().value, "Test Album");
    assert_eq!(seed.fields.last().unwrap().name, "redirect_uri");
    assert!(seed.fields.last().unwrap().value.starts_with(
        "https://needle.example.com/api/v3/library/contributions/musicbrainz/callback?token="
    ));
    let value = |name: &str| {
        seed.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.value.clone())
    };
    assert_eq!(value("release_group").as_deref(), Some(MBID_GROUP));
    assert_eq!(value("events.0.date.year").as_deref(), Some("2024"));
    assert_eq!(value("events.0.date.month").as_deref(), Some("3")); // int() strips zero
    assert_eq!(value("events.0.date.day").as_deref(), Some("7"));
    assert_eq!(value("events.0.country").as_deref(), Some("GB")); // UK rewrite
    assert_eq!(value("labels.0.name").as_deref(), Some("Test Label"));
    assert_eq!(value("labels.0.catalog_number").as_deref(), Some("TL-001"));
    assert_eq!(
        value("artist_credit.names.0.mbid").as_deref(),
        Some(MBID_ARTIST)
    );
    assert_eq!(
        value("mediums.0.track.0.length").as_deref(),
        Some("200123") // round(), not floor()
    );
    assert_eq!(
        value("mediums.0.track.1.artist_credit.names.0.name").as_deref(),
        Some("Guest Singer")
    );
    assert!(value("mediums.0.track.0.artist_credit.names.0.name").is_none());
    assert_eq!(value("urls.0.link_type").as_deref(), Some("76"));
    assert_eq!(
        value("urls.0.url").as_deref(),
        Some(release.canonical_release_url.as_str())
    );
    let note = value("edit_note").unwrap();
    assert!(note.contains("Seeded with DroppedNeedle"));
    assert!(note.contains(release.canonical_release_url.as_str()));
    // Persisted snapshot keeps the audit trail but never the tokenized URL.
    let raw = rig.raw(&checked.id).await;
    let snapshot = raw.seed_snapshot_json.clone().unwrap();
    assert!(snapshot.contains("input_revision"));
    assert!(!snapshot.contains("redirect_uri"));
    assert_eq!(seed.contribution_revision, raw.row_revision);
    assert_eq!(rig.live_tokens(), 1);
    let seeded = rig.service.get(&checked.id).await.unwrap();
    assert_eq!(seeded.state, ContributionState::Seeded);
}

/// The whole path through the mocked editor: the draft reaches Ready, a
/// second create returns the open contribution, a clean duplicate check
/// stays Ready and seedable, then the editor's callback and the worker
/// link the album as a manual identity.
#[tokio::test]
async fn brief_full_submission_roundtrip_through_mocked_editor() {
    let rig = Rig::new();
    let created = rig.service.create(ALBUM, ACTOR).await.unwrap();
    assert_eq!(created.state, ContributionState::Draft);
    assert_eq!(created.local_snapshot.media.len(), 1);
    assert_eq!(created.draft.media[0].tracks.len(), 2);
    // Same album, second create returns the still-open contribution.
    let again = rig.service.create(ALBUM, ACTOR).await.unwrap();
    assert_eq!(again.id, created.id);
    let ready = rig
        .service
        .update(&created.id, created.row_revision, &created.draft, ACTOR)
        .await
        .unwrap();
    assert_eq!(ready.state, ContributionState::Ready);
    assert!(ready.validation.is_empty());
    assert!(
        ready
            .next_actions
            .contains(&ContributionNextAction::RunDuplicateCheck)
    );
    // A clean duplicate check stays ready and offers the seed.
    let checked = rig
        .service
        .check_duplicates(&ready.id, ready.row_revision, ACTOR, false)
        .await
        .unwrap();
    assert_eq!(checked.state, ContributionState::Ready);
    assert!(
        checked
            .duplicate_result
            .as_ref()
            .unwrap()
            .candidates
            .is_empty()
    );
    assert!(
        checked
            .next_actions
            .contains(&ContributionNextAction::SeedMusicbrainz)
    );
    let seed = rig
        .service
        .create_seed(
            &checked.id,
            checked.row_revision,
            ACTOR,
            "https://needle.example.com",
        )
        .await
        .unwrap();
    // The curator's browser POSTs to the editor; here the fake takes the form.
    let editor = FakeReleaseEditor::new();
    editor.script_next_mbid(MBID_RELEASE);
    let submission = editor.submit(&seed).unwrap();
    assert_eq!(submission.release_mbid, MBID_RELEASE);
    assert_eq!(editor.submissions().len(), 1);
    assert_eq!(
        submission.redirect_uri,
        seed.fields
            .iter()
            .find(|f| f.name == "redirect_uri")
            .unwrap()
            .value
    );
    assert!(
        submission
            .fields
            .iter()
            .any(|(name, value)| name == "name" && value == "Test Album")
    );
    // The editor redirects back to the callback with token + new MBID.
    let contribution_id = rig
        .service
        .consume_callback(
            Some(&submission.callback_token),
            Some(&submission.release_mbid),
        )
        .await
        .unwrap();
    assert_eq!(contribution_id, checked.id);
    let verifying = rig.service.get(&checked.id).await.unwrap();
    assert_eq!(verifying.state, ContributionState::Verifying);
    assert_eq!(verifying.result_source.as_deref(), Some("callback"));
    assert_eq!(rig.jobs_for(&checked.id).len(), 1);
    // The background worker confirms the release and links the album.
    rig.musicbrainz.insert_verification(
        MBID_RELEASE,
        Ok(Some(verified_release(MBID_RELEASE, MBID_GROUP))),
    );
    let worker = rig.worker();
    let outcome = outcome(worker.run_once().await.unwrap());
    assert_eq!(outcome, Some(VerificationOutcome::Linked));
    let linked = rig.service.get(&checked.id).await.unwrap();
    assert_eq!(linked.state, ContributionState::Linked);
    // Honest lanes: verification reads rode the background lane, bypassing cache.
    let verify_calls = rig.musicbrainz.verify_calls();
    assert_eq!(verify_calls.len(), 1);
    assert_eq!(verify_calls[0].priority, RequestPriority::BackgroundSync);
    assert!(verify_calls[0].bypass_cache);
    assert_eq!(rig.catalog.sweeps(), 1);
    assert_eq!(rig.catalog.identified_calls().len(), 1);
    assert_eq!(
        rig.album_identity(ALBUM),
        Some((
            MBID_RELEASE.to_string(),
            MBID_GROUP.to_string(),
            "manual".to_string()
        ))
    );
}

/// The callback refuses a token of the wrong shape (too short, too long, a
/// space) as invalid and a well-shaped unknown one as expired, refuses a
/// bad release id, and takes a token once.
#[tokio::test]
async fn brief_callback_rejects_bad_and_reused_tokens() {
    let rig = Rig::new();
    let checked = to_checked(&rig).await;
    let seed = rig
        .service
        .create_seed(
            &checked.id,
            checked.row_revision,
            ACTOR,
            "https://needle.example.com",
        )
        .await
        .unwrap();
    let editor = FakeReleaseEditor::new();
    editor.script_next_mbid(MBID_RELEASE);
    let submission = editor.submit(&seed).unwrap();
    let invalid = ContribError::Validation("The MusicBrainz callback token is invalid.".into());
    let unknown = ContribError::Missing("Contribution callback is invalid or expired.".into());
    for (label, token, well_shaped) in [
        ("32 characters", "a".repeat(32), true),
        (
            "every allowed character",
            "aB-_0AZaz09-_aB-_0AZaz09-_aB1234".to_owned(),
            true,
        ),
        ("40 characters", "a".repeat(40), true),
        ("short", "short".to_owned(), false),
        ("129 characters", "a".repeat(129), false),
        (
            "a space",
            "has space in token 01234567890123456789".to_owned(),
            false,
        ),
    ] {
        assert_eq!(valid_callback_token(&token), well_shaped, "{label}");
        let error = rig
            .service
            .consume_callback(Some(&token), Some(MBID_RELEASE))
            .await
            .unwrap_err();
        let expected = if well_shaped { &unknown } else { &invalid };
        assert_eq!(&error, expected, "{label}");
    }
    let error = rig
        .service
        .consume_callback(Some(&submission.callback_token), Some("not-a-mbid"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ContribError::Validation("The MusicBrainz release MBID is invalid.".into())
    );
    rig.service
        .consume_callback(
            Some(&submission.callback_token),
            Some(&submission.release_mbid),
        )
        .await
        .unwrap();
    // Single-use: the same token is dead afterwards.
    let error = rig
        .service
        .consume_callback(
            Some(&submission.callback_token),
            Some(&submission.release_mbid),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ContribError::Missing("Contribution callback is invalid or expired.".into())
    );
}

// ---------------------------------------------------------------------------
// Verification worker briefs
// ---------------------------------------------------------------------------

async fn to_verifying(rig: &Rig) -> ContributionRecord {
    let checked = to_checked(rig).await;
    let seed = rig
        .service
        .create_seed(
            &checked.id,
            checked.row_revision,
            ACTOR,
            "https://needle.example.com",
        )
        .await
        .unwrap();
    let _ = seed;
    let seeded = rig.service.get(&checked.id).await.unwrap();
    rig.service
        .record_manual_result(&seeded.id, MBID_RELEASE, seeded.row_revision, ACTOR, false)
        .await
        .unwrap()
}

#[tokio::test]
async fn brief_worker_retries_with_backoff_then_reviews() {
    let rig = Rig::new();
    let verifying = to_verifying(&rig).await;
    rig.musicbrainz.insert_verification(MBID_RELEASE, Ok(None)); // not propagated yet
    let worker = rig.worker();
    // First failure: 15s backoff (15 * 2^min(1-1, 6)).
    let verdict = worker.run_once().await.unwrap();
    assert_eq!(outcome(verdict), Some(VerificationOutcome::RetryScheduled));
    let jobs = rig.jobs_for(&verifying.id);
    assert_eq!(jobs.len(), 1);
    let (mut not_before, code) = retry(verdict);
    assert_eq!(not_before, NOW + 15.0);
    assert_eq!(code, FAILURE_MB_NOT_PROPAGATED);
    // Nine more scheduled retries, then the window/attempt budget runs out.
    for _ in 0..8 {
        rig.clock.set(millis(not_before));
        let verdict = worker.run_once().await.unwrap();
        assert_eq!(outcome(verdict), Some(VerificationOutcome::RetryScheduled));
        not_before = retry(verdict).0;
    }
    rig.clock.set(millis(not_before));
    let outcome = outcome(worker.run_once().await.unwrap());
    assert_eq!(outcome, Some(VerificationOutcome::NeedsReview));
    let record = rig.service.get(&verifying.id).await.unwrap();
    assert_eq!(record.state, ContributionState::NeedsReview);
    assert_eq!(
        record.next_actions,
        vec![
            ContributionNextAction::RetryVerification,
            ContributionNextAction::Cancel
        ]
    );
    let attempts = rig.attempts();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].reason, FAILURE_MB_NOT_PROPAGATED);
    assert_eq!(attempts[0].candidate_count, 0);
    // Manual retry requeues onto verifying.
    let retried = rig
        .service
        .retry_verification(&record.id, record.row_revision, ACTOR)
        .await
        .unwrap();
    assert_eq!(retried.state, ContributionState::Verifying);
}

/// A verifying contribution whose one worker run hears `answer`.
async fn verify_once(
    answer: Result<Option<MusicBrainzVerifiedRelease>, ProviderFailure>,
) -> (Rig, ContributionRecord, Option<VerificationOutcome>) {
    let rig = Rig::new();
    let verifying = to_verifying(&rig).await;
    rig.musicbrainz.insert_verification(MBID_RELEASE, answer);
    let outcome = outcome(rig.worker().run_once().await.unwrap());
    (rig, verifying, outcome)
}

/// An answer the worker cannot use goes straight to review with its
/// reason: an unmappable payload, another release, and the named release
/// contradicting the album, which writes no identity.
#[tokio::test]
async fn worker_sends_bad_answers_to_review() {
    let (rig, verifying, outcome) = verify_once(Err(ProviderFailure::Unmappable)).await;
    assert_eq!(
        outcome,
        Some(VerificationOutcome::NeedsReview),
        "unmappable payload"
    );
    let jobs = rig.jobs_for(&verifying.id);
    assert_eq!(jobs[0].state, "done", "unmappable payload");
    assert_eq!(
        rig.raw(&verifying.id)
            .await
            .last_verification_failure
            .as_deref(),
        Some(UNMAPPABLE_PROVIDER_PAYLOAD),
        "unmappable payload"
    );
    // No evidence ran on the payload failure: the attempt has no candidate.
    let attempts = rig.attempts();
    assert_eq!(
        attempts[0].reason, UNMAPPABLE_PROVIDER_PAYLOAD,
        "unmappable payload"
    );
    assert_eq!(attempts[0].candidate_count, 0, "unmappable payload");

    let (rig, _verifying, outcome) =
        verify_once(Ok(Some(verified_release(MBID_OTHER, MBID_GROUP)))).await;
    assert_eq!(
        outcome,
        Some(VerificationOutcome::NeedsReview),
        "release mismatch"
    );
    assert_eq!(
        outcome.unwrap().as_str(),
        "needs_review",
        "release mismatch"
    );
    let attempts = rig.attempts();
    assert_eq!(
        attempts[0].reason, FAILURE_RETURNED_RELEASE_MISMATCH,
        "release mismatch"
    );

    // MusicBrainz returns the named release, but it is another album.
    let mut other = verified_release(MBID_RELEASE, MBID_GROUP);
    other.title = "Unrelated Record".to_string();
    other.artist_name = "Somebody Else".to_string();
    let (rig, _verifying, outcome) = verify_once(Ok(Some(other))).await;
    assert_eq!(
        outcome,
        Some(VerificationOutcome::NeedsReview),
        "contradiction"
    );
    let attempts = rig.attempts();
    assert_eq!(attempts[0].state, "needs_review", "contradiction");
    assert_eq!(
        attempts[0].reason, "ATTACHMENT_NAME_MISMATCH",
        "contradiction"
    );
    assert_eq!(attempts[0].candidate_count, 1, "contradiction");
    assert!(rig.album_identity(ALBUM).is_none(), "contradiction");
}

#[tokio::test]
async fn brief_worker_retry_after_floor_and_bogus_drop() {
    let rig = Rig::new();
    let verifying = to_verifying(&rig).await;
    rig.musicbrainz.insert_verification(
        MBID_RELEASE,
        Err(ProviderFailure::Unavailable {
            retry_after_seconds: Some(120.0),
        }),
    );
    let verdict = rig.worker().run_once().await.unwrap();
    assert_eq!(outcome(verdict), Some(VerificationOutcome::RetryScheduled));
    assert_eq!(retry(verdict).0, NOW + 120.0);
    assert_eq!(rig.jobs_for(&verifying.id).len(), 1);
    // A bogus retry-after (NaN) is dropped, not clamped: plain 15s backoff.
    rig.musicbrainz.insert_verification(
        MBID_RELEASE,
        Err(ProviderFailure::Unavailable {
            retry_after_seconds: Some(f64::NAN),
        }),
    );
    rig.clock.set(millis(NOW + 120.0));
    let worker = rig.worker();
    // Drain the queued job from the first part, then re-run: attempt 2 -> 30s.
    let verdict = worker.run_once().await.unwrap();
    assert_eq!(outcome(verdict), Some(VerificationOutcome::RetryScheduled));
    assert_eq!(retry(verdict).0, NOW + 120.0 + 30.0);
}

/// A claimed job whose contribution was cancelled since does nothing,
/// and the cancel took its job away. Lease recovery is the jobs module's,
/// covered by its own suite.
#[tokio::test]
async fn brief_worker_skips_non_verifying() {
    let rig = Rig::new();
    let verifying = to_verifying(&rig).await;
    let worker = rig.worker();
    // Claim out-of-band, then cancel the contribution: the job no longer applies.
    let queue = rig.store.queue().clone();
    let claimed = {
        let queue = queue.clone();
        rig.handle
            .write(Lane::Background, "test.claim", move |tx| {
                queue.claim_in(tx, &SPEC)
            })
            .await
            .unwrap()
            .unwrap()
    };
    let record = rig.service.get(&verifying.id).await.unwrap();
    rig.service
        .cancel(&record.id, record.row_revision, ACTOR)
        .await
        .unwrap();
    // Fresh worker run finds no queued job (cancel retired it).
    assert!(worker.run_once().await.unwrap().is_none());
    assert!(rig.jobs_for(&verifying.id).is_empty());
    let lease = claimed.lease.clone();
    let claim = Claim {
        contribution_id: claimed.key.clone(),
        attempt: claimed.attempt,
        complete: Arc::new(move |tx| queue.complete(tx, &lease)),
    };
    let verdict = worker.run_claimed(&claim, rig.now()).await.unwrap();
    assert_eq!(verdict.outcome, VerificationOutcome::NoLongerVerifying);
    assert_eq!(verdict.job, Outcome::Done);
}

// ---------------------------------------------------------------------------
// Pure-rule briefs
// ---------------------------------------------------------------------------

/// What a curator pastes for a Discogs or MusicBrainz release: the id it
/// names, or the message that says what to enter.
#[test]
fn release_ids_parse_or_refuse() {
    type Parser = fn(&str) -> Result<String, String>;
    let discogs: Parser =
        |input| parse_discogs_release_id(input).map_err(|error| error.message().to_owned());
    let musicbrainz: Parser =
        |input| parse_musicbrainz_release_id(input).map_err(|error| error.message().to_owned());
    const NOT_MASTER: &str = "Enter an exact Discogs release URL, not a master URL.";
    const DISCOGS_INVALID: &str = "Enter a valid Discogs release URL or numeric ID.";
    const MB_INVALID: &str = "Enter a MusicBrainz release MBID or release URL.";
    // Uppercase MBIDs normalize to lowercase (v2 UUID round-trip).
    let uppercase = MBID_RELEASE.to_uppercase();
    let cases: [(Parser, &str, Result<&str, &str>); 14] = [
        (discogs, "12345", Ok("12345")),
        (discogs, "  007 ", Ok("7")),
        (
            discogs,
            "https://www.discogs.com/release/12345-Artist-Title/",
            Ok("12345"),
        ),
        (discogs, "https://discogs.com/master/999", Err(NOT_MASTER)),
        (discogs, "https://discogs.com/release/0123", Err(NOT_MASTER)),
        (
            discogs,
            "http://discogs.com/release/1",
            Err(DISCOGS_INVALID),
        ),
        (
            discogs,
            "https://discogs.com/release/1?x=1",
            Err(DISCOGS_INVALID),
        ),
        (
            discogs,
            "https://discogs.com:443/release/1",
            Err(DISCOGS_INVALID),
        ),
        (
            musicbrainz,
            " 11111111-1111-4111-8111-111111111111 ",
            Ok(MBID_RELEASE),
        ),
        (
            musicbrainz,
            "HTTPS://musicbrainz.org/release/11111111-1111-4111-8111-111111111111",
            Err(MB_INVALID),
        ),
        (
            musicbrainz,
            "https://musicbrainz.org/release/11111111-1111-4111-8111-111111111111/",
            Ok(MBID_RELEASE),
        ),
        (
            musicbrainz,
            "https://musicbrainz.org/release/11111111-1111-4111-8111-111111111111?x=1",
            Err(MB_INVALID),
        ),
        (musicbrainz, "not-a-mbid", Err(MB_INVALID)),
        (musicbrainz, uppercase.as_str(), Ok(MBID_RELEASE)),
    ];
    for (parse, input, expected) in cases {
        assert_eq!(
            parse(input),
            expected.map(str::to_owned).map_err(str::to_owned),
            "{input}"
        );
    }
}

/// Track alignment against a Discogs release, and the difflib ratio it
/// reads, pinned against CPython difflib (an independent oracle).
#[test]
fn tracks_align_like_v2() {
    assert_eq!(sequence_matcher_ratio("", ""), 1.0);
    assert_eq!(sequence_matcher_ratio("abc", ""), 0.0);
    assert_eq!(sequence_matcher_ratio("abc", "abc"), 1.0);
    assert!((sequence_matcher_ratio("abcd", "abce") - 0.75).abs() < 1e-9);
    // Pinned against CPython difflib (independent oracle, not this port).
    assert!(
        (sequence_matcher_ratio("First Song", "First Song!") - 0.9523809523809523).abs() < 1e-9
    );
    assert!((sequence_matcher_ratio("kitten", "sitting") - 0.6153846153846154).abs() < 1e-9);
    assert!((sequence_matcher_ratio("song a", "second song") - 0.47058823529411764).abs() < 1e-9);
    assert_eq!(
        sequence_matcher_ratio("kitten", "sitting"),
        sequence_matcher_ratio("sitting", "kitten")
    );

    let rig_snapshot = LocalReleaseSnapshot {
        schema_version: 1,
        local_album_id: ALBUM.to_string(),
        local_artist_id: ARTIST.to_string(),
        album_row_revision: 7,
        input_revision: "rev".to_string(),
        title: "Test Album".to_string(),
        album_artist_name: "Test Artist".to_string(),
        artist_kind: "person".to_string(),
        musicbrainz_artist_id: None,
        musicbrainz_release_group_id: None,
        musicbrainz_release_id: None,
        release_date: None,
        year: None,
        is_compilation: false,
        captured_at: NOW,
        media: vec![ReleaseMediumSnapshot {
            position: 1,
            title: None,
            tracks: vec![
                ReleaseTrackSnapshot {
                    local_track_id: "t1".to_string(),
                    disc_number: 1,
                    track_number: 1,
                    title: "First Song".to_string(),
                    artist_name: None,
                    duration_seconds: Some(200.0),
                    duration_reliable: true,
                },
                ReleaseTrackSnapshot {
                    local_track_id: "t2".to_string(),
                    disc_number: 1,
                    track_number: 9,
                    title: "Something Entirely Different Here".to_string(),
                    artist_name: None,
                    duration_seconds: None,
                    duration_reliable: false,
                },
            ],
        }],
    };
    let release = discogs_release();
    let alignments = align_tracks(&rig_snapshot, &release);
    assert_eq!(alignments.len(), 2);
    assert_eq!(alignments[0].classification, AlignmentClassification::Exact);
    assert_eq!(alignments[0].provider_position.as_deref(), Some("A1"));
    // Wrong position contest + unrelated title + no duration: unmatched.
    assert_eq!(
        alignments[1].classification,
        AlignmentClassification::Unmatched
    );
    assert!(alignments[1].provider_position.is_none());
}

#[tokio::test]
async fn get_contribution_requires_curator_and_trusted_origin() {
    use axum::http::StatusCode;
    use droppedneedle_kernel::config::TrustedProxies;
    use droppedneedle_kernel::runtime_config::sections::PublicAddress;
    use serde_json::json;

    async fn seed_ready_contribution(app: &crate::common::TestApp, admin: &str) -> (String, i64) {
        app.seed(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('artist-1', 'Test Artist', 'test artist', 'person', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_id, year, grouping_source, created_at, updated_at) \
             VALUES ('album-1', 'music', 'k', 'Test Album', 'test album', 'Test Artist', \
             'artist-1', 2024, 'automatic', 1, 1);",
        )
        .await;
        for (id, number, title) in [("t1", 1, "First Song"), ("t2", 2, "Second Song")] {
            app.seed_with(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, tag_revision, title, \
                 title_folded, artist_name, album_title, album_title_folded, track_number, \
                 duration_seconds, file_format, ingest_source, imported_at, membership_source) \
                 VALUES (?1, 'album-1', 'music', ?2, ?2, ?1, 1, 1, ?1, ?1, ?3, lower(?3), \
                 'Test Artist', 'Test Album', 'test album', ?4, 200.0, 'flac', 'scan', 1, \
                 'automatic')",
                params![id, format!("album/{id}.flac"), title, number],
            )
            .await;
        }
        let headers = [("authorization", admin)];
        let (status, created) = app
            .call(
                "POST",
                "/api/v3/library/albums/album-1/contributions",
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let (status, ready) = app
            .call(
                "PUT",
                &format!("/api/v3/library/contributions/{id}/draft"),
                &headers,
                Some(json!({
                    "expected_row_revision": created["row_revision"],
                    "draft": created["draft"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{ready}");
        let (status, checked) = app
            .call(
                "POST",
                &format!("/api/v3/library/contributions/{id}/musicbrainz/duplicates"),
                &headers,
                Some(json!({ "expected_row_revision": ready["row_revision"] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{checked}");
        (id, checked["row_revision"].as_i64().unwrap())
    }

    fn seed_redirect_uri(seed: &serde_json::Value) -> String {
        seed["fields"]
            .as_array()
            .expect("seed fields")
            .iter()
            .find(|field| field["name"] == json!("redirect_uri"))
            .and_then(|field| field["value"].as_str())
            .expect("redirect_uri")
            .to_owned()
    }

    // 1. Default app (no trusted proxies): plain User gets 403 on GET contribution,
    //    Curator gets 200, and spoofed Origin / X-Forwarded-Host headers are ignored.
    let mut outbound = crate::common::closed_outbound();
    outbound.contribution_providers =
        droppedneedle::bootstrap::Port::given(contrib::ContribProviders {
            discogs: Arc::new(ScriptedDiscogs::new()),
            musicbrainz: Arc::new(ScriptedMusicBrainz::new()),
        });
    let app = crate::common::TestApp::start_hooked_configured(
        "contrib-posture-origin",
        outbound,
        |mut config| {
            config.trusted_proxies = TrustedProxies::parse("").unwrap();
            config
        },
    )
    .await;
    let admin = app.login_admin().await;
    let plain_user = app.login_user("plain-reader").await.authorization;
    let curator_account = app.login_user("curator-reader").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", curator_account.user_id),
            &[("authorization", admin.as_str())],
            Some(json!({ "role": "trusted" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let curator = curator_account.authorization;
    let (id, rev) = seed_ready_contribution(&app, &admin).await;

    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/contributions/{id}"),
            &[("authorization", plain_user.as_str())],
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "plain user must not read contributions: {body}"
    );
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/contributions/{id}"),
            &[("authorization", curator.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Spoofed Origin and untrusted X-Forwarded-* must be ignored in favor of Host (test.local).
    let (status, seed) = app
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/seed"),
            &[
                ("authorization", admin.as_str()),
                ("origin", "https://evil.test"),
                ("x-forwarded-host", "evil.test"),
                ("x-forwarded-proto", "https"),
            ],
            Some(json!({ "expected_row_revision": rev })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{seed}");
    let redirect = seed_redirect_uri(&seed);
    assert!(
        redirect.starts_with(
            "http://test.local/api/v3/library/contributions/musicbrainz/callback?token="
        ),
        "expected direct Host origin, got: {redirect}"
    );

    // Configured PublicAddress upgrades http://test.local -> https://test.local when unambiguous.
    app.state()
        .settings
        .service()
        .save(PublicAddress {
            origins: vec!["https://test.local".to_owned()],
        })
        .await
        .expect("public address saves");
    let (_, refreshed) = app
        .call(
            "GET",
            &format!("/api/v3/library/contributions/{id}"),
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    let rev = refreshed["row_revision"].as_i64().unwrap();
    let (status, seed_https) = app
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/seed"),
            &[("authorization", admin.as_str())],
            Some(json!({ "expected_row_revision": rev })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{seed_https}");
    let redirect_https = seed_redirect_uri(&seed_https);
    assert!(
        redirect_https.starts_with(
            "https://test.local/api/v3/library/contributions/musicbrainz/callback?token="
        ),
        "expected PublicAddress HTTPS upgrade, got: {redirect_https}"
    );
    app.stop().await;

    // 2. Trusted proxy app: honors X-Forwarded-Host + X-Forwarded-Proto from trusted peer.
    let mut outbound = crate::common::closed_outbound();
    outbound.contribution_providers =
        droppedneedle::bootstrap::Port::given(contrib::ContribProviders {
            discogs: Arc::new(ScriptedDiscogs::new()),
            musicbrainz: Arc::new(ScriptedMusicBrainz::new()),
        });
    let proxied = crate::common::TestApp::start_hooked_configured(
        "contrib-trusted-proxy",
        outbound,
        |mut config| {
            config.trusted_proxies = TrustedProxies::parse("127.0.0.1/32").unwrap();
            config
        },
    )
    .await;
    let admin = proxied.login_admin().await;
    let (id, rev) = seed_ready_contribution(&proxied, &admin).await;
    let (status, seed_proxied) = proxied
        .call(
            "POST",
            &format!("/api/v3/library/contributions/{id}/musicbrainz/seed"),
            &[
                ("authorization", admin.as_str()),
                ("origin", "https://evil.test"),
                ("x-forwarded-host", "music.example"),
                ("x-forwarded-proto", "https"),
            ],
            Some(json!({ "expected_row_revision": rev })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{seed_proxied}");
    let redirect_proxied = seed_redirect_uri(&seed_proxied);
    assert!(
        redirect_proxied.starts_with(
            "https://music.example/api/v3/library/contributions/musicbrainz/callback?token="
        ),
        "expected trusted forwarded origin, got: {redirect_proxied}"
    );
    proxied.stop().await;
}

/// Slow MusicBrainz backlogs past the default 10-minute job timeout complete
/// under `SPEC`'s generous `run_timeout`, and a permanently hung verification
/// transitions the draft cleanly to retry/review instead of stranding
/// `verifying`.
#[tokio::test(start_paused = true)]
async fn worker_timeout_does_not_strand_verifying() {
    use std::time::Duration;

    use contrib::worker::MAX_AUTOMATIC_WINDOW_SECONDS;
    use droppedneedle_kernel::jobs::queue::{Handlers, start_runners};
    use droppedneedle_kernel::jobs::{CancellationToken, Supervisor};

    // Shutdown waits for the runner to settle its job back through the
    // writer thread. Paused time auto-advances to the shutdown deadline while
    // the runtime waits on that cross-thread reply, aborting the runner with
    // the job still running; let real time pass during the grace.
    async fn shutdown(supervisor: &Supervisor) {
        tokio::time::resume();
        supervisor.shutdown(Duration::from_secs(5)).await;
        tokio::time::pause();
    }

    struct DelayedMusicBrainz {
        delay: Duration,
        answer: Option<MusicBrainzVerifiedRelease>,
        started: Arc<tokio::sync::Notify>,
    }

    impl MusicBrainzContrib for DelayedMusicBrainz {
        fn get_release_for_verification<'a>(
            &'a self,
            _release_mbid: &'a str,
            _priority: RequestPriority,
            _bypass_cache: bool,
        ) -> BoxFuture<'a, Result<Option<MusicBrainzVerifiedRelease>, ProviderFailure>> {
            let delay = self.delay;
            let answer = self.answer.clone();
            let started = Arc::clone(&self.started);
            Box::pin(async move {
                started.notify_one();
                if delay == Duration::MAX {
                    std::future::pending::<()>().await;
                } else {
                    tokio::time::sleep(delay).await;
                }
                Ok(answer)
            })
        }

        fn resolve_url<'a>(
            &'a self,
            _url: &'a str,
            _relation: UrlRelation,
            _priority: RequestPriority,
            _bypass_cache: bool,
        ) -> BoxFuture<'a, Result<MusicBrainzUrlResolution, ContribError>> {
            Box::pin(async { Ok(MusicBrainzUrlResolution::default()) })
        }

        fn search_duplicate_releases<'a>(
            &'a self,
            _facts: &'a DuplicateSearchFacts,
            _limit: usize,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Vec<MusicBrainzVerifiedRelease>, ContribError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    // 1. Slow 12-minute MusicBrainz response succeeds under SPEC's generous
    //    run_timeout instead of getting hard-aborted at the 10-minute default.
    let slow_rig = Rig::new();
    let slow_verifying = to_verifying(&slow_rig).await;
    let slow_started = Arc::new(tokio::sync::Notify::new());
    let slow_worker = Arc::new(VerificationWorker::new(
        slow_rig.service.clone(),
        Arc::new(DelayedMusicBrainz {
            delay: Duration::from_secs(12 * 60),
            answer: Some(verified_release(MBID_RELEASE, MBID_GROUP)),
            started: Arc::clone(&slow_started),
        }),
    ));
    let supervisor = Supervisor::new(Arc::new(slow_rig.clock.clone()), CancellationToken::new());
    start_runners(
        slow_rig.store.queue(),
        &supervisor,
        Handlers::default().with(SPEC, slow_worker.handler()),
    )
    .expect("runner starts");
    slow_started.notified().await;
    for _ in 0..20 {
        tokio::time::advance(Duration::from_secs(60)).await;
        let state = slow_rig
            .service
            .get(&slow_verifying.id)
            .await
            .unwrap()
            .state;
        if state != ContributionState::Verifying {
            break;
        }
    }
    for _ in 0..64 {
        let state = slow_rig
            .service
            .get(&slow_verifying.id)
            .await
            .unwrap()
            .state;
        if state != ContributionState::Verifying {
            break;
        }
        tokio::task::yield_now().await;
    }
    shutdown(&supervisor).await;
    let slow_done = slow_rig.service.get(&slow_verifying.id).await.unwrap();
    assert_eq!(
        slow_done.state,
        ContributionState::Linked,
        "12-minute slow MB backlog must finish under SPEC's generous run_timeout"
    );

    // 2. Routine supervisor shutdown cancellation must leave the draft in
    //    Verifying and return the job as Outcome::Busy without spending an
    //    attempt or forcing NeedsReview (even past MAX_AUTOMATIC_WINDOW_SECONDS).
    let shutdown_rig = Rig::new();
    let shutdown_verifying = to_verifying(&shutdown_rig).await;
    shutdown_rig
        .clock
        .set(millis(NOW + MAX_AUTOMATIC_WINDOW_SECONDS + 60.0));
    let shutdown_started = Arc::new(tokio::sync::Notify::new());
    let shutdown_worker = Arc::new(VerificationWorker::new(
        shutdown_rig.service.clone(),
        Arc::new(DelayedMusicBrainz {
            delay: Duration::MAX,
            answer: None,
            started: Arc::clone(&shutdown_started),
        }),
    ));
    let supervisor = Supervisor::new(
        Arc::new(shutdown_rig.clock.clone()),
        CancellationToken::new(),
    );
    start_runners(
        shutdown_rig.store.queue(),
        &supervisor,
        Handlers::default().with(SPEC, shutdown_worker.handler()),
    )
    .expect("runner starts");
    shutdown_started.notified().await;
    shutdown(&supervisor).await;
    let shutdown_after = shutdown_rig
        .service
        .get(&shutdown_verifying.id)
        .await
        .unwrap();
    assert_eq!(
        shutdown_after.state,
        ContributionState::Verifying,
        "supervisor shutdown must not mutate a verifying draft to NeedsReview"
    );
    assert!(
        shutdown_after.review_reason.is_none(),
        "supervisor shutdown must not attach a failure review reason"
    );
    let (shutdown_job_state, shutdown_attempts): (String, i64) = shutdown_rig
        .db
        .query_row(
            "SELECT state, attempts FROM durable_jobs \
             WHERE kind = ?1 AND idempotency_key = ?2 ORDER BY id DESC LIMIT 1",
            params![VERIFY.name(), &shutdown_verifying.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(shutdown_job_state, "queued");
    assert_eq!(
        shutdown_attempts, 0,
        "shutdown cancellation must return Outcome::Busy without spending an attempt"
    );

    // 3. A fetch timeout inside MAX_AUTOMATIC_WINDOW_SECONDS must schedule the
    //    retry strictly in the future relative to post-timeout time (never in
    //    the past from a stale pre-fetch timestamp).
    let retry_rig = Rig::new();
    let retry_verifying = to_verifying(&retry_rig).await;
    let retry_started = Arc::new(tokio::sync::Notify::new());
    let retry_worker = Arc::new(VerificationWorker::new(
        retry_rig.service.clone(),
        Arc::new(DelayedMusicBrainz {
            delay: Duration::MAX,
            answer: None,
            started: Arc::clone(&retry_started),
        }),
    ));
    let supervisor = Supervisor::new(Arc::new(retry_rig.clock.clone()), CancellationToken::new());
    start_runners(
        retry_rig.store.queue(),
        &supervisor,
        Handlers::default().with(SPEC, retry_worker.handler()),
    )
    .expect("runner starts");
    retry_started.notified().await;
    let timeout_secs = contrib::worker::VERIFICATION_FETCH_TIMEOUT.as_secs();
    let post_timeout_ms = millis(NOW + timeout_secs as f64);
    let step_secs = 20u64;
    for _ in 0..(timeout_secs / step_secs) {
        retry_rig.clock.advance((step_secs * 1_000) as i64);
        tokio::time::advance(Duration::from_secs(step_secs)).await;
    }
    for _ in 0..60 {
        let (state, attempts): (String, i64) = retry_rig
            .db
            .query_row(
                "SELECT state, attempts FROM durable_jobs \
                 WHERE kind = ?1 AND idempotency_key = ?2 ORDER BY id DESC LIMIT 1",
                params![VERIFY.name(), &retry_verifying.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        if state == "queued" && attempts >= 1 {
            break;
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    shutdown(&supervisor).await;
    let retry_after = retry_rig.service.get(&retry_verifying.id).await.unwrap();
    assert_eq!(
        retry_after.state,
        ContributionState::Verifying,
        "in-window fetch timeout must stay Verifying for retry"
    );
    let (retry_state, retry_attempts, retry_error, retry_not_before): (
        String,
        i64,
        Option<String>,
        i64,
    ) = retry_rig
        .db
        .query_row(
            "SELECT state, attempts, last_error, not_before_at FROM durable_jobs \
             WHERE kind = ?1 AND idempotency_key = ?2 ORDER BY id DESC LIMIT 1",
            params![VERIFY.name(), &retry_verifying.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(retry_state, "queued");
    assert_eq!(retry_attempts, 1);
    assert_eq!(retry_error.as_deref(), Some(FAILURE_MB_UNAVAILABLE));
    assert!(
        retry_not_before > post_timeout_ms,
        "retry due time ({retry_not_before}) must be strictly after post-timeout time ({post_timeout_ms})"
    );

    // 4. Permanently hung MusicBrainz call past the automatic window must
    //    transition the draft cleanly to NeedsReview instead of stranding
    //    Verifying when the fetch times out.
    let hung_rig = Rig::new();
    let hung_verifying = to_verifying(&hung_rig).await;
    hung_rig
        .clock
        .set(millis(NOW + MAX_AUTOMATIC_WINDOW_SECONDS + 60.0));
    let hung_started = Arc::new(tokio::sync::Notify::new());
    let hung_worker = Arc::new(VerificationWorker::new(
        hung_rig.service.clone(),
        Arc::new(DelayedMusicBrainz {
            delay: Duration::MAX,
            answer: None,
            started: Arc::clone(&hung_started),
        }),
    ));
    let supervisor = Supervisor::new(Arc::new(hung_rig.clock.clone()), CancellationToken::new());
    start_runners(
        hung_rig.store.queue(),
        &supervisor,
        Handlers::default().with(SPEC, hung_worker.handler()),
    )
    .expect("runner starts");
    hung_started.notified().await;
    for _ in 0..35 {
        tokio::time::advance(Duration::from_secs(60)).await;
        let state = hung_rig
            .service
            .get(&hung_verifying.id)
            .await
            .unwrap()
            .state;
        if state != ContributionState::Verifying {
            break;
        }
    }
    for _ in 0..64 {
        let state = hung_rig
            .service
            .get(&hung_verifying.id)
            .await
            .unwrap()
            .state;
        if state != ContributionState::Verifying {
            break;
        }
        tokio::task::yield_now().await;
    }
    shutdown(&supervisor).await;
    let hung_done = hung_rig.service.get(&hung_verifying.id).await.unwrap();
    assert_eq!(
        hung_done.state,
        ContributionState::NeedsReview,
        "timed-out verification must transition cleanly to NeedsReview instead of stranding Verifying"
    );
    assert_eq!(
        hung_done
            .review_reason
            .as_ref()
            .map(|reason| reason.code.as_str()),
        Some(FAILURE_MB_UNAVAILABLE)
    );
}
