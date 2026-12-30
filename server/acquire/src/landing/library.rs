//! The production library port: release lookups through the library's
//! MusicBrainz release source, what the catalog already holds (read over
//! the shared database), and the library's import seam for publishing.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use rusqlite::{Connection, OptionalExtension, Params, params};

use super::ports::{
    ImportFailure, ImportReceipt, ImportRequest, JournalReadError, LandingLibrary, LocalOnlyAlbum,
    OwnedAlbumHit, OwnedCopy, OwnedTracks, VersionRow,
};
use super::sql;
use crate::downloads::plan::PlannedAlbum;
use crate::edition::EditionBasis;
use crate::usenet::policy::QualityTier;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_library::identify::sources::{
    AcoustIdKeyState, HeardFiles, HeardFilesDetailed, HeardFilesFull, Prioritised, ReleaseHit,
    ReleaseSource, SourceError, StopCheck, group_editions,
};
use droppedneedle_library::import::{DownloadImport, ImportError, ImportSource, Imports};
use droppedneedle_library::loudness::{
    Loudness, LoudnessError, LoudnessOutcome, MeasuredTrackSummary,
};
use droppedneedle_library::management::service::Management;
use droppedneedle_library::matching::Release;
use droppedneedle_library::publish::paths::{ResolvedRoot, left_out};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::forensics::FlacMd5Status;
use droppedneedle_library::wiring::LibrarySetup;
use droppedneedle_providers::RequestPriority;

type GroupTrack = (String, String, String, Option<i64>, Option<i64>);

/// One row of `sql::GROUP_COPIES`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GroupCopy {
    pub track_id: String,
    pub album_id: String,
    pub release_mbid: String,
    /// The release the album's identity names; empty when it has none.
    pub album_release_mbid: String,
    pub release_track_mbid: String,
    pub recording_mbid: String,
    pub format: String,
    pub bitrate: Option<i64>,
    pub depth: Option<i64>,
    pub dr_score: Option<f64>,
    pub loudness_outcome: Option<LoudnessOutcome>,
    pub flac_md5_status: Option<FlacMd5Status>,
    pub has_v3_forensics: bool,
}

impl GroupCopy {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            track_id: row.get(0)?,
            album_id: row.get(1)?,
            release_mbid: row.get(2)?,
            album_release_mbid: row.get(3)?,
            release_track_mbid: row.get(4)?,
            recording_mbid: row.get(5)?,
            format: row.get(6)?,
            bitrate: row.get(7)?,
            depth: row.get(8)?,
            dr_score: row.get(9)?,
            loudness_outcome: row.get(10)?,
            flac_md5_status: row.get(11)?,
            has_v3_forensics: row.get::<_, i64>(12)? != 0,
        })
    }
}

/// Every row one statement selects, mapped by `map`.
fn read_rows<T>(
    conn: &Connection,
    text: &str,
    values: impl Params,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut statement = conn.prepare_cached(text)?;
    let rows = statement.query_map(values, map)?;
    rows.collect()
}

/// One row of `sql::VERSION_ROW`: availability, format, bitrate, depth,
/// on the planned album, an alias, on the release, the album, and cached v3
/// loudness/DR metadata.
type TrackVersion = (
    String,
    String,
    Option<i64>,
    Option<i64>,
    bool,
    bool,
    bool,
    String,
    Option<f64>,
    Option<LoudnessOutcome>,
    Option<FlacMd5Status>,
    bool,
);

/// The copies an upgrade of one release track replaces. Only the local
/// album holding the release being imported counts (the album whose
/// release is that edition, else the group's only album), so another
/// edition the person keeps is never touched. Inside that album, copies
/// of the release track win; the recording is matched only when no copy
/// of the release track exists. Two albums of the same edition are
/// ambiguous and answer nothing, so nothing is replaced.
pub fn copies_to_replace<'a>(
    rows: &'a [GroupCopy],
    release_mbid: &str,
    release_track_mbid: &str,
    recording_mbid: &str,
) -> Vec<&'a GroupCopy> {
    let release_mbid = release_mbid.to_ascii_lowercase();
    let albums: HashSet<&str> = rows.iter().map(|row| row.album_id.as_str()).collect();
    let of_release: HashSet<&str> = rows
        .iter()
        .filter(|row| !release_mbid.is_empty() && row.release_mbid == release_mbid)
        .map(|row| row.album_id.as_str())
        .collect();
    let album = match (of_release.len(), albums.len()) {
        (1, _) => of_release.into_iter().next(),
        (0, 1) => albums.into_iter().next(),
        _ => None,
    };
    let Some(album) = album else {
        return Vec::new();
    };
    let wanted = |value: &str, field: &str| !value.is_empty() && field.eq_ignore_ascii_case(value);
    let in_album = || rows.iter().filter(move |row| row.album_id == album);
    let by_track: Vec<&GroupCopy> = in_album()
        .filter(|row| wanted(release_track_mbid, &row.release_track_mbid))
        .collect();
    if !by_track.is_empty() {
        return by_track;
    }
    in_album()
        .filter(|row| wanted(recording_mbid, &row.recording_mbid))
        .collect()
}

fn tier_of(format: &str, bitrate: Option<i64>, depth: Option<i64>) -> &'static str {
    super::quality::tier_for(
        format,
        bitrate.and_then(|rate| u32::try_from(rate).ok()),
        depth.and_then(|depth| u8::try_from(depth).ok()),
    )
}

async fn read_group_tracks(
    db: &Db,
    release_group_mbid: &str,
    album: Option<&str>,
) -> Vec<GroupTrack> {
    let values = (
        release_group_mbid.to_ascii_lowercase(),
        album.map(str::to_owned),
    );
    let read = db
        .read("landing.group_tracks", move |conn| {
            read_rows(conn, sql::GROUP_TRACKS.text(), values, |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .map_err(DbError::from)
        })
        .await;
    match read {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "library holdings unreadable; landing treats the group as empty");
            Vec::new()
        }
    }
}

fn worst_held_tier(rows: &[GroupTrack]) -> Option<&'static str> {
    let tiers: HashSet<&'static str> = rows
        .iter()
        .map(|(_, _, format, bitrate, depth)| tier_of(format, *bitrate, *depth))
        .collect();
    super::quality::worst(tiers)
}

/// Worst quality tier currently held in the library for `release_group_mbid`
/// (optionally scoped to one `album`). Shares the exact query and tier logic
/// used at landing time.
pub(crate) async fn held_tier_for_group(
    db: &Db,
    release_group_mbid: &str,
    album: Option<&str>,
) -> Option<QualityTier> {
    let rows = read_group_tracks(db, release_group_mbid, album).await;
    worst_held_tier(&rows).and_then(QualityTier::parse)
}

/// The library as the landing sees it in production.
pub struct LibraryLanding {
    library: Imports,
    loudness: Loudness,
    management: Management,
    releases: Prioritised<Arc<dyn ReleaseSource>>,
    /// The scan runs, which the import folder waits out.
    scans: Arc<droppedneedle_library::wiring::ScanCoordinator>,
}

impl LibraryLanding {
    /// Port over the imports and management services `library` built and
    /// its release sources. The library's reads run on the imports'
    /// database.
    pub fn new(library: &LibrarySetup, releases: Prioritised<Arc<dyn ReleaseSource>>) -> Self {
        Self {
            library: library.imports.clone(),
            loudness: library.loudness.clone(),
            management: Management::new(library),
            releases,
            scans: library.coordinator.clone(),
        }
    }

    async fn group_tracks(&self, release_group_mbid: &str, album: Option<&str>) -> Vec<GroupTrack> {
        read_group_tracks(&self.library.db, release_group_mbid, album).await
    }
}

impl LibraryLanding {
    /// One import, of matched files or, with `local`, of a local-only album.
    async fn publish(
        &self,
        request: ImportRequest,
        local: Option<LocalOnlyAlbum>,
    ) -> Result<ImportReceipt, ImportFailure> {
        let library = self.library.clone();
        let import = DownloadImport {
            task_id: request.task_id,
            origin: request.origin,
            extras: request.extras,
            staging: request.staging,
            release: request.release,
            files: request
                .files
                .into_iter()
                .map(|file| ImportSource {
                    path: file.path,
                    track: file.track,
                    replaces: file.replaces,
                    set_aside: file.set_aside,
                })
                .collect(),
            actor: request.actor,
            holders: request.holders,
            require_tag_write: request.require_tag_write,
        };
        let join = request.join;
        let beneath = request.read_beneath;
        let sidecars = request.sidecars;
        let done = tokio::task::spawn_blocking(move || {
            let open = |path: &std::path::Path| match &beneath {
                Some(folders) => super::confine::open_beneath(folders, path),
                None => std::fs::File::open(path),
            };
            match &local {
                Some(local) => library.import_local(&import, local, &open, &sidecars),
                None => library.import_with_sidecars(&import, join, &open, &sidecars),
            }
        })
        .await
        .map_err(|error| ImportFailure::LocalFault(format!("import did not run: {error}")))?;
        match done {
            Ok(album) => Ok(ImportReceipt {
                bundle_id: album.bundle_id,
                album_id: album.album_id,
                paths: album.paths,
                skipped: album.skipped,
                blocked: album.blocked,
                tags_kept: album.tags_kept,
            }),
            Err(ImportError::LocalFault(detail)) => Err(ImportFailure::LocalFault(detail)),
            Err(ImportError::Occupied(detail)) => Err(ImportFailure::Occupied(detail)),
            Err(ImportError::LibraryChanged(detail)) => Err(ImportFailure::LibraryChanged(detail)),
            Err(ImportError::NamingScript(detail)) => Err(ImportFailure::NamingScript(detail)),
            Err(ImportError::FolderMissing(folder)) => Err(ImportFailure::FolderMissing(folder)),
            Err(ImportError::LibraryOff) => Err(ImportFailure::LibraryOff),
            Err(ImportError::Busy(cause)) => Err(ImportFailure::Busy(cause)),
            Err(ImportError::AlreadyInLibrary(detail)) => {
                Err(ImportFailure::AlreadyInLibrary(detail))
            }
            Err(ImportError::TagRefused(detail)) => Err(ImportFailure::TagRefused(detail)),
            Err(ImportError::ReadOnlyTags(detail)) => Err(ImportFailure::ReadOnlyTags(detail)),
        }
    }
}

impl LandingLibrary for LibraryLanding {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.releases.at(priority).search(title, artist)
    }

    fn release<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.releases.at(priority).release(mbid)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.releases.at(priority).canonical_recording(mbid)
    }

    fn chosen_edition<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
        Box::pin(async move {
            let chosen =
                crate::edition::chosen_edition(&self.library.db, release_group_mbid).await?;
            Ok(chosen.map(|chosen| chosen.release_mbid))
        })
    }

    fn chosen_edition_with_basis<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<crate::edition::ChosenEdition>, DbError>> {
        Box::pin(async move {
            crate::edition::chosen_edition(&self.library.db, release_group_mbid).await
        })
    }

    fn owned<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, OwnedTracks> {
        Box::pin(async move {
            let mut owned = OwnedTracks::default();
            for (release_track, recording, ..) in self.group_tracks(release_group_mbid, album).await
            {
                if !release_track.is_empty() {
                    owned.release_tracks.insert(release_track);
                }
                if !recording.is_empty() {
                    owned.recordings.insert(recording);
                }
            }
            owned
        })
    }

    fn held_tier<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let rows = self.group_tracks(release_group_mbid, album).await;
            worst_held_tier(&rows).map(str::to_owned)
        })
    }

    fn has_corrupt_owned<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        let values = (
            release_group_mbid.to_ascii_lowercase(),
            album.map(str::to_owned),
        );
        Box::pin(async move {
            self.library
                .db
                .read("landing.has_corrupt_owned", move |conn| {
                    conn.query_row(sql::HAS_CORRUPT_OWNED.text(), values, |row| {
                        Ok(row.get::<_, i64>(0)? != 0)
                    })
                    .map_err(DbError::from)
                })
                .await
                .unwrap_or(false)
        })
    }

    fn owned_copies<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
        release_mbid: &'a str,
        release_track_mbid: &'a str,
        recording_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
        Box::pin(async move {
            let values = (
                release_group_mbid.to_ascii_lowercase(),
                album.map(str::to_owned),
            );
            let read = self
                .library
                .db
                .read("landing.owned_copies", move |conn| {
                    read_rows(conn, sql::GROUP_COPIES.text(), values, GroupCopy::from_row)
                        .map_err(DbError::from)
                })
                .await;
            let mut rows: Vec<GroupCopy> = read?;
            // A file naming the group on a mixed album is not a copy the
            // group owns, but a person may still replace it from the held list.
            let mut mixed: HashSet<String> = HashSet::new();
            if album.is_none() {
                let group = release_group_mbid.to_ascii_lowercase();
                let read = self
                    .library
                    .db
                    .read("landing.mixed_tag_copies", move |conn| {
                        read_rows(
                            conn,
                            sql::MIXED_TAG_COPIES.text(),
                            (group,),
                            GroupCopy::from_row,
                        )
                        .map_err(DbError::from)
                    })
                    .await;
                let found = read?;
                mixed.extend(found.iter().map(|row| row.album_id.clone()));
                rows.extend(found);
            }
            let mut refused: HashMap<String, bool> = HashMap::new();
            let mut seen = HashSet::new();
            let mut copies = Vec::new();
            for row in copies_to_replace(&rows, release_mbid, release_track_mbid, recording_mbid) {
                if !seen.insert(row.track_id.clone()) {
                    continue;
                }
                let replace_refused = match refused.get(&row.album_id) {
                    Some(known) => *known,
                    None => {
                        let found = mixed.contains(&row.album_id)
                            || self.management.refuses_replacing(&row.album_id).await?;
                        refused.insert(row.album_id.clone(), found);
                        found
                    }
                };
                copies.push(OwnedCopy {
                    track_id: row.track_id.clone(),
                    album_id: row.album_id.clone(),
                    release_mbid: row.album_release_mbid.clone(),
                    tier: tier_of(&row.format, row.bitrate, row.depth),
                    replace_refused,
                    dr_score: row.dr_score,
                    loudness_outcome: row.loudness_outcome,
                    flac_md5_status: row.flac_md5_status,
                    has_v3_forensics: row.has_v3_forensics,
                });
            }
            Ok(copies)
        })
    }

    fn version_row<'a>(
        &'a self,
        track_id: &'a str,
        planned: &'a PlannedAlbum,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>> {
        Box::pin(async move {
            let release_tracks = serde_json::to_string(
                &release
                    .tracks
                    .iter()
                    .map(|track| track.id.to_ascii_lowercase())
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_default();
            let values = (
                track_id.to_owned(),
                planned.album_id.clone(),
                planned.release_mbid.clone(),
                release_tracks,
            );
            let read = self
                .library
                .db
                .read("landing.version_row", move |conn| {
                    conn.query_row(
                        sql::VERSION_ROW.text(),
                        params![values.0, values.1, values.2, values.3],
                        |row| {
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
                                row.get(10)?,
                                row.get::<_, i64>(11)? != 0,
                            ))
                        },
                    )
                    .optional()
                    .map_err(DbError::from)
                })
                .await;
            let row: Option<TrackVersion> = read?;
            let Some((
                availability,
                format,
                bitrate,
                depth,
                on_planned,
                alias,
                on_release,
                album,
                dr_score,
                loudness_outcome,
                flac_md5_status,
                has_v3_forensics,
            )) = row
            else {
                return Ok(None);
            };
            let held = crate::edition::copy_is_held(&self.library.db, &album).await?;
            let replace_refused = self.management.refuses_replacing(&album).await?;
            Ok(Some(VersionRow {
                on_planned,
                replace_refused,
                availability,
                alias,
                on_release,
                held,
                tier: tier_of(&format, bitrate, depth),
                dr_score,
                loudness_outcome,
                flac_md5_status,
                has_v3_forensics,
            }))
        })
    }

    fn fingerprints(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles> {
        Box::pin(async move {
            self.library
                .fingerprints
                .identify_files(&files, priority)
                .await
        })
    }

    fn fingerprints_detailed(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFilesDetailed> {
        Box::pin(async move {
            self.library
                .fingerprints
                .identify_files_detailed(&files, priority)
                .await
        })
    }

    fn group_releases<'a>(
        &'a self,
        release_group_mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        Box::pin(async move {
            Ok(
                group_editions(self.releases.at(priority).as_ref(), release_group_mbid)
                    .await?
                    .into_iter()
                    .map(|edition| ReleaseHit {
                        id: edition.release_mbid,
                        release_group_id: edition.release_group_mbid,
                        score: edition.score,
                        track_count: (edition.track_count > 0).then_some(edition.track_count),
                        title: edition.title,
                    })
                    .collect(),
            )
        })
    }

    fn fingerprint_releases(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFiles> {
        Box::pin(async move {
            self.library
                .fingerprints
                .identify_file_releases(&files, priority)
                .await
        })
    }

    fn acoustid_configured(&self) -> bool {
        self.library.fingerprints.is_configured()
    }

    fn acoustid_key_state(&self) -> AcoustIdKeyState {
        self.library.fingerprints.key_state()
    }

    fn fingerprints_full(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
        cancel: CancellationToken,
        stop: StopCheck,
    ) -> BoxFuture<'_, HeardFilesFull> {
        Box::pin(async move {
            let scans = self.scans.clone();
            let combined =
                StopCheck::new(move || stop.should_stop() || !scans.current().is_empty());
            self.library
                .fingerprints
                .identify_files_full(&files, priority, &cancel, &combined)
                .await
        })
    }

    fn owned_albums_for<'a>(
        &'a self,
        release_mbids: &'a [String],
        recording_mbids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<OwnedAlbumHit>, DbError>> {
        let mut rel_ids: Vec<String> = release_mbids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        rel_ids.sort_unstable();
        rel_ids.dedup();
        let mut rec_ids: Vec<String> = recording_mbids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        rec_ids.sort_unstable();
        rec_ids.dedup();
        Box::pin(async move {
            if rel_ids.is_empty() && rec_ids.is_empty() {
                return Ok(Vec::new());
            }
            // One WAL snapshot across both queries through `library::identity::reads`.
            self.library
                .db
                .read("landing.owned_albums_for", move |conn| {
                    let rows = droppedneedle_library::identity::reads::owned_albums_for(
                        conn, &rel_ids, &rec_ids,
                    )
                    .map_err(DbError::from)?;
                    Ok(rows
                        .into_iter()
                        .map(|row| OwnedAlbumHit {
                            release_mbid: row.release_mbid,
                            release_group_mbid: row.release_group_mbid,
                            basis: if row.decision_source.is_persons_choice() {
                                EditionBasis::Manual
                            } else {
                                EditionBasis::BestFit
                            },
                        })
                        .collect())
                })
                .await
        })
    }

    fn stored_release<'a>(
        &'a self,
        release_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<Release>, DbError>> {
        let mbid = release_mbid.trim().to_ascii_lowercase();
        Box::pin(async move {
            if mbid.is_empty() {
                return Ok(None);
            }
            self.library
                .db
                .read("landing.stored_release", move |conn| {
                    droppedneedle_library::identity::reads::stored_release(conn, &mbid, 0.0)
                        .map_err(DbError::from)
                })
                .await
        })
    }

    fn lookup_fingerprints_detailed(
        &self,
        prints: Vec<(String, droppedneedle_library::tags::Fingerprint)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, HeardFilesDetailed> {
        Box::pin(async move {
            self.library
                .fingerprints
                .lookup_fingerprints_detailed(&prints, priority)
                .await
        })
    }

    fn measure_owned_track<'a>(
        &'a self,
        track_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Option<MeasuredTrackSummary>, LoudnessError>> {
        Box::pin(async move {
            let loudness = self.loudness.clone();
            let id = track_id.to_owned();
            tokio::task::spawn_blocking(move || loudness.measure_and_keep_track(&id, timeout))
                .await
                .map_err(|error| {
                    LoudnessError::Unavailable(format!("owned track measurement failed: {error}"))
                })?
        })
    }

    fn library_dirs(&self) -> Vec<PathBuf> {
        self.library
            .core
            .live_registry()
            .roots()
            .iter()
            .map(|root| root.path.clone())
            .collect()
    }

    fn library_off(&self) -> bool {
        self.library.core.switched_off()
    }

    fn import_writes_tags(&self) -> Option<bool> {
        self.library.import_writes_tags()
    }

    fn scanning(&self) -> bool {
        !self.scans.current().is_empty()
    }

    fn import_folder(&self) -> Option<PathBuf> {
        let registry = self.library.core.live_registry();
        let usable: Vec<_> = registry
            .roots()
            .iter()
            .filter(|root| root.policy != EffectivePolicy::Excluded)
            .collect();
        let resolved: Vec<ResolvedRoot> = registry
            .roots()
            .iter()
            .map(|root| ResolvedRoot::of(&root.id, &root.path))
            .collect();
        let left_out = left_out(&resolved);
        usable
            .iter()
            .find(|root| root.policy == EffectivePolicy::Automatic && !left_out.contains(&root.id))
            .or_else(|| usable.first())
            .map(|root| root.path.clone())
    }

    fn import(
        &self,
        request: ImportRequest,
    ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
        Box::pin(self.publish(request, None))
    }

    fn import_local(
        &self,
        request: ImportRequest,
        local: LocalOnlyAlbum,
    ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
        Box::pin(self.publish(request, Some(local)))
    }

    fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let management = self.management.clone();
            let task_id = task_id.to_owned();
            tokio::task::spawn_blocking(move || management.download_publish_settled(&task_id))
                .await
                .map_err(|error| format!("publish journal read did not run: {error}"))?
                .map_err(|error| error.to_string())
        })
    }

    fn placed_sources<'a>(
        &'a self,
        staging: &'a str,
    ) -> BoxFuture<'a, Result<Option<HashSet<String>>, JournalReadError>> {
        Box::pin(async move {
            self.management
                .placed_import_sources(staging)
                .await
                .map_err(|error| match error {
                    droppedneedle_library::management::models::ManagementError::Busy(cause) => {
                        JournalReadError::Busy(cause)
                    }
                    other => JournalReadError::Failed(other.to_string()),
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(track: &str, album: &str, release: &str, rt: &str, rec: &str) -> GroupCopy {
        GroupCopy {
            track_id: track.to_owned(),
            album_id: album.to_owned(),
            release_mbid: release.to_owned(),
            release_track_mbid: rt.to_owned(),
            recording_mbid: rec.to_owned(),
            format: "mp3".to_owned(),
            ..GroupCopy::default()
        }
    }

    fn ids(rows: Vec<&GroupCopy>) -> Vec<&str> {
        rows.into_iter().map(|row| row.track_id.as_str()).collect()
    }

    // An upgrade replaces only the copy it stands in for: never the same
    // recording in another edition the person keeps, and never a second
    // appearance of the recording when the release track itself is there.
    #[test]
    fn upgrade_replaces_only_its_own_album_and_track() {
        let rows = vec![
            copy("std-1", "standard", "rel-std", "rt-1", "rec-1"),
            copy("std-9", "standard", "rel-std", "rt-9", "rec-1"),
            copy("dlx-1", "deluxe", "rel-dlx", "rt-d1", "rec-1"),
        ];
        assert_eq!(
            ids(copies_to_replace(&rows, "REL-STD", "rt-1", "rec-1")),
            ["std-1"]
        );
        // No release-track copy: the recording, inside the edition only.
        assert_eq!(
            ids(copies_to_replace(&rows, "rel-dlx", "rt-gone", "rec-1")),
            ["dlx-1"]
        );
        // An edition the library does not hold, with two albums of the
        // group: nothing is replaced.
        assert!(copies_to_replace(&rows, "rel-other", "rt-1", "rec-1").is_empty());
        // The group's only album counts even without a sealed release.
        let only = vec![copy("a-1", "only", "", "rt-1", "rec-1")];
        assert_eq!(
            ids(copies_to_replace(&only, "rel-std", "rt-1", "rec-1")),
            ["a-1"]
        );
    }
}
