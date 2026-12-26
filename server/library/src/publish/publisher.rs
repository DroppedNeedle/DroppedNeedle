//! Staged publisher: prepare, publish, catalog commit, cleanup.
//!
//! Apply consumes the exact sealed preview. Every phase runs its
//! gates first: capability, collision, snapshot, journal, validation,
//! catalog commit, cleanup, and cache invalidation. Manual Apply
//! rejects stale file, identity, profile, or policy state before a
//! single byte moves; late collisions and catalog failures compensate
//! instead of leaving half-renamed bundles.
//!
//! Crash injection (`CrashPoint`) stops the protocol between durable
//! steps so the tests can prove that restart recovery always resumes
//! or compensates. Production never sets a crash point.

use crate::identity::ReleaseIdentity;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

use droppedneedle_kernel::db::{CancelFlag, Db, Durable, DurableLane, Lane};
use droppedneedle_kernel::jobs::queue::{JobError, JobQueue};
use rusqlite::{Connection, OptionalExtension};

use super::journal::{
    FileJournal, JournalKind, JournalReplacement, JournalState, JournalStore, JournalWriter,
    MgmtState,
};
use super::paths::Sandbox;
use super::planner::{
    AlbumJoin, CapabilityGate, CollisionGate, CommitSeal, DiskPreflight, JoinedTrack, PlanBundle,
    SealError, SealRecheck, SealedPreview, SpaceProbe,
};
use super::snapshots::{BlobOwner, BlobStore, SnapshotStore, sha256_hex};
use super::step::{AdoptionFrom, Advanced, Hooks, Run};
use super::tags_seam::TagDocument;
use super::{PublishError, paths};
use crate::scan::models::Availability;
use droppedneedle_kernel::clock::Clock;

/// Parsed metadata cached from `save_in_place_with_bytes` (or crash-recovery
/// fallback) for an inline catalog refresh inside `commit_bundle`.
#[derive(Debug, Clone)]
pub(crate) struct StagedTrackMeta {
    pub tag: crate::tags::AudioTag,
    pub header: crate::tags::HeaderInfo,
    pub audio_verified_unchanged: bool,
}

/// One track row in the atomic catalog commit.
#[derive(Debug, Clone)]
pub struct TrackCommit {
    /// Stable local track id.
    pub track_id: String,
    /// Adopted root and relative path.
    pub root_id: String,
    pub rel_path: String,
    /// Adopted absolute path, stored as the track's `file_path`.
    pub file_path: String,
    /// SHA-256 the catalog must record.
    pub fingerprint: String,
    /// Where the write read the file it replaces, and the SHA-256 it
    /// verified there. The commit keeps the app's old record instead of
    /// `fingerprint` when those bytes were changed since the app wrote
    /// them (see [`super::record::written_after`]).
    pub source: Option<(String, String)>,
    pub source_sha256: Option<String>,
    /// How the commit records the track, kept as its last outcome.
    pub mgmt_state: MgmtState,
    /// The track is new to the catalog: index the published file instead
    /// of moving an existing row (see [`MgmtState::Imported`]).
    pub adopt: Option<super::planner::Adoption>,
    /// The track whose file this one replaced at its destination, retired
    /// in the same commit, and where in the recycle bin that file goes.
    pub replaces: Option<(String, String)>,
    /// What an adopted file indexes as, read from the published file
    /// before the commit's transaction by [`read_adopted`].
    pub indexed: Option<crate::scan::store::CommitIndexedItem>,
    /// The placed file's stat revision as a scan spells it, read by
    /// [`read_non_adopted_before_commit`] for a bundle written from the
    /// album's match; `None` otherwise.
    pub placed_stat: Option<String>,
    /// The placed file's `lstat` metadata, read before the commit's
    /// transaction so `commit_bundle` keeps `local_tracks` fresh inline.
    pub placed_file_stat: Option<paths::FileStat>,
    /// Whether `commit_bundle` should advance `local_tracks.stat_revision` to
    /// the placed file's stat (and carry forward analyses). True only when
    /// `source_fresh` holds AND (`!tags_changed || from_match`); false for
    /// user tag edits, undos, and writes over unscanned outside changes so the
    /// next scan still refreshes and re-identifies.
    pub sync_stat: bool,
    /// True iff the live source file's stat matched `sealed.stat_revision`
    /// (`S2 == S1`) when this publish was recorded (and re-verified in
    /// `prepare()`). Fails closed to `false` on adopted items, missing or
    /// pre-upgrade plan items, or externally edited sources.
    pub source_fresh: bool,
    /// Parsed tags and header for tag-edited tracks so `commit_bundle`
    /// refreshes metadata inline without waiting for a rescan.
    pub(crate) refreshed_meta: Option<StagedTrackMeta>,
    /// The rows a track that is not adopted was sealed against. The commit
    /// refuses the bundle when they moved, or when there is no seal.
    pub sealed: Option<CommitSeal>,
    /// The release track an imported file was matched to, as its plan item
    /// journaled it: what the commit seals as the file's identity. Set only
    /// with `adopt`.
    pub identity: Option<ReleaseIdentity>,
}

/// One committed sidecar move or rewrite inside a bundle, applied atomically
/// to `library_publish_sidecar_baselines` during `commit_bundle`.
#[derive(Debug, Clone)]
pub struct SidecarCommit {
    pub track_id: String,
    pub source_root: String,
    pub source_rel: String,
    pub dest_root: String,
    pub dest_rel: String,
    pub original_sha256: String,
    pub original_size_bytes: u64,
    pub rewritten: bool,
}

/// The single-transaction catalog bundle commit.
#[derive(Debug, Clone)]
pub struct BundleCommit {
    /// Bundle id for history and invalidation.
    pub bundle_id: String,
    /// Track adoptions in this bundle.
    pub tracks: Vec<TrackCommit>,
    /// The tracks a removal marks missing, checked against their seals.
    pub removal: Option<super::planner::Removal>,
    /// The tracks a put-back indexes again.
    pub put_back: Option<super::put_back::PutBackCommit>,
    /// Sidecars committed by non-adopted tracks in this bundle.
    pub sidecars: Vec<SidecarCommit>,
    /// True when this bundle was written from the album's match
    /// ([`PlanBundle::from_match`]).
    pub from_match: bool,
    /// True when this bundle is an Undo apply (advances existing sidecar
    /// baselines without inserting brand-new baseline rows).
    pub commit_as_undone: bool,
}

/// Queue what a committed bundle asks to run after it, on the commit's own
/// transaction: a removed album's clean-up. A refusal fails the commit, so
/// the removal and its clean-up land together or not at all.
pub(super) fn enqueue_after_commit(
    tx: &rusqlite::Transaction<'_>,
    jobs: &JobQueue,
    commit: &BundleCommit,
    clock: &dyn Clock,
) -> Result<(), PublishError> {
    let Some(removed) = commit
        .removal
        .as_ref()
        .and_then(|removal| removal.album_removed.as_ref())
    else {
        return Ok(());
    };
    super::planner::AlbumRemovedJob::enqueue(tx, jobs, &commit.bundle_id, removed, clock.now_secs())
        .map_err(|error| match error {
            JobError::Db(db) => PublishError::from(db),
            other => PublishError::Store(other.to_string()),
        })
}

/// The catalog revision: a change counter bumped once by every commit that
/// changes catalog rows. Read caches key on it, so such a commit
/// invalidates them.
pub fn read_revision(conn: &Connection) -> Result<u64, PublishError> {
    let rev: i64 = conn.query_row(crate::publish::sql::READ_REVISION.text(), [], |row| {
        row.get(0)
    })?;
    Ok(rev as u64)
}

/// Where a track is, and what the publisher last wrote to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub root_id: String,
    pub rel_path: String,
    /// The SHA-256 the publisher last wrote; empty for a track it never
    /// wrote.
    pub published_sha256: String,
    /// The track's last management outcome, when it has one.
    pub last_outcome: Option<String>,
}

/// Locate a track in `local_tracks`, with its management state from
/// `library_track_management_state`.
pub fn locate(conn: &Connection, track_id: &str) -> Result<Option<Located>, PublishError> {
    conn.query_row(
        crate::publish::sql::LOCATE.text(),
        rusqlite::params![track_id],
        |row| {
            let row = crate::publish::sql::LocateRow::read(row)?;
            Ok(Located {
                root_id: row.root_id,
                rel_path: row.relative_path,
                published_sha256: row.applied_projection_hash,
                last_outcome: row.last_outcome.filter(|outcome| !outcome.is_empty()),
            })
        },
    )
    .optional()
    .map_err(PublishError::from)
}

/// Commit one bundle: check every moved track's rows are still as
/// sealed, move every track row (and its album's root) to its
/// published location, and bump the catalog revision once. A file added
/// with no track, or its undo, moves no row and skips the bump. Track and
/// album ids stay as they are. Files an import fetched for a library
/// album join it, and are placed on its edition in the same
/// transaction. An import's match is sealed in it too
/// ([`crate::identity::adopt_import`]).
pub(super) fn commit_bundle(
    tx: &Durable<'_>,
    commit: &BundleCommit,
    clock: &dyn Clock,
    retargeter: &dyn crate::corrections::continuation::TrackRetargeter,
) -> Result<(), PublishError> {
    let conn: &Connection = tx;
    // The folders the bundle made hold its files now: no unwind removes
    // them.
    super::folders::forget(conn, &commit.bundle_id)?;
    // A file added with no track, or its undo: no catalog row moves.
    if commit.tracks.is_empty() && commit.removal.is_none() && commit.put_back.is_none() {
        return Ok(());
    }
    // Before any row moves: a removal in this commit takes files off the
    // copy it reads.
    check_copy_seals(conn, commit)?;
    if let Some(removal) = &commit.removal {
        super::remove::commit(conn, &commit.bundle_id, removal, clock.now_secs())?;
    }
    if let Some(put_back) = &commit.put_back {
        super::put_back::commit(conn, &commit.bundle_id, put_back, clock.now_secs())?;
    }
    // The bundle's own rows, read in this transaction: a scan or an
    // identification that changed one since the seal refuses the
    // whole bundle before any row moves. Adoptions have no rows yet.
    let sealed: Vec<(&str, Option<&CommitSeal>)> = commit
        .tracks
        .iter()
        .filter(|track| track.adopt.is_none())
        .map(|track| (track.track_id.as_str(), track.sealed.as_ref()))
        .collect();
    if let Some(moved) = super::planner::first_moved(conn, &sealed)? {
        return Err(changed_under(moved, &commit.bundle_id));
    }
    crate::catalog_revision::bump_catalog(conn)?;
    let now = clock.now_secs();
    // `written_sha256` is the app's record of the bytes it placed: a
    // file that no longer has them was changed outside the app. A write
    // over a file already changed outside (a person's rename, say)
    // keeps the old record, so the change stays the user's. Judged
    // before any row of the bundle moves.
    let mut written = Vec::with_capacity(commit.tracks.len());
    for track in &commit.tracks {
        written.push(if track.adopt.is_some() {
            Some(track.fingerprint.clone())
        } else {
            super::record::written_after(
                conn,
                &track.track_id,
                track
                    .source
                    .as_ref()
                    .map(|(root, rel)| (root.as_str(), rel.as_str())),
                track.source_sha256.as_deref(),
                &track.fingerprint,
            )?
        });
    }
    // Joined files to place, by album, with the release they join.
    let mut placing: BTreeMap<String, (String, Vec<(String, JoinedTrack)>)> = BTreeMap::new();
    let mut imported = Vec::new();
    // Pass 0: retire replaced tracks first so their (root_id, relative_path)
    // slots are free before moving tracks claim destinations.
    for track in &commit.tracks {
        if let Some((replaced, recycle_to)) = &track.replaces {
            retire_replaced(conn, &commit.bundle_id, track, replaced, recycle_to, now)?;
        }
    }
    // Pass 1: park every moving (non-adopted) track whose path changes on a
    // hidden path inside this single transaction so intra-bundle swaps and
    // shift chains never collide on UNIQUE(root_id, relative_path) or
    // trigger false `give_up_destination` refusals against sibling tracks.
    for track in &commit.tracks {
        if track.adopt.is_some() {
            continue;
        }
        let path_changes = track.source.as_ref().is_some_and(|(src_root, src_rel)| {
            src_root != &track.root_id || src_rel != &track.rel_path
        });
        if !path_changes {
            continue;
        }
        let parked_rel = format!(
            "{}commit/{}/{}",
            super::HIDDEN_PREFIX,
            commit.bundle_id,
            track.track_id
        );
        let parked_path = parked_rel.clone();
        conn.prepare_cached(crate::publish::sql::PARK_TRACK_PLACE.text())?
            .execute(rusqlite::params![
                track.track_id,
                parked_rel,
                parked_path,
                sha256_hex(parked_rel.as_bytes()),
            ])?;
    }
    // Pass 2: give up any non-bundle dead occupants, then write final track
    // placements (bumping row_revision once) and adopt new tracks.
    let mut moved_albums: Vec<(&str, &str)> = Vec::new();
    let mut synced_album_tracks: Vec<crate::scan::sqlite_store::PublishedAlbumTrack> = Vec::new();
    // Adopted albums by the people whose libraries they join.
    let mut held_for: Vec<(&[crate::holdings::Holder], Vec<String>)> = Vec::new();
    for (track, written) in commit.tracks.iter().zip(&written) {
        if let Some(adoption) = &track.adopt {
            let (joined, album_id) = adopt_track(conn, track, adoption)?;
            if !adoption.holders.is_empty() {
                let holders = adoption.holders.as_slice();
                match held_for.iter_mut().find(|(those, _)| *those == holders) {
                    Some((_, albums)) => {
                        if !albums.contains(&album_id) {
                            albums.push(album_id);
                        }
                    }
                    None => held_for.push((holders, vec![album_id])),
                }
            }
            if let Some(identity) = &track.identity {
                imported.push(crate::identity::ImportedFile {
                    track_id: &track.track_id,
                    identity,
                    joined: joined.is_some(),
                    set_aside: adoption.set_aside,
                });
            }
            if let (Some(joined), Some(join), Some(on)) = (joined, &adoption.join, &adoption.track)
                && joined.placed
            {
                placing
                    .entry(joined.album_id)
                    .or_insert_with(|| (join.release_mbid.clone(), Vec::new()))
                    .1
                    .push((track.track_id.clone(), on.clone()));
            }
        } else {
            let old_stat: Option<crate::publish::sql::TrackCommitStatRow> = conn
                .prepare_cached(crate::publish::sql::TRACK_COMMIT_STAT.text())?
                .query_row(
                    rusqlite::params![track.track_id],
                    crate::publish::sql::TrackCommitStatRow::read,
                )
                .optional()?;
            give_up_destination(conn, track)?;
            let tags_changed = track.source_sha256.as_deref() != Some(track.fingerprint.as_str());
            let rel_path_changed = track
                .source
                .as_ref()
                .is_some_and(|(_, src_rel)| src_rel != &track.rel_path);
            let folder_grouped_move = track.refreshed_meta.is_none()
                && rel_path_changed
                && old_stat.as_ref().is_some_and(|row| {
                    !row.album_grouping_locked
                        && row.album_grouping_source
                            != Some(crate::scan::models::GroupingSource::Manual)
                        && row.album_grouping_key.contains('\0')
                });
            let stat_action = match (
                track.sync_stat
                    && !(tags_changed && track.refreshed_meta.is_none())
                    && !folder_grouped_move,
                track.placed_file_stat,
            ) {
                (true, Some(stat)) => crate::scan::sqlite_store::PublishedStatAction::Set(stat),
                _ => {
                    let must_invalidate = !track.source_fresh
                        || track.placed_file_stat.is_none()
                        || (tags_changed && track.refreshed_meta.is_none())
                        || folder_grouped_move
                        || match (old_stat.as_ref(), track.placed_file_stat) {
                            (Some(old), Some(placed)) => stat_collides_with_db(old, placed),
                            _ => true,
                        };
                    if must_invalidate {
                        crate::scan::sqlite_store::PublishedStatAction::Invalidate
                    } else {
                        crate::scan::sqlite_store::PublishedStatAction::Keep
                    }
                }
            };
            if let Some(meta) = &track.refreshed_meta {
                let Some(album_track) = crate::scan::sqlite_store::refresh_published_track(
                    conn,
                    &track.track_id,
                    &track.root_id,
                    &track.rel_path,
                    &track.file_path,
                    &sha256_hex(track.rel_path.as_bytes()),
                    stat_action,
                    &meta.tag,
                    &meta.header,
                    now,
                )?
                else {
                    return Err(PublishError::Catalog(
                        format!("track {} is not in the catalog", track.track_id).into(),
                    ));
                };
                if commit.from_match {
                    synced_album_tracks.push(album_track);
                }
            } else {
                move_track_row(conn, track, stat_action)?;
            }
            let audio_unchanged = track.adopt.is_none()
                && track.replaces.is_none()
                && (!tags_changed
                    || track
                        .refreshed_meta
                        .as_ref()
                        .is_some_and(|meta| meta.audio_verified_unchanged));
            if let (Some(old), Some(stat)) = (old_stat.as_ref(), track.placed_file_stat) {
                let is_set = matches!(
                    stat_action,
                    crate::scan::sqlite_store::PublishedStatAction::Set(_)
                );
                let new_rev = crate::scan::exact_stat_revision(stat.size, stat.mtime_ns);
                if audio_unchanged && (is_set || (folder_grouped_move && track.sync_stat)) {
                    crate::loudness::carry_forward_stat(
                        conn,
                        &track.track_id,
                        &old.stat_revision,
                        &new_rev,
                    )?;
                    crate::sound::carry_forward_stat(
                        conn,
                        &track.track_id,
                        &old.stat_revision,
                        &new_rev,
                    )?;
                } else if is_set && !audio_unchanged && old.stat_revision == new_rev {
                    crate::loudness::invalidate_stat(conn, &track.track_id, &old.stat_revision)?;
                    crate::sound::invalidate_stat(conn, &track.track_id, &old.stat_revision)?;
                }
            }
            moved_albums.push((&track.track_id, &track.root_id));
        }
        conn.prepare_cached(crate::publish::sql::COMMIT_BUNDLE.text())?
            .execute(rusqlite::params![
                track.track_id,
                track.root_id,
                track.fingerprint,
                track.mgmt_state.as_str(),
                crate::clock::ms(now),
                written,
                track.placed_stat
            ])?;
    }
    for (holders, albums) in held_for {
        let _ = crate::holdings::land(conn, &albums, holders, crate::clock::ms(now))?;
    }
    if !synced_album_tracks.is_empty() {
        crate::scan::sqlite_store::sync_published_album_groupings(conn, &synced_album_tracks, now)?;
    }
    // Pass 3: update album root_id after every track in the bundle has
    // moved, so cross-root album moves always see all sibling tracks in the
    // new root.
    if !moved_albums.is_empty() {
        let mut move_album_root =
            conn.prepare_cached(crate::publish::sql::MOVE_ALBUM_ROOT.text())?;
        for (track_id, root_id) in moved_albums {
            move_album_root.execute(rusqlite::params![track_id, root_id])?;
        }
    }
    for (album, (release, files)) in &placing {
        crate::edition::choice::place_imported(tx, album, release, files, now, retargeter)?;
    }
    // After the placements: a person's edition keeps them, and the
    // seal never writes over a person's rows.
    if !imported.is_empty() {
        crate::identity::adopt_import_retargeting(tx, &imported, now, retargeter)?;
    }
    if !commit.sidecars.is_empty() {
        let now_ms = crate::clock::ms(now);
        let baseline_refs = super::snapshots::BaselineStore::new(conn).commit_sidecars(
            &commit.sidecars,
            commit.commit_as_undone,
            now_ms,
        )?;
        let snapshots = SnapshotStore::new(conn);
        for (track_id, sha) in baseline_refs {
            snapshots.add_ref(&sha, BlobOwner::Baseline, &track_id)?;
        }
    }
    Ok(())
}

/// Mark a track missing so streaming and search stay accurate when
/// committed bytes cannot be recovered.
pub(super) fn mark_missing(
    conn: &Connection,
    track_id: &str,
    clock: &dyn Clock,
) -> Result<(), PublishError> {
    conn.execute(
        crate::publish::sql::MARK_MISSING.text(),
        rusqlite::params![track_id, clock.now_ms()],
    )?;
    crate::catalog_revision::bump_catalog(conn)?;
    Ok(())
}

/// Retire the track whose file a commit replaced: it stays in the
/// catalog as a missing track whose file is in the recycle bin. When the
/// file that took its place is on the same album and mapped to the same
/// release track, the end of the next scan moves its plays, favorites and
/// playlist entries to that track and its id opens it. Its path
/// moves to a hidden name under the bundle, so the new file can hold the
/// real one. A track no longer where the plan saw it changed under the
/// bundle, and the commit fails.
fn retire_replaced(
    conn: &Connection,
    bundle_id: &str,
    track: &TrackCommit,
    replaced: &str,
    recycle_to: &str,
    now: f64,
) -> Result<(), PublishError> {
    let retired = format!(
        "{}replaced/{}/{}",
        super::HIDDEN_PREFIX,
        track.track_id,
        track.rel_path
    );
    let retired_rows = conn.execute(
        crate::publish::sql::RETIRE_REPLACED_TRACK.text(),
        rusqlite::params![
            replaced,
            track.root_id,
            track.rel_path,
            retired,
            crate::clock::ms(now),
            recycle_to,
            sha256_hex(retired.as_bytes())
        ],
    )?;
    if retired_rows == 0 {
        return Err(changed_under(replaced, bundle_id));
    }
    // Its file is in the recycle bin: no record of it may make a file on
    // its album look like it took its place.
    conn.execute(
        crate::publish::sql::FORGET_REPLACED_STATE.text(),
        rusqlite::params![replaced],
    )?;
    Ok(())
}

/// The commit's refusal of a track whose rows changed since the plan.
fn changed_under(track_id: &str, bundle_id: &str) -> PublishError {
    PublishError::Catalog(format!("track {track_id} changed under bundle {bundle_id}").into())
}

/// Free the destination of a track the commit moves. The file is already
/// placed there and placement refuses a taken name, so another row still
/// on that path describes a file that is gone. A missing or excluded row
/// gives the path up for a hidden name of its own and keeps everything
/// else: its id, availability, `missing_at`, album and record. A row
/// the catalog still lists as indexed fails the commit until a scan has
/// seen its file go.
fn give_up_destination(conn: &Connection, track: &TrackCommit) -> Result<(), PublishError> {
    let occupant: Option<(String, Availability)> = conn
        .query_row(
            crate::publish::sql::GIVE_UP_DESTINATION.text(),
            rusqlite::params![track.root_id, track.rel_path, track.track_id],
            |row| {
                let row = crate::publish::sql::TrackAvailability::read(row)?;
                Ok((row.id, row.availability))
            },
        )
        .optional()?;
    let Some((occupant, availability)) = occupant else {
        return Ok(());
    };
    if availability == Availability::Indexed {
        return Err(PublishError::Catalog(
            format!(
                "track {occupant} is still listed at the destination of track {}",
                track.track_id
            )
            .into(),
        ));
    }
    give_up(conn, &occupant, &track.rel_path, &track.file_path)?;
    tracing::info!(
        track_id = %occupant,
        placed = %track.track_id,
        "a track whose file is gone gave up its path"
    );
    Ok(())
}

/// Move the row of `occupant`, whose file is gone, off `rel_path` onto a
/// hidden name of its own under the same root, keeping everything else.
/// `file_path` is the absolute path of the file now placed at `rel_path`,
/// which names the root.
pub(super) fn give_up(
    conn: &Connection,
    occupant: &str,
    rel_path: &str,
    file_path: &str,
) -> Result<(), PublishError> {
    let hidden = format!("{}gone/{}/{}", super::HIDDEN_PREFIX, occupant, rel_path);
    // The hidden name under the same root, so the old row never points
    // at the file placed on its old path.
    let depth = Path::new(rel_path).components().count();
    let root_dir = Path::new(file_path)
        .ancestors()
        .nth(depth)
        .ok_or_else(|| PublishError::Catalog(format!("{rel_path} has no root").into()))?;
    let hidden_path = root_dir.join(&hidden).to_string_lossy().into_owned();
    conn.prepare_cached(super::sql::TRACK_SET_PATH.text())?
        .execute(rusqlite::params![
            occupant,
            hidden,
            hidden_path,
            sha256_hex(hidden.as_bytes())
        ])?;
    Ok(())
}

/// True if `placed` would be classified as `Verdict::Unchanged` against `old`
/// under `scan::sqlite_store::catalog::classify` rules (exact revision string
/// match, or legacy/unclassified same-size match within `legacy_mtime_eps_seconds`).
fn stat_collides_with_db(
    old: &crate::publish::sql::TrackCommitStatRow,
    placed: paths::FileStat,
) -> bool {
    let placed_rev = crate::scan::exact_stat_revision(placed.size, placed.mtime_ns);
    if old.stat_revision == placed_rev {
        return true;
    }
    match old.stat_revision_kind {
        crate::scan::store::RevisionKind::Exact => false,
        crate::scan::store::RevisionKind::LegacyFloat
        | crate::scan::store::RevisionKind::LegacyReview
        | crate::scan::store::RevisionKind::Unclassified => {
            let placed_mtime = placed.mtime_ns as f64 / 1_000_000_000.0;
            let saved_mtime = old.file_mtime_ns as f64 / 1_000_000_000.0;
            let band = crate::scan::legacy_mtime_eps_seconds(placed_mtime);
            old.file_size_bytes == placed.size as i64 && (placed_mtime - saved_mtime).abs() <= band
        }
    }
}

/// Move an existing track row to its published location, refreshing file stat
/// columns inline without touching genre/availability/album columns so no
/// triggers fire on a pure move. Album root updates run in Pass 3 after all
/// moving tracks in the bundle have landed.
fn move_track_row(
    conn: &Connection,
    track: &TrackCommit,
    stat_action: crate::scan::sqlite_store::PublishedStatAction,
) -> Result<(), PublishError> {
    let path_hash = sha256_hex(track.rel_path.as_bytes());
    let moved = match stat_action {
        crate::scan::sqlite_store::PublishedStatAction::Set(stat) => {
            let stat_rev = crate::scan::exact_stat_revision(stat.size, stat.mtime_ns);
            conn.prepare_cached(crate::publish::sql::WRITE_TRACK_PLACE.text())?
                .execute(rusqlite::params![
                    track.track_id,
                    track.root_id,
                    track.rel_path,
                    track.file_path,
                    path_hash,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat_rev,
                ])?
        }
        crate::scan::sqlite_store::PublishedStatAction::Keep => conn
            .prepare_cached(crate::publish::sql::WRITE_TRACK_PLACE_NO_STAT.text())?
            .execute(rusqlite::params![
                track.track_id,
                track.root_id,
                track.rel_path,
                track.file_path,
                path_hash,
            ])?,
        crate::scan::sqlite_store::PublishedStatAction::Invalidate => conn
            .prepare_cached(crate::publish::sql::WRITE_TRACK_PLACE_INVALIDATE_STAT.text())?
            .execute(rusqlite::params![
                track.track_id,
                track.root_id,
                track.rel_path,
                track.file_path,
                path_hash,
            ])?,
    };
    if moved != 1 {
        return Err(PublishError::Catalog(
            format!("track {} is not in the catalog", track.track_id).into(),
        ));
    }
    Ok(())
}

/// The album files fetched for a library copy go to: the copy, followed
/// to the album it was merged into, while it still names the join's
/// release (`placed`) or another release of its group. `None` when the
/// album is gone, has no MusicBrainz identity or names another group: the
/// files are then filed by their tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JoinedAlbum {
    pub album_id: String,
    pub placed: bool,
}

pub(crate) fn joined_album(
    conn: &Connection,
    join: &AlbumJoin,
) -> rusqlite::Result<Option<JoinedAlbum>> {
    let found = conn
        .query_row(
            crate::publish::sql::JOINED_ALBUM.text(),
            rusqlite::params![join.album_id, join.release_mbid, join.release_group_mbid],
            crate::publish::sql::JoinedAlbumRow::read,
        )
        .optional()?;
    let Some(row) = found else {
        return Ok(None);
    };
    Ok(if row.release_named {
        Some(JoinedAlbum {
            album_id: row.id,
            placed: true,
        })
    } else if row.group_named {
        Some(JoinedAlbum {
            album_id: row.id,
            placed: false,
        })
    } else {
        None
    })
}

/// The library folder and the one folder in it that hold the album's
/// indexed files on `disc` (all of its indexed files when none is on that
/// disc). `None` when they sit in several folders or at the top of a
/// library folder.
pub(crate) fn copy_folder(
    conn: &Connection,
    album_id: &str,
    disc: u32,
) -> rusqlite::Result<Option<(String, String)>> {
    let rows: Vec<(String, String, i64)> = conn
        .prepare(crate::publish::sql::COPY_FOLDER.text())?
        .query_map(rusqlite::params![album_id], |row| {
            let row = crate::publish::sql::CopyFolderRow::read(row)?;
            Ok((row.root_id, row.relative_path, row.disc_number))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let disc = i64::from(disc.max(1));
    let on_disc: Vec<&(String, String, i64)> =
        rows.iter().filter(|row| row.2.max(1) == disc).collect();
    let files = if on_disc.is_empty() {
        rows.iter().collect()
    } else {
        on_disc
    };
    let mut folders = files.iter().map(|(root, rel, _)| {
        let folder = Path::new(rel)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_default();
        (root.as_str(), folder)
    });
    let Some(first) = folders.next() else {
        return Ok(None);
    };
    let one = folders.all(|folder| folder == first);
    Ok((one && !first.1.is_empty()).then(|| (first.0.to_owned(), first.1)))
}

/// Refuse the bundle when a file's joined copy no longer sits where its
/// placement read it: the file would be on that album in the wrong folder.
/// A join import planning chose for the copy on the import's release is
/// refused too once that copy no longer names the release.
fn check_copy_seals(conn: &Connection, commit: &BundleCommit) -> Result<(), PublishError> {
    for track in &commit.tracks {
        let Some(adoption) = &track.adopt else {
            continue;
        };
        let (Some(join), Some(seal)) = (&adoption.join, &adoption.copy_seal) else {
            continue;
        };
        let joined = joined_album(conn, join)?;
        let left_release = join.exact && !joined.as_ref().is_some_and(|joined| joined.placed);
        let folder = match joined {
            Some(joined) => copy_folder(conn, &joined.album_id, seal.disc)?,
            None => None,
        };
        if left_release || folder != seal.folder {
            return Err(PublishError::JoinChanged(
                format!(
                    "the album of track {} moved while it was being written",
                    track.track_id
                )
                .into(),
            ));
        }
    }
    Ok(())
}

/// Add a file the bundle brought into the library: index the published
/// file from its own tags and header, exactly as a scan would, at the
/// track id the plan pinned. A file fetched for a library album joins it
/// (see [`joined_album`]) and is locked there, as the album tools' move
/// locks a track, so a later scan does not refile it by its tags. With a
/// join, a row at the destination that the plan did not adopt gives up
/// its path first ([`give_up_destination`]); a row it did adopt must
/// still be on the joined album, and loses the track identity of the file
/// it held. Answers where the file joined.
fn adopt_track(
    conn: &Connection,
    track: &TrackCommit,
    adoption: &super::planner::Adoption,
) -> Result<(Option<JoinedAlbum>, String), PublishError> {
    use crate::scan::sqlite_store::Adopted;

    let joined = match &adoption.join {
        Some(join) => joined_album(conn, join)?,
        None => None,
    };
    if adoption.join.is_some() {
        let at_path: Option<(String, String)> = conn
            .query_row(
                crate::publish::sql::TRACK_AT_PATH.text(),
                rusqlite::params![track.root_id, track.rel_path],
                |row| {
                    let row = crate::publish::sql::TrackAtPath::read(row)?;
                    Ok((row.id, row.local_album_id))
                },
            )
            .optional()?;
        match at_path {
            Some((id, album)) if id == track.track_id => {
                if joined
                    .as_ref()
                    .is_none_or(|joined| joined.album_id != album)
                {
                    return Err(PublishError::Catalog(
                        format!("track {id} is no longer on the album it was fetched for").into(),
                    ));
                }
                // It described the file this one replaced.
                crate::identity::release_track(conn, &id)?;
            }
            Some(_) => give_up_destination(conn, track)?,
            None => {}
        }
    }

    let item = track.indexed.as_ref().ok_or_else(|| {
        PublishError::Catalog(
            format!("track {} was not read before its commit", track.track_id).into(),
        )
    })?;
    let adopted = crate::scan::sqlite_store::adopt_file(
        conn,
        item,
        &Adopted {
            track_id: &track.track_id,
            album_id: joined.as_ref().map(|joined| joined.album_id.as_str()),
        },
    )?;
    if adopted.track_id != track.track_id {
        return Err(PublishError::Catalog(
            format!(
                "imported file took track {}, not the planned {}",
                adopted.track_id, track.track_id
            )
            .into(),
        ));
    }
    if joined.is_some() {
        conn.prepare_cached(crate::publish::sql::LOCK_TRACK_MEMBERSHIP.text())?
            .execute(rusqlite::params![adopted.track_id])?;
    }
    // Provenance, as v2 recorded it: how the file came in, and which
    // download (if any) brought it.
    conn.prepare_cached(crate::publish::sql::SET_TRACK_INGEST.text())?
        .execute(rusqlite::params![
            adopted.track_id,
            adoption.download_task_id,
            adoption.source_path,
            adoption.ingest_source
        ])?;
    Ok((joined, adopted.album_id))
}

/// Read each adopted file of a commit before its transaction: what the
/// catalog indexes it as, exactly as a scan would. The transaction then
/// never waits on a disk or a share.
pub(super) fn read_adopted(
    tracks: &mut [TrackCommit],
    clock: &dyn Clock,
) -> Result<(), PublishError> {
    for track in tracks.iter_mut() {
        let Some(adoption) = &track.adopt else {
            continue;
        };
        track.indexed = Some(index_file(
            &track.root_id,
            &track.rel_path,
            Path::new(&track.file_path),
            adoption.policy,
            &adoption.policy_revision,
            clock,
        )?);
    }
    Ok(())
}

/// Collect `lstat` metadata (and parsed tags for tag-edited tracks) for every
/// non-adopted track before the commit transaction opens, so `commit_bundle`
/// never performs filesystem I/O while holding `WriteLane`.
///
/// - Pure moves (`source_sha256 == Some(fingerprint)`): `lstat` only, 0 file
///   reads.
/// - Tag-edited tracks: `lstat` + cached [`StagedTrackMeta`] from `prepare`
///   (0 file reads), or a pre-tx `read_scan_metadata` fallback on crash
///   recovery with `audio_verified_unchanged = false`.
pub(super) fn read_non_adopted_before_commit(
    tracks: &mut [TrackCommit],
    from_match: bool,
    staged_meta: &BTreeMap<String, StagedTrackMeta>,
) {
    let mut any_tag_read_failed = false;
    for track in tracks.iter_mut().filter(|track| track.adopt.is_none()) {
        match paths::FileStat::read(Path::new(&track.file_path)) {
            Ok(stat) => {
                track.placed_file_stat = Some(stat);
                if from_match && track.source_fresh {
                    track.placed_stat =
                        Some(crate::scan::exact_stat_revision(stat.size, stat.mtime_ns));
                } else {
                    track.placed_stat = None;
                }
            }
            Err(error) => {
                tracing::warn!(
                    track_id = %track.track_id,
                    %error,
                    "the placed file's stat was not read; the next scan reads it as any change"
                );
                track.placed_file_stat = None;
                track.placed_stat = None;
            }
        }
        let tags_changed = track.source_sha256.as_deref() != Some(track.fingerprint.as_str());
        track.sync_stat = track.source_fresh && (!tags_changed || from_match);
        if !tags_changed {
            continue;
        }
        if let Some(meta) = staged_meta.get(&track.track_id) {
            track.refreshed_meta = Some(meta.clone());
            continue;
        }
        // Crash-recovery fallback: no in-memory `StagedTrackMeta` survived,
        // so read tags from the placed file once before the write transaction.
        let path = Path::new(&track.file_path);
        if let Ok(format) = crate::tags::format_for_path(path)
            && let Some(file) = crate::tags::TrackFile::in_library(path, &track.rel_path)
        {
            match crate::tags::read::read_scan_metadata(file, format) {
                Ok((tag, header)) => {
                    track.refreshed_meta = Some(StagedTrackMeta {
                        tag,
                        header,
                        audio_verified_unchanged: false,
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        track_id = %track.track_id,
                        %error,
                        "recovered tag-edited file unreadable before commit; next scan will refresh it"
                    );
                }
            }
        }
        if track.refreshed_meta.is_none() {
            any_tag_read_failed = true;
        }
    }
    if any_tag_read_failed {
        for track in tracks.iter_mut().filter(|track| track.adopt.is_none()) {
            track.sync_stat = false;
            track.placed_stat = None;
        }
    }
}

/// Verify the opened source descriptor still matches the planned bytes and,
/// when this item's scanned stat matched at publish start, the pinned stat.
fn verify_staged_source(
    item: &super::planner::PlanItem,
    read: &paths::Hashed,
) -> Result<(), PublishError> {
    if read.size != item.fingerprint.size || read.sha256 != item.fingerprint.sha256 {
        return Err(PublishError::Validation(
            format!("source for track {} changed after planning", item.track_id).into(),
        ));
    }
    if item.source_stat_matches_scanned()
        && crate::scan::exact_stat_revision(read.stat.size, read.stat.mtime_ns)
            != item.source_stat_revision.as_deref().unwrap_or_default()
    {
        return Err(PublishError::Validation(
            format!(
                "source stat for track {} changed after planning",
                item.track_id
            )
            .into(),
        ));
    }
    Ok(())
}

/// What the published file at `path` (`root_id:rel_path`) indexes as,
/// read exactly as a scan would.
pub(super) fn index_file(
    root_id: &str,
    rel_path: &str,
    path: &Path,
    policy: crate::scan::models::EffectivePolicy,
    policy_revision: &str,
    clock: &dyn Clock,
) -> Result<crate::scan::store::CommitIndexedItem, PublishError> {
    use crate::scan::seams::ScannedTags;
    use crate::scan::store::CommitIndexedItem;

    // The stat comes before the tag read: a scan re-reads a file whose
    // size or modified time differs from the recorded stat, so a change
    // made after this point is still caught.
    let meta = std::fs::symlink_metadata(path).map_err(PublishError::from)?;
    let format = crate::tags::format_for_path(path)
        .map_err(|error| PublishError::Catalog(error.to_string().into()))?;
    let file = crate::tags::TrackFile::in_library(path, rel_path)
        .ok_or_else(|| PublishError::UnsafePath("empty relative path".into()))?;
    let (tag, header) = crate::tags::read::read_scan_metadata(file, format).map_err(|error| {
        PublishError::Catalog(format!("published file unreadable: {error}").into())
    })?;
    Ok(CommitIndexedItem {
        root_id: root_id.to_owned(),
        relative_path: rel_path.to_owned(),
        absolute_path: path.to_string_lossy().into_owned(),
        size_bytes: meta.len(),
        mtime_ns: crate::scan::revision::mtime_ns_from_metadata(&meta),
        tags_read_at: clock.now_secs(),
        tags: ScannedTags { tag, header },
        effective_policy: policy,
        policy_revision: policy_revision.to_owned(),
        verdict_counter: "new_count",
    })
}

/// Crash-injection point between durable steps. Each variant names the
/// last completed step; recovery must resume or compensate from there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    /// After staging and journaling, before publish.
    AfterStage,
    /// After a same-path write journaled its backup path, before the
    /// original moves there. Same-path bundles only, so not in
    /// [`CrashPoint::all`].
    AfterBackupJournaled,
    /// After a swap/shift-chain row durably journaled its `source_backup`
    /// path, before moving the source aside.
    AfterSwapBackupJournaled,
    /// After the first swap/shift-chain source moved to its `source_backup`.
    AfterFirstSwapSetAside,
    /// After all swap/shift-chain sources moved to `source_backup`, before
    /// Phase 2 placements begin.
    AfterAllSwapSetAsides,
    /// After Hop 1 of a two-hop case-only directory rename (`old -> temp`),
    /// before Hop 2 (`temp -> new`).
    AfterDirRenameHop1,
    /// After the first destination rename.
    AfterFirstRename,
    /// After all renames, before the catalog transaction.
    BeforeCatalogCommit,
    /// After the catalog transaction commits, before cleanup.
    AfterCatalogCommit,
    /// Midway through post-commit cleanup.
    DuringCleanup,
    /// After the unwind of a failed publish settled its first row. Needs
    /// a publish that fails by itself, so not in [`CrashPoint::all`].
    AfterFirstUnwind,
    /// After the unwind of a failed publish finished, before the folders
    /// it made are removed. Needs a publish that fails by itself, so not
    /// in [`CrashPoint::all`].
    BeforeFolderRemoval,
    /// After the first file of a bundle of several staged, before the
    /// next one. Recovery must unwind such a bundle, so not in
    /// [`CrashPoint::all`].
    AfterFirstFileStaged,
    /// After a file's staged temp is written, before its before-state is
    /// captured. Recovery must unwind such a bundle, so not in
    /// [`CrashPoint::all`].
    AfterTempWritten,
    /// Between linking a placed file onto its name and removing its hidden
    /// name. Raised by the placement test seam, never armed, so not in
    /// [`CrashPoint::all`].
    AfterLink,
}

impl std::fmt::Display for CrashPoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl CrashPoint {
    /// Text form used in the injected error.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AfterStage => "after-stage",
            Self::AfterBackupJournaled => "after-backup-journaled",
            Self::AfterSwapBackupJournaled => "after-swap-backup-journaled",
            Self::AfterFirstSwapSetAside => "after-first-swap-set-aside",
            Self::AfterAllSwapSetAsides => "after-all-swap-set-asides",
            Self::AfterDirRenameHop1 => "after-dir-rename-hop1",
            Self::AfterFirstRename => "after-first-rename",
            Self::BeforeCatalogCommit => "before-catalog-commit",
            Self::AfterCatalogCommit => "after-catalog-commit",
            Self::DuringCleanup => "during-cleanup",
            Self::AfterFirstUnwind => "after-first-unwind",
            Self::BeforeFolderRemoval => "before-folder-removal",
            Self::AfterFirstFileStaged => "after-first-file-staged",
            Self::AfterTempWritten => "after-temp-written",
            Self::AfterLink => "after-link",
        }
    }

    /// Every injection point, for the per-phase crash test.
    pub fn all() -> Vec<Self> {
        vec![
            Self::AfterStage,
            Self::AfterFirstRename,
            Self::BeforeCatalogCommit,
            Self::AfterCatalogCommit,
            Self::DuringCleanup,
        ]
    }
}

/// Outcome of one bundle publication.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublishOutcome {
    /// Committed and cleaned.
    Committed,
    /// Committed, but cleanup stays pending and retryable.
    CleanupPending,
}

impl PublishOutcome {
    /// Wire name, the same as the serde form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::CleanupPending => "cleanup_pending",
        }
    }
}

/// Staged publisher. It holds the database and no connection of its own:
/// every journal row goes through a durable write, so it is on disk before
/// the file step it describes, and the catalog commit with its journal
/// transitions is one of them. All per-publish scratch state lives on the
/// stack in [`PublishRun`], so non-overlapping publishes run concurrently
/// under `&self`.
pub struct Publisher<P: SpaceProbe> {
    sandbox: Sandbox,
    db: Db,
    space: P,
    /// The jobs table a commit queues its follow-up work on.
    jobs: JobQueue,
    gate: CapabilityGate,
    pub(crate) injector: Option<CrashPoint>,
    pub(crate) place_seams: super::place::Seams,
    /// Seams for the move of a replaced file into its bin, so a test can
    /// give the bin a filesystem the library does not share.
    pub(crate) bin_seams: super::place::Seams,
    pub(crate) hooks: StepHooks,
    /// Wall clock read at the start of each publish: a publisher stays open
    /// for as long as the root set does.
    clock: Arc<dyn Clock>,
    undo_retention_days: AtomicI64,
    /// The undo folder before-states are kept in.
    blobs: BlobStore,
    /// Live post-cleanup folder digest channel to the folder watcher.
    watcher_sync: crate::scan::watcher::WatcherSync,
    /// Cross-area port keeping playback events aligned on import continuation.
    track_retargeter: Arc<dyn crate::corrections::continuation::TrackRetargeter>,
}

/// Per-publish stack-local state so [`Publisher`] stays `&self + Sync`.
struct PublishRun<'a, P: SpaceProbe> {
    publisher: &'a Publisher<P>,
    /// Each put-back temp's identity as this publish wrote it, by journal
    /// id: publish and cleanup check it instead of reading the file again.
    temps: BTreeMap<String, paths::FileStat>,
    /// What this publish hashed while it copied and wrote files: later
    /// steps check a file by its identity instead of reading it again.
    known: paths::Known,
    /// Parsed tags and header from `stage_tags_with_bytes`, reused by
    /// `commit_bundle` so tag-edited tracks refresh inline with 0 extra reads.
    staged_meta: BTreeMap<String, StagedTrackMeta>,
    /// The bytes of the file the bundle being published adds.
    added_bytes: Option<Vec<u8>>,
    /// When the file the bundle being published adds stops being wanted:
    /// its deadline, and the flag set when whoever asked stopped waiting.
    add_budget: Option<(Instant, Arc<AtomicBool>)>,
    now_ms: i64,
    today_day: i64,
}

/// What a file fails with when no safe step can place it and the unwind
/// could not put the file it replaces back either.
pub const NO_SAFE_METHOD_ORIGINAL_ASIDE: &str = "This folder has no safe way to add a file \
     without risking an overwrite. The file that was there is kept under a hidden name beside \
     it until an administrator puts it back.";

/// Test hook run with the destination just before a file step. Production
/// never constructs one; test support arms it on a publisher.
pub(crate) struct StepHook(pub(crate) Box<dyn Fn(&Path) + Send + Sync>);

/// Test hooks run between publish steps. Production leaves both empty.
#[derive(Default)]
pub(crate) struct StepHooks {
    pub(crate) before_place: Option<StepHook>,
    pub(crate) before_set_aside: Option<StepHook>,
}

/// Runs in the transaction that records a change, with the bundle id and
/// the publish's time in unix milliseconds. An error records nothing.
pub type OnRecord<'a> = &'a dyn Fn(&Connection, &str, i64) -> Result<(), PublishError>;

/// What bounds the publish of one added file, and what else its record
/// holds.
pub struct AddTerms<'a> {
    /// Past this instant the file is not placed: the bundle unwinds.
    pub deadline: Instant,
    /// Set once whoever asked stopped waiting: the bundle unwinds the same
    /// way if the file is not placed yet.
    pub cancelled: Arc<AtomicBool>,
    /// Runs in the transaction that records the change.
    pub on_record: OnRecord<'a>,
}

/// The unix day of a time in unix milliseconds.
fn day_of(ms: i64) -> i64 {
    ms.div_euclid(86_400_000)
}

/// A read made once a publish or a recovery pass has started. It waits for
/// a connection for as long as it takes: a request read's `Busy` answer
/// would stop the work halfway.
pub(super) fn long_read<R>(
    db: &Db,
    name: &'static str,
    op: impl FnOnce(&Connection) -> Result<R, PublishError>,
) -> Result<R, PublishError> {
    db.read_long(name, &CancelFlag::never(), op)
}

/// One durable journal write on the background lane.
pub(super) fn durable<R>(
    db: &Db,
    name: &'static str,
    op: impl FnOnce(&Durable<'_>) -> Result<R, PublishError>,
) -> Result<R, PublishError> {
    db.write_durable(DurableLane::Background, name, op)
}

/// The management state a track's before-state records: `None` when it
/// has none.
fn management_state(conn: &Connection, track_id: &str) -> Result<Option<String>, PublishError> {
    Ok(locate(conn, track_id)?.and_then(|located| located.last_outcome))
}

fn prior_management_state(
    conn: &Connection,
    track_id: &str,
) -> Result<Option<super::undo::PriorManagementState>, PublishError> {
    conn.prepare_cached(super::sql::PRIOR_MANAGEMENT_STATE.text())?
        .query_row(rusqlite::params![track_id], |row| {
            let row = super::sql::PriorManagementRow::read(row)?;
            Ok(super::undo::PriorManagementState {
                applied_profile_id: row.applied_profile_id,
                applied_profile_revision: row.applied_profile_revision,
                applied_naming_script_revision: row.applied_naming_script_revision,
                applied_override_revision: row.applied_override_revision,
                managed_root_id: row.managed_root_id,
                managed_path_revision: row.managed_path_revision,
                last_operation_job_id: row.last_operation_job_id,
                last_outcome: row.last_outcome,
                applied_album_identity_revision: row.applied_album_identity_revision,
                applied_track_identity_revision: row.applied_track_identity_revision,
                applied_release_mbid: row.applied_release_mbid,
                applied_release_track_mbid: row.applied_release_track_mbid,
            })
        })
        .optional()
        .map_err(PublishError::from)
}

impl<P: SpaceProbe> Publisher<P> {
    /// A publisher over `db`, queueing a commit's follow-up work on `jobs`.
    /// `clock` is the wall clock its stamps and day boundaries read;
    /// before-states are kept in `blobs`.
    pub fn new(
        sandbox: Sandbox,
        db: Db,
        space: P,
        jobs: JobQueue,
        clock: Arc<dyn Clock>,
        blobs: BlobStore,
    ) -> Self {
        Self::new_synced(
            sandbox,
            db,
            space,
            jobs,
            clock,
            blobs,
            crate::scan::watcher::WatcherSync::default(),
            Arc::new(crate::corrections::continuation::NoopTrackRetargeter),
        )
    }

    /// [`Self::new`] wired to a live [`crate::scan::watcher::WatcherSync`]
    /// channel and [`crate::corrections::continuation::TrackRetargeter`].
    #[allow(clippy::too_many_arguments)]
    pub fn new_synced(
        sandbox: Sandbox,
        db: Db,
        space: P,
        jobs: JobQueue,
        clock: Arc<dyn Clock>,
        blobs: BlobStore,
        watcher_sync: crate::scan::watcher::WatcherSync,
        track_retargeter: Arc<dyn crate::corrections::continuation::TrackRetargeter>,
    ) -> Self {
        Self {
            sandbox,
            db,
            space,
            jobs,
            gate: CapabilityGate::production(),
            injector: None,
            place_seams: super::place::Seams::default(),
            bin_seams: super::place::Seams::default(),
            hooks: StepHooks::default(),
            clock,
            undo_retention_days: AtomicI64::new(super::DEFAULT_UNDO_RETENTION_DAYS as i64),
            blobs,
            watcher_sync,
            track_retargeter,
        }
    }

    /// Keep before-state snapshots for this many days (the Library
    /// Management undo retention). Values below one keep the default.
    pub fn set_undo_retention_days(&self, days: i64) {
        if days >= 1 {
            self.undo_retention_days.store(days, Ordering::Relaxed);
        }
    }

    /// Publish one sealed bundle through prepare, publish, catalog
    /// commit, and cleanup. `docs` carries the current semantic tag
    /// document per track id for the staged writer seam.
    pub fn publish(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        docs: &BTreeMap<String, TagDocument>,
    ) -> Result<PublishOutcome, PublishError> {
        self.publish_as(sealed, live, docs, None)
    }

    /// Publish a bundle that adds one file (see [`super::add`]), with the
    /// file's bytes and no time bound. The bundle runs the same steps as
    /// every other.
    pub fn publish_add(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        bytes: Vec<u8>,
    ) -> Result<PublishOutcome, PublishError> {
        self.publish_adding(sealed, live, &BTreeMap::new(), None, Some(bytes), None)
    }

    /// [`Self::publish_add`] within `terms`: a file not placed by its
    /// deadline, or no longer wanted, is never placed. Its bundle unwinds
    /// and the publish fails with [`PublishError::TimedOut`].
    pub fn publish_add_within(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        bytes: Vec<u8>,
        terms: AddTerms<'_>,
    ) -> Result<PublishOutcome, PublishError> {
        self.publish_adding(
            sealed,
            live,
            &BTreeMap::new(),
            None,
            Some(bytes),
            Some(terms),
        )
    }

    /// [`Self::publish`], recording the account that applied the bundle
    /// so that account may undo it.
    ///
    /// A database that refuses a call (busy, or shutting down) stops the
    /// publish where it is, with no unwind: the unwind's own rows would
    /// hear the same answer, and recovery finishes or unwinds the bundle
    /// at the next start or maintenance tick.
    pub fn publish_as(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        docs: &BTreeMap<String, TagDocument>,
        applied_by: Option<&str>,
    ) -> Result<PublishOutcome, PublishError> {
        self.publish_adding(sealed, live, docs, applied_by, None, None)
    }

    /// Every publish starts here with a fresh stack-local [`PublishRun`] so
    /// concurrent non-overlapping publishes share no mutable scratch state.
    fn publish_adding(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        docs: &BTreeMap<String, TagDocument>,
        applied_by: Option<&str>,
        bytes: Option<Vec<u8>>,
        terms: Option<AddTerms<'_>>,
    ) -> Result<PublishOutcome, PublishError> {
        let (add_budget, on_record) = match terms {
            Some(terms) => (
                Some((terms.deadline, terms.cancelled)),
                Some(terms.on_record),
            ),
            None => (None, None),
        };
        let now_ms = self.clock.now_ms();
        let mut run = PublishRun {
            publisher: self,
            temps: BTreeMap::new(),
            known: paths::Known::default(),
            staged_meta: BTreeMap::new(),
            added_bytes: bytes,
            add_budget,
            now_ms,
            today_day: day_of(now_ms),
        };
        run.publish_recorded(sealed, live, docs, applied_by, on_record)
    }

    /// Insert one fresh journal row, durably, before its temp is written.
    fn journal_insert(&self, journal: &FileJournal) -> Result<(), PublishError> {
        durable(&self.db, "publish.journal_prepare", |tx| {
            JournalWriter::new(tx).insert(journal)
        })
    }

    /// Move one row from `Prepared` to `Staged`, durably.
    fn journal_staged(&self, id: &str) -> Result<(), PublishError> {
        durable(&self.db, "publish.journal_staged", |tx| {
            JournalWriter::new(tx).advance(id, JournalState::Prepared, JournalState::Staged)
        })
    }

    /// Whether a publish failure compensates (pre-commit) rather than
    /// surfacing a post-commit state. Injected crashes compensate or
    /// resume through recovery, never here, and so does a database that
    /// refused a call: the unwind's own rows would hear the same answer.
    /// A write that ran out of time committed nothing and unwinds like
    /// any other failure.
    fn compensatable(err: &PublishError) -> bool {
        !matches!(
            err,
            PublishError::InjectedCrash(_)
                | PublishError::Cleanup(_)
                | PublishError::Interrupted(_)
                | PublishError::BinsUnknown(_)
        )
    }

    /// Fail with the armed crash point, if it matches.
    fn maybe_crash(&self, point: CrashPoint) -> Result<(), PublishError> {
        if self.injector == Some(point) {
            return Err(PublishError::InjectedCrash(point));
        }
        Ok(())
    }

    /// One blob's bytes, hash-verified.
    fn blob(&self, sha256: &str) -> Result<Vec<u8>, PublishError> {
        long_read(&self.db, "publish.blob", |conn| {
            self.blobs.get(conn, sha256)
        })
    }

    /// The pictures a plan item sets, with their bytes from the blob
    /// store; `None` when it leaves the file's pictures alone.
    fn planned_pictures(
        &self,
        item: &super::planner::PlanItem,
    ) -> Result<Option<Vec<crate::tags::save::PictureSpec>>, PublishError> {
        let Some(pictures) = item.managed_updates.pictures() else {
            return Ok(None);
        };
        let mut specs = Vec::with_capacity(pictures.len());
        for picture in pictures {
            let data = self.blob(&picture.sha256)?;
            if sha256_hex(&data) != picture.sha256 {
                return Err(PublishError::Validation(
                    "a planned picture is not the stored one".into(),
                ));
            }
            specs.push(crate::tags::save::PictureSpec {
                kind: picture.kind,
                mime: picture.mime.clone(),
                description: picture.description.clone(),
                data,
                info: picture.info,
            });
        }
        Ok(Some(specs))
    }

    /// Pre-gates, in order: seal, capability (plus a v2 original that
    /// never arrived), collision, snapshot inputs, disk preflight. Nothing
    /// is staged until all pass. Returns stored hash hints for non-adopted
    /// items loaded inside the existing read transaction.
    fn run_pregates(
        &self,
        sealed: &SealedPreview,
        live: &SealRecheck,
    ) -> Result<BTreeMap<String, super::record::HashHint>, PublishError> {
        let removal = sealed.bundle.removal.as_ref();
        let put_back = sealed.bundle.put_back.as_ref();
        if put_back.is_some() && (removal.is_some() || !sealed.bundle.items.is_empty()) {
            return Err(PublishError::Journal(
                "a put-back bundle carries nothing else".into(),
            ));
        }
        if sealed.bundle.added.is_some()
            && (removal.is_some() || put_back.is_some() || !sealed.bundle.items.is_empty())
        {
            return Err(PublishError::Journal(
                "a bundle that adds a file carries nothing else".into(),
            ));
        }
        sealed.recheck(live).map_err(|err| match err {
            SealError::StaleFile(text) | SealError::StaleIdentity(text) => {
                PublishError::Validation(text.into())
            }
            SealError::StaleProfile(text) | SealError::StalePolicy(text) => {
                PublishError::Validation(text.into())
            }
            SealError::BadToken => PublishError::Validation("bad confirmation token".into()),
            SealError::Expired => PublishError::Validation("preview expired".into()),
        })?;
        let items = &sealed.bundle.items;
        let seals: Vec<Option<CommitSeal>> = items.iter().map(|item| item.commit_seal()).collect();
        let checked: Vec<(&str, Option<&CommitSeal>)> = items
            .iter()
            .zip(&seals)
            .filter(|(item, _)| item.adopt.is_none())
            .map(|(item, seal)| (item.track_id.as_str(), seal.as_ref()))
            .collect();
        let facts =
            self.db.read_blocking("publish.pregates", |conn| {
                if let Some(moved) = super::planner::first_moved(conn, &checked)? {
                    return Err(PublishError::Validation(
                        format!("track {moved} changed under the preview").into(),
                    ));
                }
                let journals = JournalStore::new(conn);
                if let Some(removal) = removal {
                    if let Some(moved) = super::planner::removal_moved(conn, &removal.items)? {
                        return Err(PublishError::Validation(
                            format!("track {moved} changed under the preview").into(),
                        ));
                    }
                    for item in &removal.items {
                        if let Some(held) = journals
                            .unsettled_bundle_for_track(&item.track_id, &sealed.bundle.id)?
                        {
                            return Err(PublishError::Journal(format!(
                            "track {} has an unfinished managed write (bundle {held}) waiting \
                             for recovery",
                            item.track_id
                        ).into()));
                        }
                    }
                }
                if let Some(put_back) = put_back {
                    if super::put_back::spent(conn, &put_back.removal_bundle)? {
                        return Err(PublishError::Validation(
                            "the removal was already put back".into(),
                        ));
                    }
                    let tracks = put_back
                        .items
                        .iter()
                        .filter_map(|item| Some((item, item.track_id.as_deref()?)));
                    for (item, track_id) in tracks {
                        let place: Option<(String, String, Availability)> = conn
                            .prepare_cached(super::sql::TRACK_PLACE.text())?
                            .query_row(rusqlite::params![track_id], |row| {
                                let row = super::sql::TrackPlace::read(row)?;
                                Ok((row.root_id, row.relative_path, row.availability))
                            })
                            .optional()?;
                        let ready = place.is_some_and(|(root, rel, availability)| {
                            root == item.root_id
                                && rel == item.track_rel
                                && super::put_back::ready(availability, &rel, &item.relative_path)
                        });
                        if !ready {
                            return Err(PublishError::Validation(
                                format!("track {track_id} changed under the preview").into(),
                            ));
                        }
                        if let Some(held) =
                            journals.unsettled_bundle_for_track(track_id, &sealed.bundle.id)?
                        {
                            return Err(PublishError::Journal(format!(
                            "track {track_id} has an unfinished managed write (bundle {held}) \
                             waiting for recovery"
                        ).into()));
                        }
                    }
                }
                let baselines = super::snapshots::BaselineStore::new(conn);
                items
                    .iter()
                    .map(|item| {
                        let hint = if item.adopt.is_none() {
                            Some(super::record::hash_hint(conn, &item.track_id)?)
                        } else {
                            None
                        };
                        Ok((
                            baselines.v2_original_missing(&item.track_id)?,
                            journals
                                .unsettled_bundle_for_track(&item.track_id, &sealed.bundle.id)?,
                            hint,
                        ))
                    })
                    .collect::<Result<Vec<_>, PublishError>>()
            })?;
        let mut hash_hints = BTreeMap::new();
        for (item, (v2_missing, held, hint)) in items.iter().zip(facts) {
            if let Some(hint) = hint {
                hash_hints.insert(item.track_id.clone(), hint);
            }
            self.gate
                .check(item)
                .map_err(|error| error.track(&item.track_id))?;
            if v2_missing {
                return Err(PublishError::Snapshot(
                    format!(
                        "track {} has an original-file baseline from v2 that did not come across; \
                     restore V2_ROOT/cache/library-management from your backup, export from v2 \
                     again, and import into an empty V3_ROOT before managing it",
                        item.track_id
                    )
                    .into(),
                ));
            }
            if let Some(held) = held {
                return Err(PublishError::Journal(format!(
                    "track {} has an unfinished managed write (bundle {held}) waiting for recovery",
                    item.track_id
                ).into()));
            }
        }
        // A replaced file's bin entry is checked before anything moves.
        // While the bins are unknown the publish waits, as a busy database
        // makes it. An entry in a bin the session no longer holds is
        // rebound after the commit to the bin that serves its root now, so
        // it passes while that root has one, and waits while it has none.
        let entries =
            items
                .iter()
                .filter_map(|item| {
                    item.replaces
                        .as_ref()
                        .map(|replaced| (item.dest_root.as_str(), replaced.recycle_to.as_str()))
                })
                .chain(items.iter().flat_map(|item| {
                    item.outputs.iter().filter_map(|output| {
                        output.replaces.as_ref().map(|replaced| {
                            (output.dest_root.as_str(), replaced.recycle_to.as_str())
                        })
                    })
                }))
                .chain(removal.into_iter().flat_map(|removal| {
                    let tracks = removal.items.iter().filter_map(|item| {
                        item.file
                            .as_ref()
                            .map(|file| (item.seal.root_id.as_str(), file.recycle_to.as_str()))
                    });
                    let sidecars = removal.sidecars.iter().map(|sidecar| {
                        (sidecar.root_id.as_str(), sidecar.file.recycle_to.as_str())
                    });
                    tracks.chain(sidecars)
                }));
        for (root_id, recycle_to) in entries {
            if let Some(cause) = self.sandbox.bins_unknown() {
                return Err(PublishError::BinsUnknown(cause));
            }
            let recycle_to = Path::new(recycle_to);
            if self.sandbox.bin_holding(recycle_to).is_some() {
                self.sandbox.ensure_under_bin(recycle_to)?;
            } else if self.sandbox.bin_for(root_id).is_err() {
                return Err(PublishError::Interrupted(format!(
                    "library root {root_id} has no usable recycle bin"
                )));
            }
        }
        let bin_copies = put_back
            .into_iter()
            .flat_map(|put_back| &put_back.items)
            .filter(|item| !item.home_already && item.copy_in == super::planner::CopyIn::Bin);
        for item in bin_copies {
            if let Some(cause) = self.sandbox.bins_unknown() {
                return Err(PublishError::BinsUnknown(cause));
            }
            self.sandbox.ensure_under_bin(Path::new(&item.copy))?;
        }
        CollisionGate::check_bundle(&self.sandbox, &sealed.bundle)?;
        DiskPreflight::check(&sealed.bundle, &self.space)?;
        Ok(hash_hints)
    }

    /// On case-insensitive filesystems, emit durably-journaled two-hop
    /// `DirRename` rows (deepest-child first, initially `Prepared`) for every
    /// directory prefix whose spelling changes only by case (`same_file(old, new)`)
    /// and that holds no outside tracks (including excluded/missing) or
    /// untracked files on disk.
    fn prepare_dir_renames_prepared(
        &self,
        bundle: &PlanBundle,
    ) -> Result<Vec<String>, PublishError> {
        use std::collections::{BTreeSet, HashSet};
        // Collect candidate (depth, root_id, old_dir_rel, new_dir_rel) pairs.
        let mut candidates: BTreeSet<(usize, String, String, String)> = BTreeSet::new();
        let collect_dir_pair = |candidates: &mut BTreeSet<(usize, String, String, String)>,
                                src_root: &str,
                                src_rel: &str,
                                dst_root: &str,
                                dst_rel: &str| {
            if src_root != dst_root {
                return;
            }
            let src_dir = Path::new(src_rel)
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("");
            let dst_dir = Path::new(dst_rel)
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("");
            if src_dir.is_empty()
                || dst_dir.is_empty()
                || src_dir == dst_dir
                || paths::collision_key(src_root, src_dir)
                    != paths::collision_key(dst_root, dst_dir)
            {
                return;
            }
            let src_parts: Vec<&str> = src_dir.split('/').collect();
            let dst_parts: Vec<&str> = dst_dir.split('/').collect();
            if src_parts.len() != dst_parts.len() {
                return;
            }
            // Build per-component renames deepest first: each step renames
            // only its final component while keeping ancestor spelling from
            // `src_parts` so the parent exists verbatim during Hop 1/2.
            for idx in (0..src_parts.len()).rev() {
                if src_parts[idx] == dst_parts[idx] {
                    continue;
                }
                let prefix = if idx == 0 {
                    String::new()
                } else {
                    src_parts[..idx].join("/")
                };
                let old_comp = if prefix.is_empty() {
                    src_parts[idx].to_owned()
                } else {
                    format!("{prefix}/{}", src_parts[idx])
                };
                let new_comp = if prefix.is_empty() {
                    dst_parts[idx].to_owned()
                } else {
                    format!("{prefix}/{}", dst_parts[idx])
                };
                candidates.insert((idx + 1, src_root.to_owned(), old_comp, new_comp));
            }
        };
        let mut bundle_paths: HashSet<PathBuf> = HashSet::new();
        for item in &bundle.items {
            if let Ok(p) = self
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)
            {
                bundle_paths.insert(p);
            }
            if let Ok(p) = self
                .sandbox
                .resolve_no_symlink(&item.dest_root, &item.dest_rel)
            {
                bundle_paths.insert(p);
            }
            collect_dir_pair(
                &mut candidates,
                &item.source_root,
                &item.source_rel,
                &item.dest_root,
                &item.dest_rel,
            );
            for sidecar in &item.sidecars {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                {
                    bundle_paths.insert(p);
                }
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)
                {
                    bundle_paths.insert(p);
                }
                collect_dir_pair(
                    &mut candidates,
                    &sidecar.source_root,
                    &sidecar.source_rel,
                    &sidecar.dest_root,
                    &sidecar.dest_rel,
                );
            }
            for output in &item.outputs {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&output.dest_root, &output.dest_rel)
                {
                    bundle_paths.insert(p);
                }
            }
            for removal in &item.removals {
                if let Ok(p) = self
                    .sandbox
                    .resolve_no_symlink(&removal.dest_root, &removal.dest_rel)
                {
                    bundle_paths.insert(p);
                }
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let bundle_tracks_json = serde_json::to_string(
            &bundle
                .items
                .iter()
                .map(|i| i.track_id.as_str())
                .collect::<Vec<_>>(),
        )?;
        // Order deepest first (descending depth, then deterministic path order).
        let mut ordered: Vec<(usize, String, String, String)> = candidates.into_iter().collect();
        ordered.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut ordinal = 0usize;
        let mut ids = Vec::new();
        for (_, root_id, old_rel, new_rel) in ordered {
            let Ok(old_abs) = self.sandbox.resolve_no_symlink(&root_id, &old_rel) else {
                continue;
            };
            let Ok(new_abs) = self.sandbox.resolve_no_symlink(&root_id, &new_rel) else {
                continue;
            };
            // Only emit DirRename when the filesystem treats old and new as the
            // same directory (case-insensitive FS). On case-sensitive FS,
            // `folders::make` creates the new folder and cleanup prunes the old.
            if !paths::same_file(&old_abs, &new_abs) {
                continue;
            }
            let prefix_start = format!("{old_rel}/");
            let shared_db: bool = long_read(&self.db, "publish.dir_rename_shared", |conn| {
                Ok(conn
                    .prepare_cached(super::sql::SUBTREE_OUTSIDE_TRACKS.text())?
                    .query_row(
                        rusqlite::params![root_id, prefix_start, bundle_tracks_json],
                        |row| row.get::<_, bool>(0),
                    )?)
            })?;
            if shared_db || !dir_only_holds_bundle_files(&old_abs, &bundle_paths) {
                continue;
            }
            let journal_id = format!("{}-dir-{ordinal:03}", bundle.id);
            ordinal += 1;
            let staged = self.sandbox.dir_case_temp_path_for(&old_abs, &journal_id)?;
            self.sandbox.ensure_under_roots(&staged)?;
            let journal = FileJournal {
                id: journal_id.clone(),
                bundle_id: bundle.id.clone(),
                kind: JournalKind::DirRename,
                source: Some((root_id.clone(), old_rel)),
                dest_root: root_id,
                dest_rel: new_rel,
                staged: staged.to_string_lossy().to_string(),
                backup: None,
                source_backup: None,
                source_sha256: Some(String::new()),
                staged_sha256: String::new(),
                track_id: None,
                commit_as: None,
                state: JournalState::Prepared,
                seq: 0,
                replaces: None,
            };
            durable(&self.db, "publish.journal_dir_rename_prepared", |tx| {
                JournalWriter::new(tx).insert(&journal)
            })?;
            ids.push(journal_id);
        }
        Ok(ids)
    }

    /// Advance pre-inserted `DirRename` journal rows from `Prepared` to `Staged`
    /// once every file in the bundle has staged cleanly.
    fn stage_dir_renames(&self, ids: &[String]) -> Result<(), PublishError> {
        if ids.is_empty() {
            return Ok(());
        }
        durable(&self.db, "publish.journal_dir_rename_staged", |tx| {
            let writer = JournalWriter::new(tx);
            for id in ids {
                writer.advance(id, JournalState::Prepared, JournalState::Staged)?;
            }
            Ok(())
        })
    }
}

/// True when `dir` recursively contains no symlinks, unreadable entries, or
/// regular files outside `bundle_paths` (comparing via `same_file` so
/// case-insensitive paths match). Fails closed (`false`) on any I/O error.
fn dir_only_holds_bundle_files(
    dir: &Path,
    bundle_paths: &std::collections::HashSet<PathBuf>,
) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return false;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                return false;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let owned = bundle_paths
                    .iter()
                    .any(|bp| bp == &path || paths::same_file(bp, &path));
                if !owned {
                    return false;
                }
            } else {
                return false;
            }
        }
    }
    true
}

impl<P: SpaceProbe> std::ops::Deref for PublishRun<'_, P> {
    type Target = Publisher<P>;

    fn deref(&self) -> &Self::Target {
        self.publisher
    }
}

impl<P: SpaceProbe> PublishRun<'_, P> {
    /// Run one publish to completion using this stack-local state.
    fn publish_recorded(
        &mut self,
        sealed: &SealedPreview,
        live: &SealRecheck,
        docs: &BTreeMap<String, TagDocument>,
        applied_by: Option<&str>,
        on_record: Option<OnRecord<'_>>,
    ) -> Result<PublishOutcome, PublishError> {
        let hash_hints = self.run_pregates(sealed, live)?;
        // Resolve any stat-pinned deferred source hashes and capture the
        // authoritative `source_stat_revision` for every non-adopted item
        // before recording the operation, journaling, staging, or capturing
        // before-states. Never trust caller-provided `source_stat_revision`.
        let needs_resolve = sealed.bundle.items.iter().any(|item| {
            item.adopt.is_none()
                || item.fingerprint.sha256.is_empty()
                || item.source_stat_revision.is_some()
        });
        let resolved_bundle: std::borrow::Cow<'_, PlanBundle> = if needs_resolve {
            let mut resolved = sealed.bundle.clone();
            for item in &mut resolved.items {
                if item.fingerprint.sha256.is_empty() {
                    let Some(live_fp) = live
                        .fingerprints
                        .get(&item.track_id)
                        .filter(|fp| item.fingerprint.matches_live(fp))
                    else {
                        return Err(PublishError::Validation(
                            format!("track {} changed under the preview", item.track_id).into(),
                        ));
                    };
                    item.fingerprint.sha256 = live_fp.sha256.clone();
                }
                if item.adopt.is_some() {
                    item.source_stat_revision = None;
                    continue;
                }
                let src_stat = match live.fingerprints.get(&item.track_id).and_then(|fp| fp.stat) {
                    Some(stat) => stat,
                    None => {
                        let source = self
                            .sandbox
                            .resolve_no_symlink(&item.source_root, &item.source_rel)?;
                        paths::FileStat::read(&source)?
                    }
                };
                let live_stat_rev =
                    crate::scan::exact_stat_revision(src_stat.size, src_stat.mtime_ns);
                let same_tick_external_edit = hash_hints.get(&item.track_id).is_some_and(|hint| {
                    hint.written_stat_revision.as_deref() == Some(live_stat_rev.as_str())
                        && hint
                            .applied_projection_hash
                            .as_deref()
                            .is_some_and(|hash| hash != item.fingerprint.sha256)
                });
                item.source_stat_revision = (!same_tick_external_edit).then_some(live_stat_rev);
            }
            std::borrow::Cow::Owned(resolved)
        } else {
            std::borrow::Cow::Borrowed(&sealed.bundle)
        };
        let bundle = resolved_bundle.as_ref();
        // Durable source operation for undo: recorded after the gates
        // pass, before the first byte stages. Rows for operations that
        // then fail linger harmlessly: undo of one compares the published
        // bytes, which never landed, so it stays put.
        let now = self.now_ms;
        self.db
            .write_blocking(Lane::Background, "publish.record_operation", |tx| {
                super::operations::record_operation(tx, bundle, now, applied_by)?;
                match on_record {
                    Some(on_record) => on_record(tx, &bundle.id, now),
                    None => Ok(()),
                }
            })?;
        // A file that cannot be staged unwinds the ones staged before it,
        // so no part of the bundle is held or later finished by recovery.
        if let Err(err) = self.prepare(bundle, docs) {
            if Publisher::<P>::compensatable(&err) {
                self.compensate(bundle)?;
            }
            return Err(err);
        }
        self.maybe_crash(CrashPoint::AfterStage)?;
        // From here on a publish runs the steps recovery runs, from
        // `Staged`, with the plan it holds.
        let advanced = self.run().advance(&bundle.id, Some(bundle));
        let (err, backup_kept) = match advanced {
            Ok(Advanced::Committed { pending: false, .. }) => return Ok(PublishOutcome::Committed),
            Ok(Advanced::Committed { pending: true, .. }) => {
                return Ok(PublishOutcome::CleanupPending);
            }
            Ok(Advanced::Unwound { refused, kept }) => (
                // A file of the bundle changed under it before anything
                // committed, and the bundle was put back as it was.
                refused.map_or_else(
                    || {
                        PublishError::Validation(
                            format!(
                                "bundle {} changed while it was being written and was put back",
                                bundle.id
                            )
                            .into(),
                        )
                    },
                    |refused| refused.error,
                ),
                kept.is_some(),
            ),
            Ok(Advanced::CommitRefused(err)) => (err, false),
            Ok(Advanced::Attention(reason)) => return Err(PublishError::Journal(reason.into())),
            Ok(Advanced::Waiting(_)) => return Err(PublishError::FolderMissing),
            Ok(
                Advanced::Noop
                | Advanced::FoldersWait
                | Advanced::CleanupFinished { .. }
                | Advanced::CleanupPending,
            ) => {
                return Err(PublishError::Journal(
                    format!("bundle {} was not published", bundle.id).into(),
                ));
            }
            Err(err) => {
                if !Publisher::<P>::compensatable(&err) {
                    return Err(err);
                }
                let backup_kept = self.compensate(bundle)?;
                (err, backup_kept)
            }
        };
        // Only the unwind knows whether a set-aside original made it home,
        // so the sentence is chosen after it.
        if backup_kept && matches!(err, PublishError::NoSafePlacement(_)) {
            return Err(PublishError::NoSafePlacement(
                NO_SAFE_METHOD_ORIGINAL_ASIDE.to_owned().into(),
            ));
        }
        Err(err)
    }

    /// The shared steps, with this publish's own state and hooks.
    fn run(&self) -> Run<'_> {
        Run {
            db: &self.db,
            sandbox: &self.sandbox,
            jobs: &self.jobs,
            seams: self.place_seams,
            bin_seams: self.bin_seams,
            now_ms: self.now_ms,
            clock: &*self.clock,
            adoption: AdoptionFrom::Plan,
            known_removals: true,
            temps: &self.temps,
            known: &self.known,
            staged_meta: &self.staged_meta,
            watcher_sync: &self.watcher_sync,
            track_retargeter: self.track_retargeter.as_ref(),
            hooks: Hooks {
                crash: self.injector,
                before_place: self
                    .hooks
                    .before_place
                    .as_ref()
                    .map(|hook| &*hook.0 as &dyn Fn(&Path)),
                before_set_aside: self
                    .hooks
                    .before_set_aside
                    .as_ref()
                    .map(|hook| &*hook.0 as &dyn Fn(&Path)),
                add_budget: self.add_budget.as_ref(),
            },
        }
    }

    /// Prepare: copy each source into its destination-side temp, checked
    /// in the same read, write its tags in that temp, capture before-state
    /// snapshots, and journal every intent as staged.
    fn prepare(
        &mut self,
        bundle: &PlanBundle,
        docs: &BTreeMap<String, TagDocument>,
    ) -> Result<(), PublishError> {
        if let Some(removal) = &bundle.removal {
            let tracks = removal
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let file = item.file.as_ref()?;
                    Some(RemovedFile {
                        journal_id: super::remove::journal_id(&bundle.id, index),
                        root_id: &item.seal.root_id,
                        rel: &item.seal.relative_path,
                        track_id: Some(&item.track_id),
                        file,
                    })
                });
            let sidecars =
                removal
                    .sidecars
                    .iter()
                    .enumerate()
                    .map(|(index, sidecar)| RemovedFile {
                        journal_id: super::remove::sidecar_journal_id(&bundle.id, index),
                        root_id: &sidecar.root_id,
                        rel: &sidecar.relative_path,
                        track_id: None,
                        file: &sidecar.file,
                    });
            let files: Vec<RemovedFile<'_>> = tracks.chain(sidecars).collect();
            for (count, file) in files.iter().enumerate() {
                self.prepare_remove(bundle, file)?;
                if count == 0 && (files.len() > 1 || !bundle.items.is_empty()) {
                    self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
                }
            }
        }
        if let Some(put_back) = &bundle.put_back {
            let copies: Vec<_> = put_back
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.home_already)
                .collect();
            for (count, (index, item)) in copies.iter().enumerate() {
                self.prepare_put_back(bundle, *index, item)?;
                if count == 0 && copies.len() > 1 {
                    self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
                }
            }
        }
        if let Some(added) = &bundle.added {
            self.prepare_added(bundle, added)?;
        }
        // Emit any case-only directory rename rows as `Prepared` BEFORE
        // staging the first item, so a crash anywhere during staging leaves
        // them `Prepared` and prevents `staged_in_full` from resuming without
        // them. They advance to `Staged` once every item finishes staging.
        let dir_renames = self.prepare_dir_renames_prepared(bundle)?;
        for (ordinal, item) in bundle.items.iter().enumerate() {
            if item.fingerprint.sha256.is_empty() {
                return Err(PublishError::Validation(
                    format!(
                        "source for track {} has no resolved fingerprint",
                        item.track_id
                    )
                    .into(),
                ));
            }
            let source = self
                .sandbox
                .resolve_no_symlink(&item.source_root, &item.source_rel)?;
            let before = docs
                .get(&item.track_id)
                .cloned()
                .unwrap_or_else(TagDocument::empty);
            let journal_id = audio_journal_id(&bundle.id, ordinal);
            let dest = self
                .sandbox
                .resolve_no_symlink(&item.dest_root, &item.dest_rel)?;
            self.sandbox.ensure_under_roots(&dest)?;
            if let Some(parent) = dest.parent() {
                super::folders::make(&self.db, &self.sandbox, &bundle.id, &item.dest_root, parent)?;
            }
            if let Some(replaced) = &item.replaces {
                let holds = paths::hash_regular_file(&dest)
                    .ok()
                    .filter(|hashed| hashed.sha256 == replaced.sha256);
                let Some(holds) = holds else {
                    return Err(PublishError::Validation(
                        format!(
                            "the file this one replaces at {} changed after planning",
                            item.dest_rel
                        )
                        .into(),
                    ));
                };
                self.known.record(holds.stat, &holds.sha256);
            }
            // A tag write saves in the temp itself, so its name carries the
            // container's extension. A write with no tag change stages the
            // source's own bytes, known before the copy.
            let pictures = self
                .planned_pictures(item)
                .map_err(|error| error.track(&item.track_id))?;
            let tags_change = !item.managed_updates.is_empty()
                || pictures.is_some()
                || item.normalize_tags
                || item.raw_header_restore.is_some();
            let temp = if tags_change {
                let extension = super::staging::writable_extension(item.format)
                    .map_err(|error| error.track(&item.track_id))?;
                self.sandbox
                    .audio_temp_path_for(&dest, &journal_id, extension)?
            } else {
                self.sandbox.temp_path_for(&dest, &journal_id)?
            };
            self.sandbox.ensure_under_roots(&temp)?;
            let journal = FileJournal {
                id: journal_id.clone(),
                bundle_id: bundle.id.clone(),
                kind: JournalKind::Audio,
                source: Some((item.source_root.clone(), item.source_rel.clone())),
                dest_root: item.dest_root.clone(),
                dest_rel: item.dest_rel.clone(),
                staged: temp.to_string_lossy().to_string(),
                backup: None,
                source_backup: None,
                source_sha256: Some(item.fingerprint.sha256.clone()),
                // A tag write's hash is known once its temp is written; the
                // row records it when it moves to staged.
                staged_sha256: if tags_change {
                    String::new()
                } else {
                    item.fingerprint.sha256.clone()
                },
                track_id: Some(item.track_id.clone()),
                commit_as: Some(if item.adopt.is_some() {
                    MgmtState::Imported
                } else if bundle.commit_as_undone {
                    MgmtState::Undone
                } else {
                    MgmtState::Managed
                }),
                state: JournalState::Prepared,
                seq: 0,
                replaces: item.replaces.as_ref().map(|replaced| JournalReplacement {
                    rel: item.dest_rel.clone(),
                    sha256: replaced.sha256.clone(),
                    track_id: replaced.track_id.clone(),
                    recycle_to: replaced.recycle_to.clone(),
                }),
            };
            // Journal first, then the temp: a crash between the two leaves
            // a row recovery knows about, never an orphan temp.
            self.journal_insert(&journal)?;
            // The file this one stands in for lends its permission bits:
            // the one it replaces at the destination, else its own source
            // in the library. A download coming in keeps the default.
            let mode = if item.replaces.is_some() {
                Some(paths::permission_bits(&dest)?)
            } else if item.adopt.is_none() {
                Some(paths::permission_bits(&source)?)
            } else {
                None
            };
            // One read of the source: hashed while it is copied.
            // When tags change, capture the source bytes up to the memory cap
            // without a premature pre-tag fsync so `stage_tags_with_bytes`
            // parses pre-edit tags from memory, edits in place, and syncs once.
            let mut captured_raw_header: Option<(crate::tags::save::RawHeaderSnapshot, Vec<u8>)> =
                None;
            let staged_sha = if tags_change {
                let (read, original_bytes) = paths::copy_hashed_for_tag_edit(
                    &source,
                    &temp,
                    None,
                    paths::TAG_EDIT_BUFFER_CAP,
                )?;
                verify_staged_source(item, &read)?;
                self.known.record(read.stat, &read.sha256);
                let saved = if let Some(raw_restore) = &item.raw_header_restore {
                    let raw_blob = self.blob(&raw_restore.snapshot.blob_sha256)?;
                    super::staging::stage_raw_header_restore(
                        &temp,
                        item.format,
                        &raw_blob,
                        raw_restore,
                    )
                    .map_err(|error| {
                        error
                            .track(&item.track_id)
                            .file(&item.source_root, &item.source_rel)
                    })?
                } else {
                    let original_bytes = if item.normalize_tags && original_bytes.is_none() {
                        Some(std::fs::read(&temp)?)
                    } else {
                        original_bytes
                    };
                    let needs_heal = item.normalize_tags
                        && original_bytes.as_deref().is_some_and(|bytes| {
                            crate::tags::save::raw_header::needs_structural_healing(
                                item.format,
                                bytes,
                            )
                        });
                    if needs_heal {
                        let dest_root = self.sandbox.root_dir(&item.dest_root)?;
                        let planned_before = item.adopt.is_none().then_some((
                            dest_root,
                            item.track_id.as_str(),
                            &before,
                        ));
                        let (saved, snap, raw_blob) = super::staging::stage_normalized_tags(
                            &temp,
                            item.format,
                            &item.managed_updates,
                            pictures.as_deref(),
                            original_bytes,
                            &item.fingerprint.sha256,
                            planned_before,
                        )
                        .map_err(|error| {
                            error
                                .track(&item.track_id)
                                .file(&item.source_root, &item.source_rel)
                        })?;
                        captured_raw_header = Some((snap, raw_blob));
                        saved
                    } else {
                        let is_existing_vorbis = item.adopt.is_none()
                            && matches!(
                                item.format,
                                crate::tags::AudioFormat::Flac
                                    | crate::tags::AudioFormat::Ogg
                                    | crate::tags::AudioFormat::Opus
                            );
                        let original_bytes = if is_existing_vorbis && original_bytes.is_none() {
                            Some(std::fs::read(&temp)?)
                        } else {
                            original_bytes
                        };
                        if is_existing_vorbis
                            && let Some(bytes) = original_bytes.as_deref()
                            && crate::tags::save::file_has_non_utf8_vorbis(item.format, bytes)
                        {
                            let (snap, raw_blob) =
                                crate::tags::save::raw_header::capture_raw_header(
                                    item.format,
                                    bytes,
                                )
                                .map_err(|refusal| {
                                    PublishError::TagRefused(refusal.to_string().into())
                                        .track(&item.track_id)
                                        .file(&item.source_root, &item.source_rel)
                                })?;
                            captured_raw_header = Some((snap, raw_blob));
                        }
                        super::staging::stage_tags_with_bytes(
                            &temp,
                            &item.managed_updates,
                            pictures.as_deref(),
                            original_bytes,
                        )
                        .map_err(|error| {
                            error
                                .track(&item.track_id)
                                .file(&item.source_root, &item.source_rel)
                        })?
                    }
                };
                if mode.is_some() {
                    let (file, _) = paths::open_regular(&temp)?;
                    paths::lend_mode(&file, mode, &temp);
                    super::journal::fsync_file(&file)?;
                }
                self.staged_meta.insert(
                    item.track_id.clone(),
                    StagedTrackMeta {
                        tag: saved.tag,
                        header: saved.header,
                        audio_verified_unchanged: saved.audio_verified_unchanged,
                    },
                );
                saved.sha256
            } else {
                let read = paths::copy_hashed(&source, &temp, mode)?;
                verify_staged_source(item, &read)?;
                self.known.record(read.stat, &read.sha256);
                read.sha256
            };
            let staged_stat = paths::FileStat::read(&temp).map_err(PublishError::from)?;
            self.known.record(staged_stat, &staged_sha);
            if let Some(parent) = temp.parent() {
                super::journal::fsync_dir(parent)?;
            }
            self.maybe_crash(CrashPoint::AfterTempWritten)?;
            if item.adopt.is_none() {
                self.capture_before(bundle, item, before, captured_raw_header)?;
            }
            // Staged only once its before-state is kept: recovery resumes
            // a bundle only when every row is staged. This durable write
            // also puts the before-state on disk ahead of the placement
            // that overwrites the file.
            durable(&self.db, "publish.journal_staged", |tx| {
                JournalWriter::new(tx).stage(&journal_id, &staged_sha)
            })?;
            for (side_ordinal, sidecar) in item.sidecars.iter().enumerate() {
                self.prepare_sidecar(
                    bundle,
                    &journal_id,
                    side_ordinal,
                    sidecar,
                    item.adopt.is_none(),
                )?;
            }
            for (index, output) in item.outputs.iter().enumerate() {
                self.prepare_output(bundle, &item.track_id, &journal_id, index, output)?;
            }
            for (index, removal) in item.removals.iter().enumerate() {
                self.prepare_removal(bundle, &journal_id, index, removal)?;
            }
            if ordinal == 0 && bundle.items.len() > 1 {
                self.maybe_crash(CrashPoint::AfterFirstFileStaged)?;
            }
        }
        self.stage_dir_renames(&dir_renames)?;
        Ok(())
    }

    /// Before-state for undo and the first-management baseline: its
    /// files in the undo folder first, then the rows naming them in one
    /// ordinary write. The durable `Staged` write that follows puts the
    /// rows on disk before the file is overwritten.
    fn capture_before(
        &self,
        bundle: &PlanBundle,
        item: &super::planner::PlanItem,
        before: TagDocument,
        raw_header: Option<(crate::tags::save::RawHeaderSnapshot, Vec<u8>)>,
    ) -> Result<(), PublishError> {
        let retention = self.undo_retention_days.load(Ordering::Relaxed);
        let (today, expires) = (self.today_day, self.today_day + retention);
        let (prior_mgmt, prior_full) = long_read(&self.db, "publish.capture_state", |conn| {
            Ok((
                management_state(conn, &item.track_id)?,
                prior_management_state(conn, &item.track_id)?,
            ))
        })?;
        let raw_header_sha = raw_header
            .as_ref()
            .map(|(snap, _)| snap.blob_sha256.clone());
        let before_state = super::undo::BeforeState {
            doc: before,
            source_root: item.source_root.clone(),
            source_sha256: item.fingerprint.sha256.clone(),
            source_rel: item.source_rel.clone(),
            mgmt_state_before: prior_mgmt.clone(),
            management_state_before: prior_full,
            raw_header_blob: raw_header.as_ref().map(|(snap, _)| snap.clone()),
        };
        let doc = before_state.to_bytes()?;
        let pictures = &before_state.doc.picture_bytes;
        let mut blobs: Vec<&[u8]> = vec![&doc];
        blobs.extend(pictures.values().map(Vec::as_slice));
        if let Some((_, raw_bytes)) = &raw_header {
            blobs.push(raw_bytes.as_slice());
        }
        self.blobs.keep(
            &self.db,
            Lane::Background,
            "publish.capture_before",
            &blobs,
            |tx, hashes| {
                if management_state(tx, &item.track_id)? != prior_mgmt {
                    return Err(PublishError::Snapshot(
                        format!(
                            "track {} changed while its before-state was kept",
                            item.track_id
                        )
                        .into(),
                    ));
                }
                let pic_end = 1 + pictures.len();
                if !pictures
                    .keys()
                    .eq(hashes.get(1..pic_end).unwrap_or(&[]).iter())
                {
                    return Err(PublishError::Snapshot("picture bytes hash mismatch".into()));
                }
                if let Some(expected_raw) = raw_header_sha.as_deref()
                    && hashes.get(pic_end).map(String::as_str) != Some(expected_raw)
                {
                    return Err(PublishError::Snapshot(
                        "raw header blob hash mismatch".into(),
                    ));
                }
                let blob = hashes
                    .first()
                    .ok_or_else(|| PublishError::Snapshot("before-state was not kept".into()))?;
                let snapshots = SnapshotStore::new(tx);
                let baselines = super::snapshots::BaselineStore::new(tx);
                // First-management baseline: captured once, immutable
                // forever. A baseline that appeared concurrently wins; the
                // only Snapshot error capture raises is already-exists.
                if baselines.get(&item.track_id)?.is_none() {
                    for sha256 in pictures.keys() {
                        snapshots.add_ref(sha256, BlobOwner::Baseline, &item.track_id)?;
                    }
                    if let Some(raw_sha) = raw_header_sha.as_deref() {
                        snapshots.add_ref(raw_sha, BlobOwner::Baseline, &item.track_id)?;
                    }
                    match baselines.capture(
                        &item.track_id,
                        blob,
                        &item.source_root,
                        &item.source_rel,
                        today,
                    ) {
                        Ok(()) | Err(PublishError::Snapshot(_)) => {}
                        Err(other) => return Err(other),
                    }
                }
                for sha256 in pictures.keys() {
                    snapshots.add_ref(sha256, BlobOwner::Operation, &bundle.id)?;
                }
                if let Some(raw_sha) = raw_header_sha.as_deref() {
                    snapshots.add_ref(raw_sha, BlobOwner::Operation, &bundle.id)?;
                }
                snapshots.record(
                    &format!("{}-{}", bundle.id, item.track_id),
                    &bundle.id,
                    &item.track_id,
                    blob,
                    today,
                    expires,
                )
            },
        )
    }

    /// Stage one sidecar as a verified byte copy with its own journal.
    /// `keep_mode` gives the copy its source's permission bits (a sidecar
    /// already in the library, not one arriving with a download).
    fn prepare_sidecar(
        &mut self,
        bundle: &PlanBundle,
        audio_journal_id: &str,
        side_ordinal: usize,
        sidecar: &super::planner::SidecarPlan,
        keep_mode: bool,
    ) -> Result<(), PublishError> {
        let source = self
            .sandbox
            .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)?;
        let journal_id = sidecar_journal_id(audio_journal_id, side_ordinal);
        let dest = self
            .sandbox
            .resolve_no_symlink(&sidecar.dest_root, &sidecar.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        if let Some(parent) = dest.parent() {
            super::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &sidecar.dest_root,
                parent,
            )?;
        }
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        let staged_sha = sidecar
            .rewritten
            .as_ref()
            .map_or(&sidecar.fingerprint.sha256, |r| &r.sha256)
            .clone();
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Sidecar,
            source: Some((sidecar.source_root.clone(), sidecar.source_rel.clone())),
            dest_root: sidecar.dest_root.clone(),
            dest_rel: sidecar.dest_rel.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(sidecar.fingerprint.sha256.clone()),
            staged_sha256: staged_sha.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        })?;
        let mode = keep_mode
            .then(|| paths::permission_bits(&source))
            .transpose()?;
        if let Some(rewritten) = &sidecar.rewritten {
            let cap = (super::playlist::MAX_PLAYLIST_BYTES as u64).max(sidecar.fingerprint.size);
            let (orig_bytes, hashed) = paths::read_regular_capped(&source, cap)?;
            if hashed.size != sidecar.fingerprint.size
                || hashed.sha256 != sidecar.fingerprint.sha256
            {
                return Err(PublishError::Validation(
                    format!("sidecar {} changed after planning", sidecar.source_rel).into(),
                ));
            }
            let rewritten_bytes = self.blob(&rewritten.sha256)?;
            if rewritten_bytes.len() as u64 != rewritten.size
                || sha256_hex(&rewritten_bytes) != rewritten.sha256
            {
                return Err(PublishError::Validation(
                    format!(
                        "rewritten sidecar {} does not match planned bytes",
                        sidecar.dest_rel
                    )
                    .into(),
                ));
            }
            // Keep original bytes under Operation (for lossless Undo and so
            // `commit_bundle` can add `BlobOwner::Baseline` atomically).
            let orig_sha = hashed.sha256.clone();
            self.blobs.keep(
                &self.db,
                Lane::Background,
                "publish.keep_rewritten_sidecar",
                &[orig_bytes.as_slice()],
                |tx, _| {
                    SnapshotStore::new(tx).add_ref(&orig_sha, BlobOwner::Operation, &bundle.id)?;
                    Ok(())
                },
            )?;
            write_staged_temp(&temp, &rewritten_bytes, mode)?;
            self.known.record(hashed.stat, &orig_sha);
            self.known
                .record(paths::FileStat::read(&temp)?, &rewritten.sha256);
        } else {
            let read = paths::copy_hashed(&source, &temp, mode)?;
            if read.size != sidecar.fingerprint.size || read.sha256 != sidecar.fingerprint.sha256 {
                return Err(PublishError::Validation(
                    format!("sidecar {} changed after planning", sidecar.source_rel).into(),
                ));
            }
            self.known.record(read.stat, &read.sha256);
            self.known
                .record(paths::FileStat::read(&temp)?, &read.sha256);
            if let Some(parent) = temp.parent() {
                super::journal::fsync_dir(parent)?;
            }
        }
        self.journal_staged(&journal_id)
    }

    /// Stage one generated file from the blob store under its own journal.
    fn prepare_output(
        &mut self,
        bundle: &PlanBundle,
        track_id: &str,
        audio_journal_id: &str,
        index: usize,
        output: &super::planner::GeneratedOutput,
    ) -> Result<(), PublishError> {
        let bytes = self.blob(&output.sha256)?;
        if sha256_hex(&bytes) != output.sha256 {
            return Err(PublishError::Validation(
                format!(
                    "generated {} for {} is not the planned file",
                    output.kind.as_str(),
                    output.dest_rel
                )
                .into(),
            ));
        }
        let journal_id = output_journal_id(audio_journal_id, index);
        let dest = self
            .sandbox
            .resolve_no_symlink(&output.dest_root, &output.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        if let Some(parent) = dest.parent() {
            super::folders::make(
                &self.db,
                &self.sandbox,
                &bundle.id,
                &output.dest_root,
                parent,
            )?;
        }
        // The file it replaces must still be the one planned against, and
        // have a bin entry to go to; it lends the new file its permissions,
        // and its bytes are kept for undo before anything moves.
        let mut mode = None;
        if let Some(replaced) = &output.replaces {
            if replaced.recycle_to.is_empty() {
                return Err(PublishError::Validation(
                    format!("the file {} replaces has no bin entry", output.dest_rel).into(),
                ));
            }
            let held = paths::read_regular_capped(&dest, super::REPLACED_COVER_MAX_BYTES)
                .ok()
                .filter(|(_, hashed)| hashed.sha256 == replaced.sha256);
            let Some((held, hashed)) = held else {
                return Err(PublishError::Validation(
                    format!(
                        "the file {} replaces changed after planning",
                        output.dest_rel
                    )
                    .into(),
                ));
            };
            self.known.record(hashed.stat, &hashed.sha256);
            mode = Some(paths::permission_bits(&dest)?);
            self.keep_replaced(bundle, track_id, output, &held)?;
        }
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Output,
            source: None,
            dest_root: output.dest_root.clone(),
            dest_rel: output.dest_rel.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: None,
            staged_sha256: output.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: output.replaces.as_ref().map(|replaced| JournalReplacement {
                rel: output.dest_rel.clone(),
                sha256: replaced.sha256.clone(),
                track_id: None,
                recycle_to: replaced.recycle_to.clone(),
            }),
        })?;
        write_staged_temp(&temp, &bytes, mode)?;
        self.journal_staged(&journal_id)
    }

    /// Keep the bytes of a file a generated one replaces: for the run's
    /// undo, and as the track's original when they are no file Library
    /// Management wrote for the album (the cover the files came with).
    fn keep_replaced(
        &self,
        bundle: &PlanBundle,
        track_id: &str,
        output: &super::planner::GeneratedOutput,
        bytes: &[u8],
    ) -> Result<(), PublishError> {
        let now_ms = self.now_ms;
        self.blobs.keep(
            &self.db,
            Lane::Background,
            "publish.keep_replaced",
            &[bytes],
            |tx, hashes| {
                let sha256 = hashes.first().ok_or_else(|| {
                    PublishError::Snapshot("the replaced file was not kept".into())
                })?;
                let snapshots = SnapshotStore::new(tx);
                snapshots.add_ref(sha256, BlobOwner::Operation, &bundle.id)?;
                if !super::operations::generated_before(tx, track_id, sha256)?
                    && super::snapshots::BaselineStore::new(tx).capture_cover(
                        track_id,
                        &output.dest_root,
                        &output.dest_rel,
                        sha256,
                        now_ms,
                    )?
                {
                    snapshots.add_ref(sha256, BlobOwner::Baseline, track_id)?;
                }
                Ok(())
            },
        )
    }

    /// Journal taking away one generated file (an undo), inserted and
    /// staged in one durable write. Nothing moves until publish; the file
    /// must still hold the bytes that were written.
    fn prepare_removal(
        &mut self,
        bundle: &PlanBundle,
        audio_journal_id: &str,
        index: usize,
        removal: &super::planner::GeneratedOutput,
    ) -> Result<(), PublishError> {
        let journal_id = removal_journal_id(audio_journal_id, index);
        let dest = self
            .sandbox
            .resolve_no_symlink(&removal.dest_root, &removal.dest_rel)?;
        self.sandbox.ensure_under_roots(&dest)?;
        let aside = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&aside)?;
        super::generated::check(&dest, &removal.sha256)?;
        let journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Delete,
            source: None,
            dest_root: removal.dest_root.clone(),
            dest_rel: removal.dest_rel.clone(),
            staged: aside.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(removal.sha256.clone()),
            staged_sha256: removal.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        };
        durable(&self.db, "publish.journal_removal", |tx| {
            let writer = JournalWriter::new(tx);
            writer.insert(&journal)?;
            writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
        })
    }

    /// Journal one file a removal takes away, inserted and staged in one
    /// durable write. Nothing moves until publish.
    fn prepare_remove(
        &mut self,
        bundle: &PlanBundle,
        removed: &RemovedFile<'_>,
    ) -> Result<(), PublishError> {
        let RemovedFile {
            journal_id,
            root_id,
            rel,
            track_id,
            file,
        } = removed;
        let journal_id = journal_id.clone();
        let dest = self.sandbox.resolve_removal(root_id, rel)?;
        let aside = self.sandbox.backup_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_removal_roots(&aside)?;
        let journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Remove,
            source: None,
            dest_root: (*root_id).to_owned(),
            dest_rel: (*rel).to_owned(),
            staged: aside.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(file.fingerprint.sha256.clone()),
            staged_sha256: file.fingerprint.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: Some(JournalReplacement {
                rel: (*rel).to_owned(),
                sha256: file.fingerprint.sha256.clone(),
                track_id: track_id.map(str::to_owned),
                recycle_to: file.recycle_to.clone(),
            }),
        };
        durable(&self.db, "publish.journal_remove", |tx| {
            let writer = JournalWriter::new(tx);
            writer.insert(&journal)?;
            writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
        })
    }

    /// Journal the file a bundle adds and write its bytes to the row's
    /// hidden temp, or, for the undo of an add, journal taking that file
    /// away (inserted and staged in one durable write; nothing moves until
    /// publish).
    fn prepare_added(
        &mut self,
        bundle: &PlanBundle,
        added: &super::add::Added,
    ) -> Result<(), PublishError> {
        let journal_id = super::add::journal_id(&bundle.id, added);
        let file = &added.file;
        let dest = self
            .sandbox
            .resolve_no_symlink(&file.root_id, &file.relative_path)?;
        self.sandbox.ensure_under_roots(&dest)?;
        let temp = self.sandbox.temp_path_for(&dest, &journal_id)?;
        self.sandbox.ensure_under_roots(&temp)?;
        let mut journal = FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::Add,
            source: None,
            dest_root: file.root_id.clone(),
            dest_rel: file.relative_path.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: None,
            staged_sha256: file.sha256.clone(),
            track_id: None,
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        };
        if added.undoes.is_some() {
            super::generated::check(&dest, &file.sha256)?;
            journal.kind = JournalKind::Delete;
            journal.source_sha256 = Some(file.sha256.clone());
            return durable(&self.db, "publish.journal_take_back", |tx| {
                let writer = JournalWriter::new(tx);
                writer.insert(&journal)?;
                writer.advance(&journal_id, JournalState::Prepared, JournalState::Staged)
            });
        }
        let bytes = self
            .added_bytes
            .take()
            .ok_or_else(|| PublishError::Journal("an added file came with no bytes".into()))?;
        if bytes.len() as u64 != file.size || sha256_hex(&bytes) != file.sha256 {
            return Err(PublishError::Validation(
                "the bytes to add are not the planned file".into(),
            ));
        }
        if let Some(parent) = dest.parent() {
            super::folders::make(&self.db, &self.sandbox, &bundle.id, &file.root_id, parent)?;
            // A folder swapped for a link while it was being made.
            paths::ensure_no_symlink_below(self.sandbox.root_dir(&file.root_id)?, parent)?;
        }
        self.journal_insert(&journal)?;
        write_staged_temp(&temp, &bytes, None)?;
        self.maybe_crash(CrashPoint::AfterTempWritten)?;
        self.journal_staged(&journal_id)
    }

    /// Journal one file a put-back brings home, then make the row's hidden
    /// temp beside home: a hard link of its recycled copy when both are on
    /// one filesystem, else a copy of it with the copy's permission bits
    /// and modified time, hashed in the one read that copies it.
    fn prepare_put_back(
        &mut self,
        bundle: &PlanBundle,
        index: usize,
        item: &super::planner::PutBackItem,
    ) -> Result<(), PublishError> {
        let journal_id = super::put_back::journal_id(&bundle.id, index);
        let home = self
            .sandbox
            .resolve_removal(&item.root_id, &item.relative_path)?;
        if let Some(parent) = home.parent() {
            super::folders::make(&self.db, &self.sandbox, &bundle.id, &item.root_id, parent)?;
        }
        let temp = self.sandbox.temp_path_for(&home, &journal_id)?;
        self.sandbox.ensure_under_removal_roots(&temp)?;
        self.journal_insert(&FileJournal {
            id: journal_id.clone(),
            bundle_id: bundle.id.clone(),
            kind: JournalKind::PutBack,
            source: None,
            dest_root: item.root_id.clone(),
            dest_rel: item.relative_path.clone(),
            staged: temp.to_string_lossy().to_string(),
            backup: None,
            source_backup: None,
            source_sha256: Some(item.fingerprint.sha256.clone()),
            staged_sha256: item.fingerprint.sha256.clone(),
            track_id: item.track_id.clone(),
            commit_as: None,
            state: JournalState::Prepared,
            seq: 0,
            replaces: None,
        })?;
        if !super::put_back::link_temp(&self.sandbox, item, &temp, self.place_seams)? {
            let copy = std::fs::symlink_metadata(&item.copy).map_err(PublishError::from)?;
            let bits = {
                use std::os::unix::fs::PermissionsExt as _;
                copy.permissions().mode() & 0o777
            };
            super::put_back::copy_into(&self.sandbox, item, &temp, bits)?;
            // The file comes home with the time it was last changed, not today.
            let dated = copy.modified().and_then(|modified| {
                use std::os::unix::fs::OpenOptionsExt as _;
                std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&temp)?
                    .set_modified(modified)
            });
            if let Err(error) = dated {
                tracing::warn!(%error, "a file put back keeps today's modified time");
            }
        }
        self.temps
            .insert(journal_id.clone(), paths::FileStat::read(&temp)?);
        self.maybe_crash(CrashPoint::AfterTempWritten)?;
        self.journal_staged(&journal_id)
    }

    /// Compensate a pre-commit failure with the unwind recovery uses:
    /// remove published destinations whose bytes still match the staged
    /// copy, restore same-path backups, delete unpublished temps, and
    /// mark journals compensated. A row whose original could not go home
    /// keeps its backup and needs attention; the publish still fails with
    /// its own error. True when a backup was kept.
    fn compensate(&mut self, bundle: &PlanBundle) -> Result<bool, PublishError> {
        Ok(self.run().unwind(&bundle.id)?.is_some())
    }
}

/// Deterministic journal ids for idempotent retry: an audio file's row,
/// then one per sidecar, generated output and removal it carries.
fn audio_journal_id(bundle_id: &str, ordinal: usize) -> String {
    format!("{bundle_id}-{ordinal:03}-audio")
}

fn sidecar_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-sidecar-{index}")
}

fn output_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-output-{index}")
}

fn removal_journal_id(audio_journal_id: &str, index: usize) -> String {
    format!("{audio_journal_id}-remove-{index}")
}

/// Probe the root a journal's file is under, by the steps its kind may
/// take: a removal's root may be a remove-only one.
pub(super) fn probe_root(sandbox: &Sandbox, journal: &FileJournal) -> Result<(), PublishError> {
    match journal.kind {
        JournalKind::Remove | JournalKind::PutBack => {
            sandbox.probe_removal_placement(&journal.dest_root)?
        }
        JournalKind::Audio
        | JournalKind::Sidecar
        | JournalKind::Artwork
        | JournalKind::Output
        | JournalKind::Add
        | JournalKind::Delete
        | JournalKind::DirRename => sandbox.probe_placement(&journal.dest_root)?,
    };
    Ok(())
}

/// Every journal row `prepare` writes for a bundle staged in full.
pub(super) fn journal_ids(bundle: &PlanBundle) -> Vec<String> {
    let mut ids = bundle
        .removal
        .as_ref()
        .map(|removal| super::remove::journal_ids(&bundle.id, removal))
        .unwrap_or_default();
    if let Some(put_back) = &bundle.put_back {
        ids.extend(super::put_back::journal_ids(&bundle.id, put_back));
    }
    ids.extend(super::add::journal_ids(bundle));
    for (ordinal, item) in bundle.items.iter().enumerate() {
        let audio = audio_journal_id(&bundle.id, ordinal);
        ids.extend((0..item.sidecars.len()).map(|index| sidecar_journal_id(&audio, index)));
        ids.extend((0..item.outputs.len()).map(|index| output_journal_id(&audio, index)));
        ids.extend((0..item.removals.len()).map(|index| removal_journal_id(&audio, index)));
        ids.push(audio);
    }
    ids
}

/// Write bytes held in memory (a generated file, a file a plugin adds) to
/// a new staged temp, with the permission bits `mode` when given, and put
/// it and its folder on disk. Whatever was under the name goes first; a
/// temp that fails part way is ours (just created), so it goes too.
fn write_staged_temp(temp: &Path, bytes: &[u8], mode: Option<u32>) -> Result<(), PublishError> {
    use std::io::Write as _;
    let written = (|| {
        let mut file = paths::create_hidden(temp).map_err(PublishError::from)?;
        file.write_all(bytes).map_err(PublishError::from)?;
        paths::lend_mode(&file, mode, temp);
        super::journal::fsync_file(&file)?;
        if let Some(parent) = temp.parent() {
            super::journal::fsync_dir(parent)?;
        }
        Ok(())
    })();
    if written.is_err()
        && let Err(error) = std::fs::remove_file(temp)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(temp = %temp.display(), %error, "partial staging temp not removed");
    }
    written
}

/// One file a removal moves, with its row's id and its track, if any.
struct RemovedFile<'a> {
    journal_id: String,
    root_id: &'a str,
    rel: &'a str,
    track_id: Option<&'a str>,
    file: &'a super::planner::RemoveFile,
}

/// Prune newly empty source parents up to (not including) the root,
/// after a moved file's source went. Each folder goes only while empty and
/// never through a link below the root. An empty folder left behind is not
/// worth a stuck write, so a failure is logged and the cleanup stands.
pub(super) fn prune_empty_parents(sandbox: &Sandbox, root_id: &str, source: &Path) {
    let Ok(root) = sandbox.root_dir(root_id) else {
        return;
    };
    prune_below(root, source);
}

/// [`prune_empty_parents`] after a removed file left for the recycle bin,
/// in any folder a removal may take files from.
pub(super) fn prune_removed_parents(sandbox: &Sandbox, root_id: &str, removed: &Path) {
    let Ok(root) = sandbox.removal_root_dir(root_id) else {
        return;
    };
    prune_below(root, removed);
}

fn prune_below(root: &Path, source: &Path) {
    let mut cursor = source.parent();
    while let Some(dir) = cursor {
        if dir == root || !dir.starts_with(root) {
            break;
        }
        if let Err(error) = paths::ensure_no_symlink_below(root, dir) {
            tracing::warn!(dir = %dir.display(), %error, "an emptied source folder was left");
            break;
        }
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                    || error.raw_os_error() == Some(libc::EEXIST) =>
            {
                break;
            }
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "an emptied source folder was left");
                break;
            }
        }
        cursor = dir.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track_commit(track_id: &str, rel_path: &str, file_path: String) -> TrackCommit {
        TrackCommit {
            track_id: track_id.to_owned(),
            root_id: "music".to_owned(),
            rel_path: rel_path.to_owned(),
            file_path,
            fingerprint: "new-sha".to_owned(),
            source: Some(("music".to_owned(), rel_path.to_owned())),
            source_sha256: Some("old-sha".to_owned()),
            mgmt_state: MgmtState::Managed,
            adopt: None,
            replaces: None,
            indexed: None,
            placed_stat: None,
            placed_file_stat: None,
            sync_stat: false,
            source_fresh: true,
            refreshed_meta: None,
            sealed: None,
            identity: None,
        }
    }

    #[test]
    fn recovery_tag_read_failure_clears_sync_stat_across_sibling_tracks() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let good = manifest_dir.join("../tests/fixtures/library/management_full.flac");
        let unreadable = manifest_dir.join("Cargo.toml");
        let mut tracks = vec![
            track_commit(
                "track-1",
                "Artist/Album/01.flac",
                good.to_string_lossy().into_owned(),
            ),
            track_commit(
                "track-2",
                "Artist/Album/02.flac",
                unreadable.to_string_lossy().into_owned(),
            ),
        ];

        read_non_adopted_before_commit(&mut tracks, true, &BTreeMap::new());

        assert!(tracks[0].refreshed_meta.is_some());
        assert!(tracks[1].refreshed_meta.is_none());
        for track in &tracks {
            assert!(
                !track.sync_stat,
                "track {} must not sync stat when a sibling tag read failed",
                track.track_id
            );
            assert!(
                track.placed_stat.is_none(),
                "track {} must clear placed_stat when a sibling tag read failed",
                track.track_id
            );
        }
    }
}
