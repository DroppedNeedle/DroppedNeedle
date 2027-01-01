//! Loose import-folder song chunk resolution and multi-release placement.
//!
//! Every file in a [`LOOSE_CHUNK_SIZE`]-file chunk is resolved before any
//! library write:
//! 1. Pre-filter tags, tribute/version markers, and measured duration.
//! 2. One cached AcoustID batch lookup (`top_score >= 0.75`, top band within
//!    `0.05`, rejecting ambiguous multi-song bands immediately).
//! 3. One batched local SQLite lookup of accepted owned library albums by both
//!    AcoustID `release_mbid` and verified `recording_mbid`, reading stored
//!    release snapshots first (0 MusicBrainz calls for snapshotted albums).
//! 4. Intra-chunk studio album cache reuse for sibling songs.
//! 5. Cached `AlbumLookup::recording_releases_full` (`MAX_RECORDING_LOOKUPS = 2`,
//!    30-day cache) + `LandingLibrary::release`, selecting Tier 1 owned library
//!    albums (`Manual` > `BestFit`, studio > compilation) before Tier 2 artist's
//!    own `Official` studio release (`Album > EP > Single`, earliest normalized
//!    date, holding any tie at the winning rank).
//!
//! Proven files are grouped by `release.id`, deduplicated per track by quality
//! tier, split into one `drop_import_items` row per additional release before
//! placement, and placed via `intake::place(..., Some(heard_subset))` with
//! 0-based keys so zero redundant Chromaprint decodes or AcoustID calls run.

mod preprobe;
mod proof;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::sections::tier_rank;
use droppedneedle_library::identify::sources::{AcoustIdKeyState, HeardAudio, StopCheck};
use droppedneedle_library::matching::Release;
use droppedneedle_library::matching::strings::basic_dist;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::acoustid::{BatchMatch, BatchMatchedRecording};

pub(super) use self::preprobe::chunk_loose_rest;
use self::proof::{
    EligibleFile, LOOSE_TITLE_MAX_DIST, OwnedCandidate, collect_studio_groups,
    corroborate_mb_recording, corroborate_release_track, filter_acoustid_band, minimal_tier,
    pick_owned_winner, prefilter_file, strip_benign_mastering,
};
pub(super) use self::proof::{LOOSE_CHUNK_SIZE, is_loose_folder_item};
use super::outcomes::{item_outcome, put_off, rel_below, settled};
use super::store::{DropItemStatus, ItemRecord, JobRecord, SplitPart, StoreError};
use super::{Counts, DropImports, Fate, FileFate, FolderRun, HeldAudio};
use crate::edition::EditionBasis;
use crate::held::store::{GroupKey, Pairing as HeldPairing};
use crate::intake;
use crate::landing::ports::{LandingLibrary, OwnedAlbumHit};
use crate::landing::probe::Landing;
use crate::reason::Reason;
use crate::target::lookup::RecordingLookupFull;

/// Maximum distinct recording MBIDs fetched from MusicBrainz per loose file.
const MAX_RECORDING_LOOKUPS: usize = 2;

/// One proven file paired with a release track and its AcoustID answer.
type PairedTrack = (usize, usize, HeardAudio);

/// One proven release with all chunk files paired onto its tracks.
type ReleaseBatch = (Release, Vec<PairedTrack>);

/// What resolving one loose file decided before placement.
#[derive(Debug)]
enum FileResolution {
    Proven {
        release: Box<Release>,
        track_idx: usize,
        heard: HeardAudio,
    },
    Hold {
        reason: Reason,
        detail: String,
        evidence: Option<droppedneedle_providers::acoustid::AcoustIdEvidence>,
    },
}

async fn is_scanning(library: &std::sync::Arc<dyn LandingLibrary>) -> bool {
    let lib = library.clone();
    tokio::task::spawn_blocking(move || lib.scanning())
        .await
        .unwrap_or(true)
}

/// Build a `HeldPairing` for a release track.
fn track_pairing(release: &Release, track_idx: usize) -> Option<HeldPairing> {
    let on = release.tracks.get(track_idx)?;
    Some(HeldPairing {
        release_mbid: Some(release.id.clone()),
        release_track_mbid: Some(on.id.clone()),
        recording_mbid: Some(on.recording_id.clone()),
        disc_number: Some(i64::from(on.disc.max(1))),
        track_number: Some(i64::from(on.position)),
        track_title: Some(on.title.clone()),
        expected_duration_seconds: on.length_ms.map(|ms| ms as f64 / 1000.0),
    })
}

/// Map a `BatchMatch` into `HeardAudio` for `intake::place(..., Some(heard))`.
fn heard_audio_of(matched: &BatchMatch) -> HeardAudio {
    HeardAudio {
        recording_ids: matched.recording_ids.clone(),
        top_evidence: matched.top_evidence.clone(),
    }
}

/// Load a release from local snapshot (`stored_release`) first, falling back to
/// cached MusicBrainz `library.release` only when the snapshot is missing.
async fn load_owned_release(
    library: &std::sync::Arc<dyn LandingLibrary>,
    release_mbid: &str,
    cancel: &CancellationToken,
) -> Result<Option<Release>, FolderRun> {
    match library.stored_release(release_mbid).await {
        Ok(Some(release)) => return Ok(Some(release)),
        Ok(None) => {}
        Err(DbError::Busy { .. }) => return Err(FolderRun::Busy),
        Err(DbError::LaneClosed) => return Err(FolderRun::Stopped),
        Err(error) => {
            tracing::warn!(release_mbid, %error, "loose import: stored release unreadable");
            return Err(FolderRun::Waits);
        }
    }
    if cancel.is_cancelled() {
        return Err(FolderRun::Stopped);
    }
    if is_scanning(library).await {
        return Err(FolderRun::Waits);
    }
    match library
        .release(release_mbid, RequestPriority::BackgroundSync)
        .await
    {
        Ok(release) => Ok(release),
        Err(error) => {
            tracing::warn!(
                release_mbid,
                detail = %error.0,
                "loose import: owned release lookup failed"
            );
            Err(FolderRun::Waits)
        }
    }
}

impl DropImports {
    /// Resolve and place one chunk of up to [`LOOSE_CHUNK_SIZE`] loose songs
    /// from the import folder. Resolves every file in the chunk before any
    /// library write so outages, scans, and cancellations leave zero partial
    /// writes.
    pub(super) async fn run_loose_chunk(
        &self,
        job: &JobRecord,
        item: ItemRecord,
        folder: &Path,
        landing: &Landing,
        already: Vec<String>,
        cancel: &CancellationToken,
    ) -> FolderRun {
        let library = self.library.clone();
        if cancel.is_cancelled() {
            return FolderRun::Stopped;
        }
        if is_scanning(&library).await {
            return FolderRun::Waits;
        }

        // 1. Pre-filter before any decode or network call.
        let mut eligible: Vec<EligibleFile> = Vec::new();
        let mut pre_held: Vec<Fate> = Vec::new();
        for (index, file) in landing.audio.iter().enumerate() {
            match prefilter_file(index, file) {
                Ok(ok) => eligible.push(ok),
                Err((reason, detail)) => pre_held.push(Fate::held_file(file, reason, &detail)),
            }
        }
        for path in &landing.unreadable {
            pre_held.push(Fate::held(path.clone(), Reason::Corrupt, ""));
        }
        for path in &landing.samples {
            pre_held.push(Fate::held(path.clone(), Reason::Samples, ""));
        }

        let loose_group_key = GroupKey::ImportLoose {
            job_id: job.id.clone(),
            folder: item.folder_name.clone(),
            bucket: 0,
        };

        if eligible.is_empty() {
            let mut held_item = settled(
                item,
                DropItemStatus::NeedsReview,
                Reason::NoAlbumMatch,
                None,
            );
            held_item.staging_paths = already;
            self.record_with_key(
                job,
                &held_item,
                &pre_held,
                None,
                false,
                Some(loose_group_key),
            )
            .await;
            return FolderRun::Done;
        }

        // 2. AcoustID key gate BEFORE decoding any audio.
        match library.acoustid_key_state() {
            AcoustIdKeyState::NoKey => {
                let detail = "Set an AcoustID API key in Settings to identify loose songs.";
                for file in &eligible {
                    pre_held.push(Fate::held_file(
                        &landing.audio[file.index],
                        Reason::NoAlbumMatch,
                        "",
                    ));
                }
                let mut held_item = settled(
                    item,
                    DropItemStatus::NeedsReview,
                    Reason::NoAlbumMatch,
                    Some(detail.to_owned()),
                );
                held_item.staging_paths = already;
                self.record_with_key(
                    job,
                    &held_item,
                    &pre_held,
                    None,
                    false,
                    Some(loose_group_key),
                )
                .await;
                return FolderRun::Done;
            }
            AcoustIdKeyState::Wait => {
                tracing::info!(
                    item_id = item.id,
                    "import folder loose chunk: AcoustID resting or settings unreadable; waiting"
                );
                return FolderRun::Waits;
            }
            AcoustIdKeyState::Ready => {}
        }

        // 3. Single cached AcoustID batch lookup for all eligible files.
        let fp_jobs: Vec<(String, PathBuf)> = eligible
            .iter()
            .map(|file| {
                (
                    file.index.to_string(),
                    landing.audio[file.index].path.clone(),
                )
            })
            .collect();
        let scan_lib = library.clone();
        let scan_stop = StopCheck::new(move || scan_lib.scanning());
        let heard_map = match library
            .fingerprints_full(
                fp_jobs,
                RequestPriority::BackgroundSync,
                cancel.clone(),
                scan_stop,
            )
            .await
        {
            Ok(found) => found,
            Err(error) => {
                tracing::info!(
                    item_id = item.id,
                    %error,
                    "import folder loose chunk: AcoustID unavailable; waiting"
                );
                return FolderRun::Waits;
            }
        };
        if cancel.is_cancelled() {
            return FolderRun::Stopped;
        }
        if is_scanning(&library).await {
            return FolderRun::Waits;
        }

        // 4. Filter AcoustID top band per file and collect surviving IDs for Step (A).
        let mut candidates_by_file: Vec<(EligibleFile, Vec<BatchMatchedRecording>, HeardAudio)> =
            Vec::new();
        let mut resolved_holds: Vec<Fate> = pre_held;
        let mut all_acoustid_release_ids: Vec<String> = Vec::new();
        let mut all_acoustid_recording_ids: Vec<String> = Vec::new();

        for file in eligible {
            let key = file.index.to_string();
            let Some(matched) = heard_map.get(&key) else {
                resolved_holds.push(Fate::held_file(
                    &landing.audio[file.index],
                    Reason::NoAlbumMatch,
                    "AcoustID did not recognize this recording.",
                ));
                continue;
            };
            match filter_acoustid_band(&file, matched) {
                Ok(surviving) => {
                    for rec in &surviving {
                        all_acoustid_recording_ids.push(rec.id.clone());
                        all_acoustid_release_ids.extend(rec.release_ids.iter().cloned());
                    }
                    let owned_surviving: Vec<BatchMatchedRecording> =
                        surviving.into_iter().cloned().collect();
                    candidates_by_file.push((file, owned_surviving, heard_audio_of(matched)));
                }
                Err(detail) => {
                    let mut fate =
                        Fate::held_file(&landing.audio[file.index], Reason::NoAlbumMatch, &detail);
                    fate.evidence = matched.top_evidence.clone();
                    resolved_holds.push(fate);
                }
            }
        }

        if candidates_by_file.is_empty() {
            let mut held_item = settled(
                item,
                DropItemStatus::NeedsReview,
                Reason::NoAlbumMatch,
                None,
            );
            held_item.staging_paths = already;
            self.record_with_key(
                job,
                &held_item,
                &resolved_holds,
                None,
                false,
                Some(loose_group_key),
            )
            .await;
            return FolderRun::Done;
        }

        // 5. Step (A): 1 batched local SQLite owned-album query (both release_mbid
        //    and recording_mbid), loading stored_release snapshots (0 MB calls).
        let owned_hits: Vec<OwnedAlbumHit> = match library
            .owned_albums_for(&all_acoustid_release_ids, &all_acoustid_recording_ids)
            .await
        {
            Ok(hits) => hits,
            Err(DbError::Busy { .. }) => return FolderRun::Busy,
            Err(DbError::LaneClosed) => return FolderRun::Stopped,
            Err(error) => {
                tracing::warn!(item_id = item.id, %error, "loose import: owned albums unreadable");
                return FolderRun::Waits;
            }
        };
        let mut owned_releases: HashMap<String, (Release, EditionBasis)> = HashMap::new();
        let mut owned_groups_checked: HashSet<String> = HashSet::new();
        for hit in owned_hits {
            owned_groups_checked.insert(hit.release_group_mbid.clone());
            if owned_releases.contains_key(&hit.release_mbid) {
                continue;
            }
            match load_owned_release(&library, &hit.release_mbid, cancel).await {
                Ok(Some(release)) => {
                    owned_releases.insert(hit.release_mbid, (release, hit.basis));
                }
                Ok(None) => {}
                Err(run) => return run,
            }
        }

        // 6. Resolve every remaining file before any library write.
        let mut chunk_studio_albums: HashMap<String, Release> = HashMap::new();
        let mut chunk_releases: HashMap<String, Option<Release>> = HashMap::new();
        let mut chunk_rec_lookups: HashMap<String, Option<RecordingLookupFull>> = HashMap::new();
        let mut proven: Vec<(usize, Release, usize, HeardAudio)> = Vec::new();

        for (file, surviving, heard) in candidates_by_file {
            if cancel.is_cancelled() {
                return FolderRun::Stopped;
            }
            if is_scanning(&library).await {
                return FolderRun::Waits;
            }
            let resolution = match self
                .resolve_one_loose_file(
                    &library,
                    &file,
                    &surviving,
                    &heard,
                    &mut owned_releases,
                    &mut owned_groups_checked,
                    &mut chunk_studio_albums,
                    &mut chunk_releases,
                    &mut chunk_rec_lookups,
                    cancel,
                )
                .await
            {
                Ok(resolution) => resolution,
                Err(run) => return run,
            };
            match resolution {
                FileResolution::Proven {
                    release,
                    track_idx,
                    heard,
                } => proven.push((file.index, *release, track_idx, heard)),
                FileResolution::Hold {
                    reason,
                    detail,
                    evidence,
                } => {
                    let mut fate = Fate::held_file(&landing.audio[file.index], reason, &detail);
                    fate.evidence = evidence;
                    resolved_holds.push(fate);
                }
            }
        }

        // Re-check cancel and scan after the final resolution await before any
        // DB child-item split, held-entry write, or library placement.
        if cancel.is_cancelled() {
            return FolderRun::Stopped;
        }
        if is_scanning(&library).await {
            return FolderRun::Waits;
        }

        // 7. Group proven files by release.id (BTreeMap), deduplicating same-track
        //    collisions by quality tier.
        let mut by_release: BTreeMap<String, ReleaseBatch> = BTreeMap::new();
        for (file_idx, release, track_idx, heard) in proven {
            let key = release.id.to_ascii_lowercase();
            let entry = by_release
                .entry(key)
                .or_insert_with(|| (release, Vec::new()));
            entry.1.push((file_idx, track_idx, heard));
        }

        for (release, files) in by_release.values_mut() {
            let mut by_track: BTreeMap<usize, Vec<(usize, HeardAudio)>> = BTreeMap::new();
            for (file_idx, track_idx, heard) in files.drain(..) {
                by_track
                    .entry(track_idx)
                    .or_default()
                    .push((file_idx, heard));
            }
            for (track_idx, mut copies) in by_track {
                copies.sort_by(|(a, _), (b, _)| {
                    let fa = &landing.audio[*a];
                    let fb = &landing.audio[*b];
                    tier_rank(fb.tier())
                        .cmp(&tier_rank(fa.tier()))
                        .then_with(|| fb.size_bytes.cmp(&fa.size_bytes))
                        .then_with(|| fa.path.cmp(&fb.path))
                });
                let mut iter = copies.into_iter();
                if let Some((winner_idx, winner_heard)) = iter.next() {
                    files.push((winner_idx, track_idx, winner_heard));
                }
                for (loser_idx, loser_heard) in iter {
                    let mut fate = Fate::held_file(
                        &landing.audio[loser_idx],
                        Reason::NoBetterThanYours,
                        "A higher-quality copy of this track was imported in the same batch.",
                    );
                    fate.pairing = track_pairing(release, track_idx);
                    fate.evidence = loser_heard.top_evidence;
                    resolved_holds.push(fate);
                }
            }
        }

        if by_release.is_empty() {
            let reason = resolved_holds
                .iter()
                .find_map(|fate| match fate.outcome {
                    FileFate::Held(reason, _) if reason != Reason::Samples => Some(reason),
                    _ => None,
                })
                .unwrap_or(Reason::NoAlbumMatch);
            let mut held_item = settled(item, DropItemStatus::NeedsReview, reason, None);
            held_item.staging_paths = already;
            self.record_with_key(
                job,
                &held_item,
                &resolved_holds,
                None,
                false,
                Some(loose_group_key),
            )
            .await;
            return FolderRun::Done;
        }

        // 8. Multi-release chunk settlement: spawn one child `drop_import_items`
        //    row per additional proven release BEFORE placing so each release
        //    owns its own `drop_item_id`, `task_id = drop-{id}`, `ItemRecord`,
        //    `after_import`, and `remove_imported`.
        let release_batches: Vec<ReleaseBatch> = by_release.into_values().collect();
        let mut release_items: Vec<ItemRecord> = Vec::with_capacity(release_batches.len());
        if release_batches.len() > 1 {
            let mut parts: Vec<SplitPart> = Vec::with_capacity(release_batches.len());
            for (batch_idx, (_, paired)) in release_batches.iter().enumerate() {
                let mut part_files: Vec<String> = paired
                    .iter()
                    .map(|(file_idx, _, _)| rel_below(folder, &landing.audio[*file_idx].path))
                    .collect();
                if batch_idx == 0 {
                    for fate in &resolved_holds {
                        let rel = rel_below(folder, &fate.path);
                        if !part_files.contains(&rel) {
                            part_files.push(rel);
                        }
                    }
                    for rel in &already {
                        if !part_files.contains(rel) {
                            part_files.push(rel.clone());
                        }
                    }
                }
                parts.push(SplitPart {
                    files: part_files,
                    folder_name: None,
                });
            }
            let ids = match self.store.split_item(item.id, &parts).await {
                Ok(Some(ids)) => ids,
                Ok(None) => return FolderRun::PassOver,
                Err(StoreError::Busy { .. }) => return FolderRun::Busy,
                Err(error) => {
                    tracing::warn!(item_id = item.id, %error, "loose import: child release split failed");
                    return FolderRun::Waits;
                }
            };
            for (batch_idx, child_id) in ids.into_iter().enumerate() {
                if batch_idx == 0 {
                    let mut primary = item.clone();
                    primary.files_total = i64::try_from(parts[0].files.len()).unwrap_or(i64::MAX);
                    primary.staging_paths = parts[0].files.clone();
                    release_items.push(primary);
                } else {
                    release_items.push(ItemRecord {
                        id: child_id,
                        job_id: item.job_id.clone(),
                        folder_name: item.folder_name.clone(),
                        status: DropItemStatus::Processing,
                        updated_at: item.updated_at,
                        release_group_mbid: None,
                        album_title: None,
                        artist_name: None,
                        files_total: i64::try_from(parts[batch_idx].files.len())
                            .unwrap_or(i64::MAX),
                        files_imported: 0,
                        detail: None,
                        reason_code: None,
                        staging_paths: parts[batch_idx].files.clone(),
                    });
                }
            }
        } else {
            release_items.push(item);
        }

        // 9. Place each proven release via `intake::place(..., Some(heard_subset))`
        //    with 0-based keys and `owned`/`import` split.
        let mut remaining_chunk_holds = resolved_holds;
        let mut remaining_already = already;
        for (rel_item, (release, paired)) in release_items.into_iter().zip(release_batches) {
            let chunk_holds = std::mem::take(&mut remaining_chunk_holds);
            let chunk_already = std::mem::take(&mut remaining_already);
            let run = self
                .place_loose_release(
                    job,
                    rel_item,
                    folder,
                    landing,
                    &release,
                    &paired,
                    chunk_holds,
                    chunk_already,
                    &loose_group_key,
                )
                .await;
            if run != FolderRun::Done {
                return run;
            }
        }
        FolderRun::Done
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_one_loose_file(
        &self,
        library: &std::sync::Arc<dyn LandingLibrary>,
        file: &EligibleFile,
        surviving: &[BatchMatchedRecording],
        heard: &HeardAudio,
        owned_releases: &mut HashMap<String, (Release, EditionBasis)>,
        owned_groups_checked: &mut HashSet<String>,
        chunk_studio_albums: &mut HashMap<String, Release>,
        chunk_releases: &mut HashMap<String, Option<Release>>,
        chunk_rec_lookups: &mut HashMap<String, Option<RecordingLookupFull>>,
        cancel: &CancellationToken,
    ) -> Result<FileResolution, FolderRun> {
        let hold = |reason: Reason, detail: String| {
            Ok(FileResolution::Hold {
                reason,
                detail,
                evidence: heard.top_evidence.clone(),
            })
        };

        // Step (A): Check already-loaded owned library releases first (0 MB calls!).
        let mut owned_matches: Vec<OwnedCandidate> = Vec::new();
        for (release, basis) in owned_releases.values() {
            for rec in surviving {
                if let Some(track_idx) = corroborate_release_track(file, release, &rec.id) {
                    owned_matches.push(OwnedCandidate {
                        release: release.clone(),
                        track_idx,
                        basis: *basis,
                    });
                    break;
                }
            }
        }
        match pick_owned_winner(owned_matches) {
            Ok(Some(winner)) => {
                return Ok(FileResolution::Proven {
                    release: Box::new(winner.release),
                    track_idx: winner.track_idx,
                    heard: heard.clone(),
                });
            }
            Ok(None) => {}
            Err(detail) => return hold(Reason::NoAlbumMatch, detail),
        }

        // Step (B): Intra-chunk studio album cache (0 MB calls for sibling songs
        // from the same studio Album).
        let mut chunk_matches: Vec<(Release, usize)> = Vec::new();
        for release in chunk_studio_albums.values() {
            for rec in surviving {
                if let Some(track_idx) = corroborate_release_track(file, release, &rec.id) {
                    chunk_matches.push((release.clone(), track_idx));
                    break;
                }
            }
        }
        if chunk_matches.len() == 1 {
            let (release, track_idx) = chunk_matches.remove(0);
            return Ok(FileResolution::Proven {
                release: Box::new(release),
                track_idx,
                heard: heard.clone(),
            });
        }

        // Step (C): AlbumLookup::recording_releases_full (capped at MAX_RECORDING_LOOKUPS = 2).
        let mut rec_ids_to_query: Vec<String> = Vec::new();
        for rec in surviving.iter().take(MAX_RECORDING_LOOKUPS) {
            if !rec_ids_to_query.contains(&rec.id) {
                rec_ids_to_query.push(rec.id.clone());
            }
        }
        let mut fetched_ids: Vec<String> = Vec::new();
        for rec_id in &rec_ids_to_query {
            if !chunk_rec_lookups.contains_key(rec_id) {
                if cancel.is_cancelled() {
                    return Err(FolderRun::Stopped);
                }
                if is_scanning(library).await {
                    return Err(FolderRun::Waits);
                }
                let lookup = match self.albums.recording_releases_full(rec_id).await {
                    Ok(found) => found,
                    Err(error) => {
                        tracing::warn!(recording_mbid = %rec_id, %error, "loose import: MusicBrainz recording lookup failed");
                        return Err(FolderRun::Waits);
                    }
                };
                chunk_rec_lookups.insert(rec_id.clone(), lookup);
            }
            fetched_ids.push(rec_id.clone());
        }

        // Check MB recording corroboration and multi-song ambiguity (covers
        // metadata-absent AcoustID responses too).
        let mb_present: Vec<&RecordingLookupFull> = fetched_ids
            .iter()
            .filter_map(|id| chunk_rec_lookups.get(id).and_then(Option::as_ref))
            .collect();
        if let Some((first, rest)) = mb_present.split_first() {
            for other in rest {
                if let (Some(t1), Some(t2)) = (first.title.as_deref(), other.title.as_deref()) {
                    let s1 = strip_benign_mastering(t1);
                    let s2 = strip_benign_mastering(t2);
                    if basic_dist(&s1, &s2) > LOOSE_TITLE_MAX_DIST {
                        return hold(
                            Reason::NoAlbumMatch,
                            "AcoustID matched more than one song.".to_owned(),
                        );
                    }
                }
            }
        }
        let corroborated_recs: Vec<&RecordingLookupFull> = mb_present
            .into_iter()
            .filter(|rec| corroborate_mb_recording(file, rec))
            .collect();
        if corroborated_recs.is_empty() {
            return hold(
                Reason::NoAlbumMatch,
                "MusicBrainz recording did not match the file's tags and length.".to_owned(),
            );
        }

        // Re-check Tier 1 via `chosen_edition_with_basis` for any release group
        // returned by MB (including checking whether an already-loaded owned
        // group's chosen edition lacks this recording).
        let mut candidate_groups: Vec<String> = Vec::new();
        for rec in &corroborated_recs {
            for rel in &rec.releases {
                if !candidate_groups.contains(&rel.release_group_mbid) {
                    candidate_groups.push(rel.release_group_mbid.clone());
                }
            }
        }
        let release_has_any_recording = |release: &Release| -> bool {
            release.tracks.iter().any(|track| {
                corroborated_recs
                    .iter()
                    .any(|rec| track.recording_id.eq_ignore_ascii_case(&rec.id))
            })
        };
        let mut newly_owned: Vec<OwnedCandidate> = Vec::new();
        let mut owned_groups_present: HashSet<String> = HashSet::new();
        let mut saw_not_chosen_edition = false;
        for group in &candidate_groups {
            if owned_groups_checked.contains(group) {
                let mut found_owned_for_group = false;
                let mut any_has_recording = false;
                for (rel, _) in owned_releases.values() {
                    if rel.release_group_id.eq_ignore_ascii_case(group) {
                        found_owned_for_group = true;
                        if release_has_any_recording(rel) {
                            any_has_recording = true;
                        }
                    }
                }
                if found_owned_for_group {
                    owned_groups_present.insert(group.to_ascii_lowercase());
                    if !any_has_recording {
                        saw_not_chosen_edition = true;
                    }
                }
                continue;
            }
            let chosen = match library.chosen_edition_with_basis(group).await {
                Ok(chosen) => chosen,
                Err(DbError::Busy { .. }) => return Err(FolderRun::Busy),
                Err(DbError::LaneClosed) => return Err(FolderRun::Stopped),
                Err(error) => {
                    tracing::warn!(group, %error, "loose import: chosen edition unreadable");
                    return Err(FolderRun::Waits);
                }
            };
            owned_groups_checked.insert(group.clone());
            let Some(chosen) = chosen else {
                continue;
            };
            let release = if let Some((cached, _)) = owned_releases.get(&chosen.release_mbid) {
                Some(cached.clone())
            } else {
                match load_owned_release(library, &chosen.release_mbid, cancel).await {
                    Ok(Some(rel)) => {
                        owned_releases
                            .insert(chosen.release_mbid.clone(), (rel.clone(), chosen.basis));
                        Some(rel)
                    }
                    Ok(None) => None,
                    Err(run) => return Err(run),
                }
            };
            let Some(release) = release else {
                continue;
            };
            owned_groups_present.insert(group.to_ascii_lowercase());
            let matched_track = corroborated_recs
                .iter()
                .find_map(|rec| corroborate_release_track(file, &release, &rec.id));
            if let Some(track_idx) = matched_track {
                newly_owned.push(OwnedCandidate {
                    release,
                    track_idx,
                    basis: chosen.basis,
                });
            } else if !release_has_any_recording(&release) {
                saw_not_chosen_edition = true;
            }
        }
        match pick_owned_winner(newly_owned) {
            Ok(Some(winner)) => {
                return Ok(FileResolution::Proven {
                    release: Box::new(winner.release),
                    track_idx: winner.track_idx,
                    heard: heard.clone(),
                });
            }
            Ok(None) => {}
            Err(detail) => return hold(Reason::NoAlbumMatch, detail),
        }
        if saw_not_chosen_edition {
            return hold(
                Reason::NotChosenEdition,
                "Your library's chosen edition of this album does not include this recording."
                    .to_owned(),
            );
        }

        // Step (D): Tier 2 artist's own Official studio release (Album > EP > Single,
        // earliest normalized partial date, holding ANY tie at the winning rank).
        // Never bypass a release group whose chosen edition is already owned.
        let mut remaining = collect_studio_groups(file, &corroborated_recs);
        while !remaining.is_empty() {
            let tier = minimal_tier(&remaining);
            if tier.len() > 1 {
                return hold(
                    Reason::NoAlbumMatch,
                    "More than one studio release tied for this song.".to_owned(),
                );
            }
            let Some(&winner_pos) = tier.first() else {
                break;
            };
            let candidate = remaining.remove(winner_pos);
            let release = if let Some(cached) = chunk_releases.get(&candidate.release_id) {
                cached.clone()
            } else {
                if cancel.is_cancelled() {
                    return Err(FolderRun::Stopped);
                }
                if is_scanning(library).await {
                    return Err(FolderRun::Waits);
                }
                let fetched = match library
                    .release(&candidate.release_id, RequestPriority::BackgroundSync)
                    .await
                {
                    Ok(found) => found,
                    Err(error) => {
                        tracing::warn!(
                            release_mbid = %candidate.release_id,
                            detail = %error.0,
                            "loose import: release lookup failed"
                        );
                        return Err(FolderRun::Waits);
                    }
                };
                chunk_releases.insert(candidate.release_id.clone(), fetched.clone());
                fetched
            };
            let Some(release) = release else {
                continue;
            };
            if owned_groups_present.contains(&release.release_group_id.to_ascii_lowercase()) {
                continue;
            }
            if release.is_various_artists() || !release.secondary_types.is_empty() {
                continue;
            }
            if let Some(track_idx) =
                corroborate_release_track(file, &release, &candidate.recording_id)
            {
                if candidate.is_album {
                    chunk_studio_albums
                        .entry(release.id.to_ascii_lowercase())
                        .or_insert_with(|| release.clone());
                }
                return Ok(FileResolution::Proven {
                    release: Box::new(release),
                    track_idx,
                    heard: heard.clone(),
                });
            }
        }

        hold(
            Reason::NoAlbumMatch,
            "No official studio album, EP, or single by this artist matched the song.".to_owned(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn place_loose_release(
        &self,
        job: &JobRecord,
        mut item: ItemRecord,
        folder: &Path,
        landing: &Landing,
        release: &Release,
        paired: &[(usize, usize, HeardAudio)],
        extra_holds: Vec<Fate>,
        already: Vec<String>,
        loose_group_key: &GroupKey,
    ) -> FolderRun {
        let library = self.library.clone();
        let owned = library.owned(&release.release_group_id, None).await;
        let mut batch_files = Vec::with_capacity(paired.len());
        let mut pairing = intake::Pairing::default();
        let mut heard_subset: HashMap<String, HeardAudio> = HashMap::with_capacity(paired.len());
        for (local_idx, (orig_idx, track_idx, heard)) in paired.iter().enumerate() {
            let file = &landing.audio[*orig_idx];
            batch_files.push(intake::IntakeFile {
                file: file.clone(),
                held_for: None,
                set_aside: false,
            });
            let track = &release.tracks[*track_idx];
            let is_owned = owned
                .release_tracks
                .contains(&track.id.to_ascii_lowercase())
                || owned
                    .recordings
                    .contains(&track.recording_id.to_ascii_lowercase());
            if is_owned {
                pairing.owned.push((local_idx, *track_idx));
            } else {
                pairing.import.push((local_idx, *track_idx));
            }
            heard_subset.insert(local_idx.to_string(), heard.clone());
        }
        let batch = intake::IntakeBatch {
            files: batch_files,
            target: intake::Target {
                release: release.clone(),
                join: None,
                asked: Vec::new(),
                require_tag_write: false,
                read_only_tag_reason: None,
                health_replace_ids: std::collections::HashSet::new(),
            },
            origin: intake::Origin::Folder {
                drop_item_id: item.id,
                folders: vec![folder.to_path_buf()],
            },
            gate: intake::Gate::Automatic,
            owner: job.user_id.clone(),
            holders: job.uploader(),
            sidecars: Vec::new(),
            forensics: intake::ForensicsPolicy::default(),
        };
        let placed =
            match intake::place(library.as_ref(), &batch, pairing, Some(heard_subset)).await {
                Ok(placed) => placed,
                Err(deferred) => {
                    let (reason, specifics, told) = put_off(deferred);
                    match told {
                        Reason::JournalUnreadable => return FolderRun::Busy,
                        Reason::LibraryOff => return FolderRun::LibraryOff,
                        Reason::LibraryFolderMissing
                        | Reason::LibraryUnavailable
                        | Reason::AcoustidUnavailable => return FolderRun::Waits,
                        _ => {
                            let detail = specifics.clone().unwrap_or_default();
                            let mut fates: Vec<Fate> = paired
                                .iter()
                                .map(|(orig_idx, track_idx, _)| {
                                    let mut fate =
                                        Fate::held_file(&landing.audio[*orig_idx], reason, &detail);
                                    fate.pairing = track_pairing(release, *track_idx);
                                    fate
                                })
                                .collect();
                            fates.extend(extra_holds);
                            let mut held_item =
                                settled(item, DropItemStatus::NeedsReview, reason, specifics);
                            held_item.staging_paths = already;
                            self.record_with_key(
                                job,
                                &held_item,
                                &fates,
                                None,
                                false,
                                Some(loose_group_key.clone()),
                            )
                            .await;
                            return FolderRun::Done;
                        }
                    }
                }
            };

        let mut done = Counts {
            expected: release.audio_tracks().count(),
            tags_kept: placed.tags_kept,
            ..Counts::default()
        };
        let mut imported_tracks: HashSet<usize> = HashSet::new();
        let mut consumed: Vec<PathBuf> = Vec::new();
        let mut fates: Vec<Fate> = Vec::new();
        let mut first_held: Option<Reason> = None;

        for ((orig_idx, paired_track, _), outcome) in paired.iter().zip(&placed.outcomes) {
            let file = &landing.audio[*orig_idx];
            let path = file.path.clone();
            let (outcome, track, evidence) = match outcome {
                intake::Outcome::Imported {
                    track: Some(track),
                    upgraded,
                } => {
                    done.imported += 1;
                    done.upgraded += usize::from(*upgraded);
                    imported_tracks.insert(*track);
                    consumed.push(path.clone());
                    (FileFate::Imported, Some(*track), None)
                }
                intake::Outcome::Imported { track: None, .. } => {
                    done.bonus += 1;
                    consumed.push(path.clone());
                    (FileFate::Imported, None, None)
                }
                intake::Outcome::AlreadyOwned { track } => {
                    first_held.get_or_insert(Reason::NoBetterThanYours);
                    (
                        FileFate::Held(Reason::NoBetterThanYours, String::new()),
                        Some(*track),
                        None,
                    )
                }
                intake::Outcome::Held {
                    reason,
                    detail,
                    track,
                    evidence,
                    ..
                } => {
                    match reason {
                        Reason::TargetOccupied => done.occupied += 1,
                        Reason::UpgradeBlocked => done.blocked += 1,
                        _ => {}
                    }
                    first_held.get_or_insert(*reason);
                    (
                        FileFate::Held(*reason, detail.clone()),
                        *track,
                        evidence.clone(),
                    )
                }
                intake::Outcome::Untouched => (
                    FileFate::Held(Reason::NoAlbumMatch, String::new()),
                    None,
                    None,
                ),
            };
            let pairing = match outcome {
                FileFate::Held(..) => track_pairing(release, track.unwrap_or(*paired_track)),
                _ => None,
            };
            fates.push(Fate {
                path,
                pairing,
                audio: HeldAudio::from_landed(file),
                outcome,
                evidence,
            });
        }
        fates.extend(extra_holds);
        done.waiting = fates
            .iter()
            .filter(|fate| matches!(fate.outcome, FileFate::Held(..)))
            .count();
        done.covered = release
            .audio_tracks()
            .filter(|(idx, track)| {
                imported_tracks.contains(idx)
                    || owned
                        .release_tracks
                        .contains(&track.id.to_ascii_lowercase())
                    || owned
                        .recordings
                        .contains(&track.recording_id.to_ascii_lowercase())
            })
            .count();
        let placed_count = done.imported + done.bonus;
        let fulfills = done.imported > 0
            && done.covered == done.expected
            && done.expected > 0
            && done.occupied == 0
            && done.blocked == 0;

        item.release_group_mbid = Some(release.release_group_id.clone());
        item.album_title = Some(release.title.clone());
        item.artist_name = Some(release.artist_text());
        item.files_imported = item
            .files_imported
            .saturating_add(i64::try_from(placed_count).unwrap_or(i64::MAX));
        let mut leaving: Vec<String> = consumed
            .iter()
            .map(|path| rel_below(folder, path))
            .collect();
        leaving.extend(already);
        item.staging_paths = leaving;

        let settled_item = item_outcome(item, &fates, first_held, &done, 0, fulfills);
        let outcome = self
            .record_with_key(
                job,
                &settled_item,
                &fates,
                None,
                false,
                Some(loose_group_key.clone()),
            )
            .await;
        if outcome.written && placed_count > 0 && !release.id.is_empty() {
            self.after_import(job, release, placed_count, fulfills)
                .await;
        }
        self.publish(job.user_id.as_deref(), &job.id);
        FolderRun::Done
    }
}
