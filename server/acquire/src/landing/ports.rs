//! What the landing needs from the library, as one port.
//!
//! The landing decides; the library looks releases up, knows what it
//! already holds, and publishes. Production binds this to the library
//! bundle (MusicBrainz through the identify release source, the catalog,
//! and the staged publisher); tests bind a scripted fake.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_library::identify::sources::{
    AcoustIdKeyState, HeardAudio, HeardFiles, HeardFilesDetailed, HeardFilesFull, ReleaseHit,
    SourceError, StopCheck,
};
use droppedneedle_library::loudness::{LoudnessError, LoudnessOutcome, MeasuredTrackSummary};
use droppedneedle_library::matching::Release;
use droppedneedle_library::tags::forensics::{
    FlacMd5Status, LandingAnalysis, LandingAnalysisOptions, analyse_for_landing,
};
use droppedneedle_library::tags::loudness::Unanalysed;
use droppedneedle_library::tags::{Fingerprint, TrackFile};
use droppedneedle_providers::RequestPriority;

/// One live accepted library album matching a loose-song chunk's AcoustID
/// releases or recordings, loaded from local SQLite before any MusicBrainz call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedAlbumHit {
    /// Sealed release MBID, lowercase.
    pub release_mbid: String,
    /// Release-group MBID, lowercase.
    pub release_group_mbid: String,
    /// Manual (person/legacy choice) vs automatic best fit.
    pub basis: crate::edition::EditionBasis,
}

/// Tracks the library already holds for one release group.
#[derive(Debug, Clone, Default)]
pub struct OwnedTracks {
    /// Release-track MBIDs (lowercase).
    pub release_tracks: HashSet<String>,
    /// Recording MBIDs (lowercase).
    pub recordings: HashSet<String>,
}

pub use droppedneedle_library::import::ExtraSource as ExtraFile;
pub use droppedneedle_library::import::LocalOnlyAlbum;

/// One landed file to publish, and the release track it is.
#[derive(Debug, Clone)]
pub struct ImportFile {
    pub path: PathBuf,
    /// Index into [`ImportRequest::release`]'s tracks.
    pub track: usize,
    /// Library tracks it replaces. Their files go to the recycle bin in
    /// the same publish, and only if this file is placed.
    pub replaces: Vec<String>,
    /// A song's file from another edition of its album
    /// ([`droppedneedle_library::import::ImportSource::set_aside`]).
    pub set_aside: bool,
}

pub use droppedneedle_library::import::ImportOrigin;

/// A library file holding a track an upgrade may replace.
#[derive(Debug, Clone)]
pub struct OwnedCopy {
    pub track_id: String,
    /// The album it sits in, and the release that album's identity names
    /// (empty when it names none).
    pub album_id: String,
    pub release_mbid: String,
    /// Quality tier of the file (see [`super::quality::tier_for`]).
    pub tier: &'static str,
    /// Automatic work leaves it where it is: its album carries a match flag
    /// tagging would refuse, or its files' tags disagree.
    pub replace_refused: bool,
    /// Cached v3 dynamic range score for the current file revision, when measured.
    pub dr_score: Option<f64>,
    /// Current-revision loudness outcome, if already measured or unmeasurable.
    pub loudness_outcome: Option<LoudnessOutcome>,
    /// Current-revision FLAC STREAMINFO MD5 verification status, when measured.
    pub flac_md5_status: Option<FlacMd5Status>,
    /// True when the stored measurement row is already at v3+ for this revision.
    pub has_v3_forensics: bool,
}

/// A library track a landed file may replace as another version of a
/// release track, as the catalog has it now.
#[derive(Debug, Clone)]
pub struct VersionRow {
    /// It is on the planned copy (followed to the album it was merged
    /// into), and that copy still names the planned release.
    pub on_planned: bool,
    /// `indexed`, `missing` or `excluded`.
    pub availability: String,
    /// Already an alias of another track.
    pub alias: bool,
    /// Mapped to a track of the release being landed.
    pub on_release: bool,
    /// The app leaves its album's files as they are
    /// ([`crate::edition::copy_is_held`]).
    pub held: bool,
    /// Automatic work leaves it where it is: its album carries a match flag
    /// tagging would refuse.
    pub replace_refused: bool,
    /// Quality tier from the format, bit rate and depth on its row, which
    /// stay after its file is gone.
    pub tier: &'static str,
    /// Cached v3 dynamic range score for the current file revision, when measured.
    pub dr_score: Option<f64>,
    /// Current-revision loudness outcome, if already measured or unmeasurable.
    pub loudness_outcome: Option<LoudnessOutcome>,
    /// Current-revision FLAC STREAMINFO MD5 verification status, when measured.
    pub flac_md5_status: Option<FlacMd5Status>,
    /// True when the stored measurement row is already at v3+ for this revision.
    pub has_v3_forensics: bool,
}

/// A verified download to publish into the library.
#[derive(Debug, Clone)]
pub struct ImportRequest {
    /// The download task, or the drop item, the files came from.
    pub task_id: String,
    pub origin: ImportOrigin,
    /// Name of the hidden staging folder, when it must differ from the
    /// task id (a held file imported while its task may land again).
    pub staging: Option<String>,
    /// The client's downloads folders (real paths) a download's files are
    /// read beneath, never through a link below them. `None` for files in
    /// the app's own folders, read by path.
    pub read_beneath: Option<Vec<PathBuf>>,
    /// The matched release; files are tagged from it.
    pub release: Release,
    /// The library album the files were fetched for, which they join.
    pub join: Option<droppedneedle_library::import::ImportJoin>,
    pub files: Vec<ImportFile>,
    /// Files filed with the album that are none of its tracks; their
    /// request indexes follow `files`.
    pub extras: Vec<ExtraFile>,
    /// The user the removal of replaced tracks is recorded for; `None` for
    /// work that belongs to no user.
    pub actor: Option<String>,
    /// The people whose libraries the album joins once the files land: an
    /// upload's uploader, or whoever a held import is for. A download's
    /// requesters land when its task settles.
    pub holders: Vec<droppedneedle_library::holdings::Holder>,
    /// Files that came with the album and are none of its music; the
    /// library files those its patterns name beside the music.
    pub sidecars: Vec<droppedneedle_library::import::SidecarSource>,
    /// Require the import to rewrite tags on disk, failing with
    /// [`ImportFailure::ReadOnlyTags`] when tag writing is disabled, the
    /// format is not writable, or the destination keeps its own tags.
    pub require_tag_write: bool,
}

/// What the library did with an import.
#[derive(Debug, Clone, Default)]
pub struct ImportReceipt {
    /// The publisher bundle that placed the files.
    pub bundle_id: String,
    /// The library album the files joined.
    pub album_id: String,
    /// Where each imported file now lives.
    pub paths: Vec<PathBuf>,
    /// Request files the library did not take, by index, with the
    /// reason: two files bound for one destination, or a destination
    /// already occupied. They are held; the rest imported.
    pub skipped: Vec<(usize, String)>,
    /// Request files not taken because a library track they replace could
    /// not be moved to the recycle bin, by index, with the reason. Their
    /// old copies stay.
    pub blocked: Vec<(usize, String)>,
    /// Of `paths`, the files placed in a folder that keeps its own tags:
    /// their tags are as they came.
    pub tags_kept: usize,
}

/// Why an import did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportFailure {
    /// Our side cannot take files now (no usable root, disk, a publish
    /// already waiting on recovery). The download stays for a reimport.
    LocalFault(String),
    /// A file already sits where the import would go and the catalog
    /// cannot prove it is this track: hold for a person.
    Occupied(String),
    /// The album the files join changed under the import. Nothing landed:
    /// plan it again.
    LibraryChanged(String),
    /// The library's import naming script gave no usable path for a file.
    /// The download stays for a reimport once the script is fixed.
    NamingScript(String),
    /// The library folder the files go to is not there (the folder). The
    /// download waits until it is back.
    FolderMissing(String),
    /// The library-wide switch is off. The download waits until it is on.
    LibraryOff,
    /// The database was busy, so no import finished. The import runs again
    /// later and spends no try.
    Busy(String),
    /// A local-only album the library already has: the sentence says which
    /// album. Nothing landed.
    AlreadyInLibrary(String),
    /// The tag writer refused a file whose tags use a feature it cannot
    /// preserve safely. Treated as [`crate::reason::Reason::TagsUnsupported`]:
    /// files stay on disk for reimport and the source is not blocklisted.
    TagRefused(String),
    /// Retagging was required, but tag writing is off, the format is not
    /// writable, or the destination folder keeps its own tags
    /// (`EffectivePolicy::LocalMetadata`).
    ReadOnlyTags(String),
}

/// Why reading the publish journal for an import's staging folder failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalReadError {
    /// The database was too busy to answer; try again briefly.
    #[error("publish journal busy: {0}")]
    Busy(String),
    /// The publish journal could not be read.
    #[error("publish journal unreadable: {0}")]
    Failed(String),
}

/// Confinement root(s) used when opening landed audio files for forensic
/// analysis. Missing or empty roots always fail closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForensicConfinement {
    /// Canonical real folders (client downloads folders or the import folder):
    /// no symlink is followed anywhere, including in the root prefix.
    Real(Vec<PathBuf>),
    /// App-owned folder (`held` or `drop`): the folder itself may sit under
    /// a symlinked data directory, while every component below it refuses
    /// symlinks (`O_NOFOLLOW`).
    AppOwned(PathBuf),
}

/// The library as the landing sees it. MusicBrainz is asked at the
/// caller's `priority`: user priority when a person waits on the answer,
/// background for the landing and other work nobody watches.
pub trait LandingLibrary: Send + Sync {
    /// Releases matching an album title and (unless blank) an artist.
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>>;

    /// One release with its tracklist.
    fn release<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<Release>, SourceError>>;

    /// The id a recording MBID resolves to after merges; `None` when
    /// MusicBrainz has no such recording.
    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>>;

    /// The edition chosen for the library's copy of a release group, if
    /// any: a manual identity, else the edition pin, else the best fit
    /// ([`crate::edition::chosen_edition`], the same answer
    /// acquisition fetched by). The landing honours it over the edition
    /// the request carried, and waits while it does not read.
    fn chosen_edition<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>>;

    /// Like [`Self::chosen_edition`], also reporting whether the edition was
    /// chosen manually by a person or automatically as best fit.
    fn chosen_edition_with_basis<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<crate::edition::ChosenEdition>, DbError>> {
        Box::pin(async move {
            Ok(self
                .chosen_edition(release_group_mbid)
                .await?
                .map(|release_mbid| crate::edition::ChosenEdition {
                    release_mbid,
                    basis: crate::edition::EditionBasis::Manual,
                }))
        })
    }

    /// Tracks the library already holds for a release group; with
    /// `album`, only in that library album (followed to the album it was
    /// merged into).
    fn owned<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, OwnedTracks>;

    /// The worst tier the library holds for a release group (with
    /// `album`, in that album only), for the upgrade floor. `None` when it
    /// holds nothing.
    fn held_tier<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, Option<String>>;

    /// True when any indexed track the library holds for `release_group_mbid`
    /// (scoped to `album` when given) has a failed FLAC MD5 or unmeasurable
    /// current-revision measurement, allowing an equal-tier clean lossless
    /// replacement to pass the upgrade floor.
    fn has_corrupt_owned<'a>(
        &'a self,
        _release_group_mbid: &'a str,
        _album: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// The copies an upgrade of one release track would replace: in the
    /// local album of `release_mbid` only (with `album`, in that album
    /// only), matched by release track, else by recording when no copy of
    /// the release track exists. An error means the library could not be
    /// read, which is never "no copies": the landing waits.
    fn owned_copies<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
        release_mbid: &'a str,
        release_track_mbid: &'a str,
        recording_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>>;

    /// The library track `track_id` as a file landed for `planned` on
    /// `release` would replace it ("Replace tracks you have in another
    /// version"). `None` when it is gone; an error when the library could
    /// not be read, and the landing waits.
    fn version_row<'a>(
        &'a self,
        track_id: &'a str,
        planned: &'a crate::downloads::plan::PlannedAlbum,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>>;

    /// AcoustID recordings heard in each file, by the caller's key. Empty
    /// when no AcoustID key is set; an error when AcoustID could not be
    /// reached, which is never the same as hearing nothing.
    fn fingerprints(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles>;

    /// Like [`Self::fingerprints`], also carrying the top match's title,
    /// artist, and score from the same AcoustID response for held-file triage.
    fn fingerprints_detailed(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFilesDetailed> {
        Box::pin(async move {
            Ok(self
                .fingerprints(files, priority)
                .await?
                .into_iter()
                .map(|(id, recording_ids)| {
                    (
                        id,
                        HeardAudio {
                            recording_ids,
                            top_evidence: None,
                        },
                    )
                })
                .collect())
        })
    }

    /// Releases of one release group, best known first, for matching
    /// files a person assigned to that album by hand. Empty when the
    /// source cannot list them.
    fn group_releases<'a>(
        &'a self,
        _release_group_mbid: &'a str,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// AcoustID releases each file's audio appears on, by the caller's
    /// key. Answers as [`Self::fingerprints`] does.
    fn fingerprint_releases(
        &self,
        _files: Vec<(String, PathBuf)>,
        _priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// True when an AcoustID API key is configured so landing forensics can
    /// tee a single-pass Chromaprint alongside forensic analysis.
    fn acoustid_configured(&self) -> bool {
        false
    }

    /// Tri-state AcoustID readiness: `Ready`, `NoKey`, or `Wait` (when resting
    /// after failures or settings are unreadable).
    fn acoustid_key_state(&self) -> AcoustIdKeyState {
        if self.acoustid_configured() {
            AcoustIdKeyState::Ready
        } else {
            AcoustIdKeyState::NoKey
        }
    }

    /// Print and look up files returning full AcoustID [`BatchMatch`] answers
    /// (per-recording scores, metadata, release IDs), yielding cleanly when
    /// `cancel` or blocking `stop` triggers.
    fn fingerprints_full(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
        _cancel: CancellationToken,
        _stop: StopCheck,
    ) -> BoxFuture<'_, HeardFilesFull> {
        Box::pin(async move {
            Ok(self
                .fingerprints_detailed(files, priority)
                .await?
                .into_iter()
                .map(|(id, heard)| {
                    (
                        id,
                        droppedneedle_providers::acoustid::BatchMatch {
                            recording_ids: heard.recording_ids,
                            release_ids: Vec::new(),
                            top_evidence: heard.top_evidence,
                            recordings: Vec::new(),
                        },
                    )
                })
                .collect())
        })
    }

    /// Batched local-SQLite lookup of live accepted library albums whose sealed
    /// release is in `release_mbids` or whose verified tracks carry any
    /// recording in `recording_mbids`.
    fn owned_albums_for<'a>(
        &'a self,
        _release_mbids: &'a [String],
        _recording_mbids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<OwnedAlbumHit>, DbError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Stored release document from `library_management_metadata_snapshots` for
    /// `release_mbid` (0 MusicBrainz calls when present).
    fn stored_release<'a>(
        &'a self,
        _release_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<Release>, DbError>> {
        Box::pin(async { Ok(None) })
    }

    /// Look up pre-computed Chromaprint fingerprints on AcoustID without
    /// re-decoding their audio files.
    fn lookup_fingerprints_detailed(
        &self,
        _prints: Vec<(String, Fingerprint)>,
        _priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFilesDetailed> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// Measure an indexed owned library track on the fly and persist its v3
    /// loudness/forensics row (off the writer lane) for the DR upgrade guard.
    fn measure_owned_track<'a>(
        &'a self,
        _track_id: &'a str,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<Option<MeasuredTrackSummary>, LoudnessError>> {
        Box::pin(async { Ok(None) })
    }

    /// Decode one landed audio file once to collect requested forensic
    /// measurements and optional first-120s Chromaprint fingerprint.
    /// Fails closed when `confinement` is absent, empty, or does not contain
    /// `path`.
    fn analyse_landing_file(
        &self,
        path: PathBuf,
        confinement: Option<ForensicConfinement>,
        options: LandingAnalysisOptions,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<LandingAnalysis, Unanalysed>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let file = match &confinement {
                    Some(ForensicConfinement::Real(folders)) => {
                        let Some(root) = folders.iter().find(|folder| path.starts_with(folder))
                        else {
                            return Err(Unanalysed::Unreadable);
                        };
                        TrackFile::beneath_real(root, &path)
                    }
                    Some(ForensicConfinement::AppOwned(root)) => {
                        if !path.starts_with(root) {
                            return Err(Unanalysed::Unreadable);
                        }
                        TrackFile::new(root, &path)
                    }
                    None => return Err(Unanalysed::Unreadable),
                };
                let deadline = Instant::now() + timeout;
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    analyse_for_landing(file, options, deadline)
                }))
                .unwrap_or(Err(Unanalysed::Undecodable))
            })
            .await
            .unwrap_or(Err(Unanalysed::Unreadable))
        })
    }

    /// The library root folders; landed paths inside them are refused.
    fn library_dirs(&self) -> Vec<PathBuf>;

    /// The library folder a plain download goes to, which downloads wait
    /// for ([`crate::library_ready`]): the first folder not set to
    /// Excluded nor left out whose policy is Automatic, else the first not
    /// set to Excluded. `None` when no folder takes imports. Blocking: it
    /// resolves the folders.
    fn import_folder(&self) -> Option<PathBuf> {
        None
    }

    /// Whether the library-wide switch is off, so nothing lands. Blocking:
    /// it reads the folders.
    fn library_off(&self) -> bool {
        false
    }

    /// Whether library imports write tags (`import_write_tags`), or `None`
    /// when the library settings section cannot be read.
    fn import_writes_tags(&self) -> Option<bool> {
        Some(true)
    }

    /// Whether a library scan is running or queued: the import folder
    /// takes nothing meanwhile. Blocking: it reads the scan runs, and one
    /// list it cannot read answers as if a scan were running.
    fn scanning(&self) -> bool {
        false
    }

    /// Publish verified files into the library.
    fn import(&self, request: ImportRequest)
    -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>>;

    /// Publish files no release was found for as the local-only album
    /// `local` ([`droppedneedle_library::import::Imports::import_local`]):
    /// every file is one of `request.extras`, and the request carries no
    /// release, files or join.
    fn import_local(
        &self,
        _request: ImportRequest,
        _local: LocalOnlyAlbum,
    ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
        Box::pin(async {
            Err(ImportFailure::LocalFault(
                "this library places no local-only albums".to_owned(),
            ))
        })
    }

    /// Whether every write putting this download task's files into the
    /// library is over. An error means the publish journal could not be
    /// read, which is not an answer.
    fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>>;

    /// The content hashes (lower-case hex SHA-256) of the files that writes
    /// staged under `staging` put into the library, once every write from
    /// that staging folder is over; `None` while one still waits for
    /// recovery. A file whose hash is listed is in the library, so a
    /// person's import cut off by a restart never places it twice. An error
    /// means the publish journal could not be read.
    fn placed_sources<'a>(
        &'a self,
        staging: &'a str,
    ) -> BoxFuture<'a, Result<Option<HashSet<String>>, JournalReadError>>;
}
