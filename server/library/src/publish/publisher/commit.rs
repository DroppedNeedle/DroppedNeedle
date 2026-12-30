//! Atomic catalog commits, track adoption, replacement retirement, and post-commit job enqueueing.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Durable;
use droppedneedle_kernel::jobs::queue::{JobError, JobQueue};
use rusqlite::{Connection, OptionalExtension};

use crate::identity::ReleaseIdentity;
use crate::publish::PublishError;
use crate::publish::journal::MgmtState;
use crate::publish::paths;
use crate::publish::planner::{AlbumJoin, CommitSeal, JoinedTrack};
use crate::publish::snapshots::{BlobOwner, SnapshotStore, sha256_hex};
use crate::scan::models::Availability;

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
    /// them (see [`crate::publish::record::written_after`]).
    pub source: Option<(String, String)>,
    pub source_sha256: Option<String>,
    /// How the commit records the track, kept as its last outcome.
    pub mgmt_state: MgmtState,
    /// The track is new to the catalog: index the published file instead
    /// of moving an existing row (see [`MgmtState::Imported`]).
    pub adopt: Option<crate::publish::planner::Adoption>,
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
    pub removal: Option<crate::publish::planner::Removal>,
    /// The tracks a put-back indexes again.
    pub put_back: Option<crate::publish::put_back::PutBackCommit>,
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
pub(in crate::publish) fn enqueue_after_commit(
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
    crate::publish::planner::AlbumRemovedJob::enqueue(
        tx,
        jobs,
        &commit.bundle_id,
        removed,
        clock.now_secs(),
    )
    .map_err(|error| match error {
        JobError::Db(db) => PublishError::from(db),
        other => PublishError::Store(other.to_string()),
    })
}

/// Commit one bundle: check every moved track's rows are still as
/// sealed, move every track row (and its album's root) to its
/// published location, and bump the catalog revision once. A file added
/// with no track, or its undo, moves no row and skips the bump. Track and
/// album ids stay as they are. Files an import fetched for a library
/// album join it, and are placed on its edition in the same
/// transaction. An import's match is sealed in it too
/// ([`crate::identity::adopt_import`]).
pub(in crate::publish) fn commit_bundle(
    tx: &Durable<'_>,
    commit: &BundleCommit,
    clock: &dyn Clock,
    retargeter: &dyn crate::corrections::continuation::TrackRetargeter,
) -> Result<(), PublishError> {
    let conn: &Connection = tx;
    // The folders the bundle made hold its files now: no unwind removes
    // them.
    crate::publish::folders::forget(conn, &commit.bundle_id)?;
    // A file added with no track, or its undo: no catalog row moves.
    if commit.tracks.is_empty() && commit.removal.is_none() && commit.put_back.is_none() {
        return Ok(());
    }
    // Before any row moves: a removal in this commit takes files off the
    // copy it reads.
    check_copy_seals(conn, commit)?;
    if let Some(removal) = &commit.removal {
        crate::publish::remove::commit(conn, &commit.bundle_id, removal, clock.now_secs())?;
    }
    if let Some(put_back) = &commit.put_back {
        crate::publish::put_back::commit(conn, &commit.bundle_id, put_back, clock.now_secs())?;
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
    if let Some(moved) = crate::publish::planner::first_moved(conn, &sealed)? {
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
            crate::publish::record::written_after(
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
            crate::publish::HIDDEN_PREFIX,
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
    let mut seen_album_roots: HashSet<(String, &str)> = HashSet::new();
    let mut synced_album_tracks: Vec<crate::scan::sqlite_store::PublishedAlbumTrack> = Vec::new();
    // Adopted songs, as (album, track), by the people whose libraries they
    // join.
    type Landing<'a> = (&'a [crate::holdings::Holder], Vec<(String, String)>);
    let mut held_for: Vec<Landing<'_>> = Vec::new();
    for (track, written) in commit.tracks.iter().zip(&written) {
        if let Some(adoption) = &track.adopt {
            let (joined, album_id) = adopt_track(conn, track, adoption)?;
            if !adoption.holders.is_empty() {
                let holders = adoption.holders.as_slice();
                let song = (album_id, track.track_id.clone());
                match held_for.iter_mut().find(|(those, _)| *those == holders) {
                    Some((_, songs)) => songs.push(song),
                    None => held_for.push((holders, vec![song])),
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
            let needs_album_root_move = match old_stat.as_ref() {
                Some(old) => {
                    old.album_root_id.as_deref() != Some(track.root_id.as_str())
                        && seen_album_roots
                            .insert((old.local_album_id.clone(), track.root_id.as_str()))
                }
                None => true,
            };
            if needs_album_root_move {
                moved_albums.push((&track.track_id, &track.root_id));
            }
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
    // Every person keeps what they had of a song whose file was replaced or
    // had gone, now that the new row's identity is known; only then does the
    // landing add what was asked for.
    for track in &commit.tracks {
        if let Some((replaced, _)) = &track.replaces {
            let side_by_side = track.adopt.is_none();
            crate::holdings::songs::follow_track(conn, replaced, &track.track_id, side_by_side)?;
        }
        if track.adopt.is_some() {
            crate::holdings::songs::arrived(conn, &track.track_id)?;
        }
    }
    for (holders, songs) in held_for {
        let placed = crate::holdings::songs::Placed::group(songs);
        let _ = crate::holdings::land(conn, &placed, holders, crate::clock::ms(now))?;
    }
    if !commit.sidecars.is_empty() {
        let now_ms = crate::clock::ms(now);
        let baseline_refs = crate::publish::snapshots::BaselineStore::new(conn).commit_sidecars(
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
pub(in crate::publish) fn mark_missing(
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
        crate::publish::HIDDEN_PREFIX,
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
pub(in crate::publish) fn give_up(
    conn: &Connection,
    occupant: &str,
    rel_path: &str,
    file_path: &str,
) -> Result<(), PublishError> {
    let hidden = format!(
        "{}gone/{}/{}",
        crate::publish::HIDDEN_PREFIX,
        occupant,
        rel_path
    );
    // The hidden name under the same root, so the old row never points
    // at the file placed on its old path.
    let depth = Path::new(rel_path).components().count();
    let root_dir = Path::new(file_path)
        .ancestors()
        .nth(depth)
        .ok_or_else(|| PublishError::Catalog(format!("{rel_path} has no root").into()))?;
    let hidden_path = root_dir.join(&hidden).to_string_lossy().into_owned();
    conn.prepare_cached(crate::publish::sql::TRACK_SET_PATH.text())?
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
        .prepare_cached(crate::publish::sql::COPY_FOLDER.text())?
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
    adoption: &crate::publish::planner::Adoption,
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
pub(in crate::publish) fn read_adopted(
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
pub(in crate::publish) fn read_non_adopted_before_commit(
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

/// What the published file at `path` (`root_id:rel_path`) indexes as,
/// read exactly as a scan would.
pub(in crate::publish) fn index_file(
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
