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

mod commit;
mod prepare;
mod prepare_extras;

#[cfg(test)]
mod tests;

pub use commit::{BundleCommit, SidecarCommit, TrackCommit};
pub(crate) use commit::{JoinedAlbum, StagedTrackMeta, copy_folder, joined_album};
pub(super) use commit::{
    commit_bundle, enqueue_after_commit, give_up, index_file, mark_missing, read_adopted,
    read_non_adopted_before_commit,
};
pub(super) use prepare::{journal_ids, probe_root, prune_empty_parents, prune_removed_parents};

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Db, Durable, DurableLane};
use droppedneedle_kernel::jobs::queue::JobQueue;
use rusqlite::{Connection, OptionalExtension};

use crate::scan::models::Availability;

use super::PublishError;
use super::journal::{FileJournal, JournalState, JournalStore, JournalWriter};
use super::paths::{self, Sandbox};
use super::planner::{
    CapabilityGate, CollisionGate, CommitSeal, DiskPreflight, SealError, SealRecheck,
    SealedPreview, SpaceProbe,
};
use super::snapshots::{BlobStore, sha256_hex};
use super::tags_seam::TagDocument;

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
}
