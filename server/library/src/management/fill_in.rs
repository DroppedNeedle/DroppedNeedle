//! Applying a person's cache-only preview fills in what it could not read:
//! genres from ListenBrainz, lyrics from LRCLIB, the cover and ReplayGain.
//!
//! Before such an album is written, its reviewed files are planned again
//! with only the sources it waited for asked live. MusicBrainz and AcoustID
//! stay on what was cached and stay listed as deferred. The new plan
//! replaces the reviewed one only when it adds those sources where the file
//! has none (or as the preview already showed), and nothing else: every
//! file is still the one reviewed (its bytes, match, overrides and album),
//! lands on the same paths with the same sidecars, gains no warning (an ID3
//! version upgrade included) and no output that replaces a file, and every
//! other field keeps its reviewed before and after. The one warning it may
//! gain is that a source asked now did not answer. A file may lose the
//! warnings its waiting gave it. Otherwise the reviewed plan is written
//! exactly as stored. The items are replaced in one transaction before any
//! file is touched, so History and Undo read them, and the album's result
//! names every source it is written without.

use std::collections::HashMap;
use std::time::Duration;

use droppedneedle_kernel::db::{CancelFlag, Lane};

use super::enrich::{LiveSources, Source, is_unanswered_warning};
use super::models::{
    DesiredField, Eligibility, FieldMutation, JobIntent, JobMode, ManagementError, Origin,
    PinnedProfile, PlannedItem, album_will_fetch_on_apply,
};
use super::planner::{self, ClaimedDestinations, PlanContext, RUN_ANALYSIS_BUDGET};
use super::replan::preview_was_wide;
use super::selection::{self, AlbumScope};
use super::service::Management;
use super::store::{self, Snapshot};
use crate::jobs;
use crate::publish::{
    Capability, FileFingerprint, GeneratedOutput, OutputKind, PlanItem, PlanKind, TagTarget,
    TagUpdates,
};
use crate::tags::TagField;

/// The sources an apply may look up, in the order a note names them.
const LOOKED_UP: [Source; 4] = [
    Source::Listenbrainz,
    Source::Lrclib,
    Source::Cover,
    Source::Replaygain,
];

/// One apply run's fill-in, kept across its albums.
pub(super) struct FillIn {
    pinned: PinnedProfile,
    intent: JobIntent,
    wide: bool,
    /// Every applied album's destinations, built on first use.
    claims: Option<ClaimedDestinations>,
    /// Loudness measuring time left for this run.
    analysis_left: Duration,
}

/// What filling in one album did.
pub(super) enum Filled {
    /// Whether sources were looked up (the run's checks are then made
    /// again), and the line naming what the album is written without.
    Done {
        looked: bool,
        left_out: Option<String>,
    },
    /// The worker no longer holds the job: nothing was stored.
    LeaseLost,
}

const UNTOUCHED: Filled = Filled::Done {
    looked: false,
    left_out: None,
};

/// Whether `snapshot` is a person's cache-only profile plan whose uncached
/// sources applying it looks up.
pub(super) fn snapshot_fills_in_on_apply(snapshot: &Snapshot) -> bool {
    let intent = snapshot.intent();
    snapshot.origin == Origin::Manual.as_str()
        && snapshot.proposed_settings_revision.is_none()
        && !intent.fetch_online
        && !intent.direct_apply
        && intent.tag_edit.is_none()
        && intent.edition.is_none()
}

impl Management {
    /// The fill-in for applying `snapshot`, or `None` unless it is a
    /// person's Apply of a profile preview planned from caches.
    pub(super) fn fill_in_run(
        &self,
        snapshot: &Snapshot,
    ) -> Result<Option<FillIn>, ManagementError> {
        let from_caches =
            snapshot.job_mode() == Some(JobMode::Apply) && snapshot_fills_in_on_apply(snapshot);
        if !from_caches {
            return Ok(None);
        }
        Ok(Some(FillIn {
            pinned: Self::pinned(snapshot)?,
            wide: preview_was_wide(snapshot)?,
            intent: snapshot.intent(),
            claims: None,
            analysis_left: RUN_ANALYSIS_BUDGET,
        }))
    }

    /// Look up what album `ordinal` waited for and store the filled plan
    /// when it fits. Runs before the album's bundle id is recorded; a later
    /// attempt at the album writes what the first one stored.
    pub(super) fn fill_in(
        &self,
        run: &mut FillIn,
        snapshot: &Snapshot,
        ordinal: i64,
        worker: &str,
    ) -> Result<Filled, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        if let Some(finished) = settle_leftover_fill_in(
            &self.parts.db,
            &self.parts.active_staged,
            job_id,
            ordinal,
            worker,
            self.parts.clock.now_secs(),
        )? {
            return Ok(finished);
        }
        let (earlier, reviewed) =
            self.parts
                .db
                .read_blocking("management.fill_in_reviewed", |conn| {
                    Ok::<_, ManagementError>((
                        jobs::work_bundle(conn, job_id, ordinal)?,
                        store::bundle_items(conn, job_id, ordinal)?,
                    ))
                })?;
        let waited = deferred_in(&reviewed);
        let live = if run.analysis_left.is_zero() {
            waited.without(Source::Replaygain)
        } else {
            waited
        };
        let Some(first) = reviewed.first() else {
            return Ok(UNTOUCHED);
        };
        if earlier.is_some() || reviewed.iter().any(|item| item.desired.recycle_incoming) {
            return Ok(UNTOUCHED);
        }
        if live == LiveSources::NONE {
            return Ok(Filled::Done {
                looked: false,
                left_out: left_out_note(waited),
            });
        }
        // An album that changed since the preview is refused by publish.
        let Some((scope, tracks, scanned)) =
            self.parts
                .db
                .read_blocking("management.fill_in_album", |conn| {
                    let Some((album_id, album_revision)) =
                        store::album_by_id_if_live(conn, &first.album_id)?
                    else {
                        return Ok::<_, ManagementError>(None);
                    };
                    if album_revision != first.album_revision {
                        return Ok(None);
                    }
                    let mut scope = AlbumScope {
                        album_id,
                        album_revision,
                        track_ids: None,
                    };
                    let mut tracks = selection::tracks(conn, &scope)?;
                    // A pick of single files is planned as that pick.
                    let picked: Vec<String> = reviewed
                        .iter()
                        .filter_map(|item| item.track_id.clone())
                        .collect();
                    if tracks.len() != picked.len()
                        || tracks.iter().any(|track| !picked.contains(&track.id))
                    {
                        tracks.retain(|track| picked.contains(&track.id));
                        scope.track_ids = Some(picked);
                    }
                    let scanned: HashMap<String, String> =
                        super::automatic::album_files(conn, &scope.album_id)?
                            .into_iter()
                            .map(|file| (file.id, file.stat_revision))
                            .collect();
                    Ok(Some((scope, tracks, scanned)))
                })?
        else {
            return Ok(UNTOUCHED);
        };
        let Some(album_root) = tracks.first().map(|track| track.root_id.as_str()) else {
            return Ok(UNTOUCHED);
        };
        if !self.heartbeat(job_id, worker)? {
            return Ok(Filled::LeaseLost);
        }
        let replanner = self.replanner(run.pinned.for_root(album_root).clone())?;
        // Pinned as the preview pinned them: a file never managed keeps
        // its stat, which publish checks, and is not hashed twice.
        let ctx = PlanContext {
            analysis_until: std::time::Instant::now() + run.analysis_left,
            defer_unmanaged_hash: true,
            ..replanner.context(&self.parts, snapshot, &run.intent, run.wide, live)
        };
        let planned =
            planner::plan_album(&ctx, &scope, &tracks, ordinal, first.ordinal, true, None);
        let spent = *ctx
            .analysis_spent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        run.analysis_left = run.analysis_left.saturating_sub(spent);
        if !self.heartbeat(job_id, worker)? {
            return Ok(Filled::LeaseLost);
        }
        let left_out = || Filled::Done {
            looked: true,
            left_out: left_out_note(waited),
        };
        let mut filled = match planned {
            Ok(filled) => filled,
            Err(error) => {
                tracing::warn!(%error, job_id, ordinal, "filling in the album did not plan");
                return Ok(left_out());
            }
        };
        let mut claims = match run.claims.take() {
            Some(claims) => claims,
            None => self.parts.db.read_long(
                "management.fill_in_claims",
                &CancelFlag::never(),
                |conn| {
                    let mut claims = ClaimedDestinations::default();
                    store::each_applied_bundle(conn, job_id, |items| {
                        if let Some(item) = items.first() {
                            let patterns = &run
                                .pinned
                                .for_root(&item.source_root)
                                .profile
                                .artwork
                                .local_file_patterns;
                            claims.seed_bundle(patterns, items);
                        }
                    })?;
                    Ok::<_, ManagementError>(claims)
                },
            )?,
        };
        let patterns = &ctx.pinned.profile.artwork.local_file_patterns;
        planner::resolve_preview_collisions(&mut claims, patterns, &mut filled);
        let fits = differs(&reviewed, &filled, live, &scanned);
        if fits.is_none() {
            claims.seed_bundle(patterns, &filled);
        }
        run.claims = Some(claims);
        if let Some(why) = fits {
            tracing::info!(job_id, ordinal, why, "album written as reviewed");
            return Ok(left_out());
        }
        let now = self.parts.clock.now_secs();
        let cleared_deferred = !album_will_fetch_on_apply(&reviewed).is_empty()
            && album_will_fetch_on_apply(&filled).is_empty();
        let stored = if reviewed.len() + filled.len() <= store::PLAN_ITEM_CHUNK_SIZE {
            for (filled, reviewed) in filled.iter_mut().zip(&reviewed) {
                filled.ordinal = reviewed.ordinal;
            }
            self.parts
                .db
                .write_blocking(Lane::Background, "management.fill_in", |tx| {
                    if !jobs::holds(tx, job_id, worker)? {
                        return Ok::<_, ManagementError>(false);
                    }
                    let current = store::snapshot(tx, job_id)?.ok_or(ManagementError::NotFound(
                        "This management job does not exist.",
                    ))?;
                    if current.staging_cursor.is_some() {
                        return Ok(false);
                    }
                    store::delete_bundle_items(tx, job_id, ordinal)?;
                    store::insert_items(tx, job_id, &current, &filled, now)?;
                    let mut summary = current.summary();
                    for item in &reviewed {
                        summary.uncount(item);
                    }
                    for item in &filled {
                        summary.count(item);
                    }
                    if cleared_deferred {
                        summary.deferred_bundle_count = (summary.deferred_bundle_count - 1).max(0);
                    }
                    store::update_snapshot_summary(tx, job_id, &summary, now)?;
                    store::bump_plan_changed(tx, job_id)?;
                    Ok(true)
                })?
        } else {
            store_fill_in_chunked(
                &self.parts.db,
                &self.parts.boot_id,
                &self.parts.active_staged,
                job_id,
                ordinal,
                worker,
                &reviewed,
                &mut filled,
                cleared_deferred,
                now,
            )?
        };
        if !stored {
            return Ok(Filled::LeaseLost);
        }
        // Left out: what waited but was not asked, and what was asked but
        // did not answer.
        let unanswered = deferred_in(&filled);
        Ok(Filled::Done {
            looked: true,
            left_out: left_out_note(LiveSources::of(LOOKED_UP.into_iter().filter(|source| {
                waited.contains(*source)
                    && (!live.contains(*source) || unanswered.contains(*source))
            }))),
        })
    }
}

/// Clean up or complete any leftover `fill_in:`/`fill_in_swap:` cursor on
/// `job_id` left behind by a paused or evicted worker in the same process,
/// even when the cursor belongs to a different bundle ordinal than `ordinal`.
/// Returns `Some(...)` when the swap was already complete for `ordinal` or the
/// worker lost its lease.
fn settle_leftover_fill_in(
    db: &droppedneedle_kernel::db::Db,
    active_staged: &store::ActiveStaged,
    job_id: &str,
    ordinal: i64,
    worker: &str,
    now: f64,
) -> Result<Option<Filled>, ManagementError> {
    let mut active_guard = active_staged.enter(job_id);
    let cursor = db.read_blocking("management.fill_in_cursor", |conn| {
        Ok::<_, ManagementError>(store::snapshot(conn, job_id)?.and_then(|s| s.staging_cursor))
    })?;
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let Some(parsed) = store::parse_staging_cursor(&cursor) else {
        return Ok(None);
    };
    match parsed {
        store::StagingCursor::FillIn {
            bundle_ordinal,
            next_ordinal,
            ..
        } => {
            let rolled =
                rollback_fill_in_stage(db, job_id, bundle_ordinal, next_ordinal, worker, &cursor);
            match rolled {
                Ok(true) => Ok(None),
                Ok(false) => {
                    active_guard.mark_unsettled();
                    Ok(Some(Filled::LeaseLost))
                }
                Err(error) => {
                    active_guard.mark_unsettled();
                    Err(error)
                }
            }
        }
        store::StagingCursor::FillInSwap {
            bundle_ordinal,
            next_ordinal,
            ..
        } => {
            let finished = finish_fill_in_swap(
                db,
                job_id,
                bundle_ordinal,
                next_ordinal,
                worker,
                &cursor,
                now,
            );
            match finished {
                Ok(true) => {
                    if bundle_ordinal == ordinal {
                        Ok(Some(Filled::Done {
                            looked: true,
                            left_out: None,
                        }))
                    } else {
                        Ok(None)
                    }
                }
                Ok(false) => {
                    active_guard.mark_unsettled();
                    Ok(Some(Filled::LeaseLost))
                }
                Err(error) => {
                    active_guard.mark_unsettled();
                    Err(error)
                }
            }
        }
        _ => Ok(None),
    }
}

/// Stage replacement items out-of-band at `ordinal >= next_ordinal`, keep
/// `reviewed` untouched until all insert chunks finish, then swap via
/// `fill_in_swap:` in `<= 500`-row delete chunks.
#[allow(clippy::too_many_arguments)]
fn store_fill_in_chunked(
    db: &droppedneedle_kernel::db::Db,
    boot_id: &str,
    active_staged: &store::ActiveStaged,
    job_id: &str,
    ordinal: i64,
    worker: &str,
    reviewed: &[PlannedItem],
    filled: &mut [PlannedItem],
    cleared_deferred: bool,
    now: f64,
) -> Result<bool, ManagementError> {
    let mut active_guard = active_staged.enter(job_id);
    let first_end = store::PLAN_ITEM_CHUNK_SIZE.min(filled.len());
    let first = db.write_blocking(Lane::Background, "management.fill_in", |tx| {
        if !jobs::holds(tx, job_id, worker)? {
            return Ok::<_, ManagementError>(None);
        }
        let current = store::snapshot(tx, job_id)?.ok_or(ManagementError::NotFound(
            "This management job does not exist.",
        ))?;
        if current.staging_cursor.is_some() {
            return Ok(None);
        }
        let next_ordinal = store::max_plan_ordinal(tx, job_id)? + 1;
        let stage_cursor = store::fill_in_staging_cursor(boot_id, ordinal, next_ordinal);
        for (idx, item) in filled.iter_mut().enumerate() {
            item.ordinal = next_ordinal + idx as i64;
            item.bundle_ordinal = ordinal;
        }
        store::set_staging_cursor(tx, job_id, Some(&stage_cursor))?;
        store::insert_items(tx, job_id, &current, &filled[..first_end], now)?;
        Ok(Some((current, next_ordinal, stage_cursor)))
    })?;
    let Some((staged_snap, next_ordinal, stage_cursor)) = first else {
        return Ok(false);
    };

    for start in (first_end..filled.len()).step_by(store::PLAN_ITEM_CHUNK_SIZE) {
        let end = (start + store::PLAN_ITEM_CHUNK_SIZE).min(filled.len());
        let chunk = &filled[start..end];
        let kept = db.write_blocking(Lane::Background, "management.fill_in", |tx| {
            if !jobs::holds(tx, job_id, worker)? {
                return Ok::<_, ManagementError>(false);
            }
            let current = store::snapshot(tx, job_id)?.ok_or(ManagementError::NotFound(
                "This management job does not exist.",
            ))?;
            if current.staging_cursor.as_deref() != Some(stage_cursor.as_str()) {
                return Ok(false);
            }
            store::insert_items(tx, job_id, &staged_snap, chunk, now)?;
            Ok(true)
        });
        match kept {
            Ok(true) => {}
            Ok(false) => {
                active_guard.mark_unsettled();
                return Ok(false);
            }
            Err(error) => {
                if !matches!(
                    rollback_fill_in_stage(
                        db,
                        job_id,
                        ordinal,
                        next_ordinal,
                        worker,
                        &stage_cursor
                    ),
                    Ok(true)
                ) {
                    active_guard.mark_unsettled();
                }
                return Err(error);
            }
        }
    }

    let swap_cursor = store::fill_in_swap_cursor(boot_id, ordinal, next_ordinal);
    let started_swap = db.write_blocking(Lane::Background, "management.fill_in_swap", |tx| {
        if !jobs::holds(tx, job_id, worker)? {
            return Ok::<_, ManagementError>(None);
        }
        let current = store::snapshot(tx, job_id)?.ok_or(ManagementError::NotFound(
            "This management job does not exist.",
        ))?;
        if !store::swap_staging_cursor(tx, job_id, &stage_cursor, Some(&swap_cursor))? {
            return Ok(None);
        }
        let mut summary = current.summary();
        for item in reviewed {
            summary.uncount(item);
        }
        for item in filled.iter() {
            summary.count(item);
        }
        if cleared_deferred {
            summary.deferred_bundle_count = (summary.deferred_bundle_count - 1).max(0);
        }
        store::update_snapshot_summary(tx, job_id, &summary, now)?;
        store::delete_bundle_items_before_chunk(
            tx,
            job_id,
            ordinal,
            next_ordinal,
            store::PLAN_ITEM_CHUNK_SIZE,
            &swap_cursor,
        )?;
        let more = store::has_bundle_items_before(tx, job_id, ordinal, next_ordinal)?;
        if !more {
            store::swap_staging_cursor(tx, job_id, &swap_cursor, None)?;
            let buckets = store::preview_album_bucket_counts(tx, job_id)?;
            summary.ready_bundle_count = buckets.ready;
            summary.needs_call_bundle_count = buckets.needs_call;
            summary.organized_bundle_count = buckets.organized;
            summary.deferred_bundle_count = buckets.deferred;
            summary.deferred_no_change_bundle_count = buckets.deferred_no_change;
            store::update_snapshot_summary(tx, job_id, &summary, now)?;
            store::bump_plan_changed(tx, job_id)?;
        }
        Ok(Some(more))
    });
    let more = match started_swap {
        Ok(Some(more)) => more,
        Ok(None) => {
            active_guard.mark_unsettled();
            return Ok(false);
        }
        Err(error) => {
            if !matches!(
                rollback_fill_in_stage(db, job_id, ordinal, next_ordinal, worker, &stage_cursor),
                Ok(true)
            ) {
                active_guard.mark_unsettled();
            }
            return Err(error);
        }
    };
    if !more {
        return Ok(true);
    }
    let finished =
        finish_fill_in_swap(db, job_id, ordinal, next_ordinal, worker, &swap_cursor, now);
    if !matches!(finished, Ok(true)) {
        active_guard.mark_unsettled();
    }
    finished
}

fn rollback_fill_in_stage(
    db: &droppedneedle_kernel::db::Db,
    job_id: &str,
    ordinal: i64,
    next_ordinal: i64,
    worker: &str,
    stage_cursor: &str,
) -> Result<bool, ManagementError> {
    loop {
        let step = db.write_blocking(Lane::Background, "management.fill_in_rollback", |tx| {
            if !jobs::holds(tx, job_id, worker)? {
                return Ok::<_, ManagementError>(None);
            }
            Ok(Some(store::delete_bundle_items_from_chunk(
                tx,
                job_id,
                ordinal,
                next_ordinal,
                store::PLAN_ITEM_CHUNK_SIZE,
                stage_cursor,
            )?))
        })?;
        match step {
            None => return Ok(false),
            Some(deleted) if deleted < store::PLAN_ITEM_CHUNK_SIZE => break,
            Some(_) => {}
        }
    }
    db.write_blocking(
        Lane::Background,
        "management.fill_in_rollback_clear",
        |tx| {
            if !jobs::holds(tx, job_id, worker)? {
                return Ok::<_, ManagementError>(false);
            }
            store::swap_staging_cursor(tx, job_id, stage_cursor, None)?;
            Ok(true)
        },
    )
}

fn finish_fill_in_swap(
    db: &droppedneedle_kernel::db::Db,
    job_id: &str,
    ordinal: i64,
    next_ordinal: i64,
    worker: &str,
    swap_cursor: &str,
    now: f64,
) -> Result<bool, ManagementError> {
    loop {
        let step = db.write_blocking(Lane::Background, "management.fill_in_swap", |tx| {
            if !jobs::holds(tx, job_id, worker)? {
                return Ok::<_, ManagementError>(None);
            }
            let deleted = store::delete_bundle_items_before_chunk(
                tx,
                job_id,
                ordinal,
                next_ordinal,
                store::PLAN_ITEM_CHUNK_SIZE,
                swap_cursor,
            )?;
            if store::has_bundle_items_before(tx, job_id, ordinal, next_ordinal)? {
                return Ok(if deleted == 0 { None } else { Some(false) });
            }
            if store::swap_staging_cursor(tx, job_id, swap_cursor, None)? {
                if let Some(snap) = store::snapshot(tx, job_id)? {
                    let mut summary = snap.summary();
                    let buckets = store::preview_album_bucket_counts(tx, job_id)?;
                    summary.ready_bundle_count = buckets.ready;
                    summary.needs_call_bundle_count = buckets.needs_call;
                    summary.organized_bundle_count = buckets.organized;
                    summary.deferred_bundle_count = buckets.deferred;
                    summary.deferred_no_change_bundle_count = buckets.deferred_no_change;
                    store::update_snapshot_summary(tx, job_id, &summary, now)?;
                }
                store::bump_plan_changed(tx, job_id)?;
            }
            Ok(Some(true))
        })?;
        match step {
            None => return Ok(false),
            Some(true) => return Ok(true),
            Some(false) => {}
        }
    }
}

/// The sources an apply looks up that `items` list as deferred.
fn deferred_in(items: &[PlannedItem]) -> LiveSources {
    LiveSources::of(LOOKED_UP.into_iter().filter(|source| {
        items.iter().any(|item| {
            item.diff
                .deferred_sources
                .iter()
                .any(|name| name == source.as_str())
        })
    }))
}

/// The line an album's result carries when it is written without
/// `sources`, or `None` when it has them all.
fn left_out_note(sources: LiveSources) -> Option<String> {
    let names: Vec<&str> = LOOKED_UP
        .into_iter()
        .filter(|source| sources.contains(*source))
        .map(|source| match source {
            Source::Listenbrainz => "genres",
            Source::Lrclib => "lyrics",
            Source::Cover => "cover",
            _ => "ReplayGain",
        })
        .collect();
    let list = match names.split_last()? {
        (last, []) => (*last).to_owned(),
        (last, rest) => format!("{} and {last}", rest.join(", ")),
    };
    Some(format!("Not added: {list}."))
}

/// The source that writes `field`, among those an apply looks up.
fn source_of(field: TagField) -> Option<Source> {
    match field {
        TagField::Genre => Some(Source::Listenbrainz),
        TagField::Lyrics => Some(Source::Lrclib),
        TagField::ReplayGainTrackGain
        | TagField::ReplayGainTrackPeak
        | TagField::ReplayGainAlbumGain
        | TagField::ReplayGainAlbumPeak => Some(Source::Replaygain),
        _ => None,
    }
}

/// Whether two pins name the same bytes: by hash when both hold one, else
/// by the exact file stat (device, inode, size, mtime and ctime).
fn same_bytes(was: &FileFingerprint, now: &FileFingerprint) -> bool {
    if was.sha256.is_empty() || now.sha256.is_empty() {
        was.stat.is_some() && was.stat == now.stat && was.size == now.size
    } else {
        was.size == now.size && was.sha256 == now.sha256
    }
}

/// A mutation's `before` that holds nothing.
fn is_empty(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::String(text) => text.is_empty(),
        serde_json::Value::Array(values) => values.iter().all(is_empty),
        _ => false,
    }
}

/// Whether a stored field name belongs to a source `live` looked up. The
/// embedded pictures are listed as `pictures`.
fn looked_up(name: &str, live: LiveSources) -> bool {
    if name == "pictures" {
        return live.contains(Source::Cover);
    }
    TagField::from_managed_name(name)
        .and_then(|(field, _)| source_of(field))
        .is_some_and(|source| live.contains(source))
}

fn output_looked_up(kind: OutputKind, live: LiveSources) -> bool {
    match kind {
        OutputKind::Artwork => live.contains(Source::Cover),
        OutputKind::Lyrics => live.contains(Source::Lrclib),
    }
}

/// `outputs` new beside `reviewed` must come from a looked-up source and
/// land on an empty path; those reviewed must stay as they were.
fn outputs_fit(
    reviewed: &[GeneratedOutput],
    filled: &[GeneratedOutput],
    live: LiveSources,
) -> bool {
    reviewed.iter().all(|output| filled.contains(output))
        && filled
            .iter()
            .filter(|output| !reviewed.contains(output))
            .all(|output| {
                output_looked_up(output.kind, live) && output.replaces.is_none() && !output.put_back
            })
}

/// The updates outside the looked-up sources.
fn updates_outside(updates: &TagUpdates, live: LiveSources) -> TagUpdates {
    let mut kept = TagUpdates::new();
    for target in updates.targets() {
        let field = match target {
            TagTarget::Field(field) | TagTarget::Spelling(field, _) => Some(*field),
            TagTarget::Native(_) => None,
        };
        if !field
            .and_then(source_of)
            .is_some_and(|source| live.contains(source))
            && let Some(values) = updates.get(target)
        {
            kept.insert(target.clone(), values.clone());
        }
    }
    if !live.contains(Source::Cover)
        && let Some(pictures) = updates.pictures()
    {
        kept.set_pictures(pictures.to_vec());
    }
    kept
}

/// A plan with the parts the looked-up sources may change taken out, and
/// its pins compared on their own.
fn plan_outside(
    plan: &PlanItem,
    live: LiveSources,
) -> Result<serde_json::Value, serde_json::Error> {
    let changes_tags = [Source::Listenbrainz, Source::Lrclib, Source::Replaygain]
        .into_iter()
        .any(|source| live.contains(source));
    let mut plan = plan.clone();
    plan.fingerprint = FileFingerprint {
        size: 0,
        sha256: String::new(),
        stat: None,
    };
    plan.staged_bytes_estimate = 0;
    plan.capabilities.retain(|capability| match capability {
        Capability::Metadata => !changes_tags,
        Capability::Genre => !live.contains(Source::Listenbrainz),
        Capability::Artwork => !live.contains(Source::Cover),
        _ => true,
    });
    plan.managed_updates = updates_outside(&plan.managed_updates, live);
    plan.outputs
        .retain(|output| !output_looked_up(output.kind, live));
    serde_json::to_value(plan)
}

fn fields_outside(fields: &[DesiredField], live: LiveSources) -> Vec<&DesiredField> {
    fields
        .iter()
        .filter(|field| !looked_up(&field.name, live))
        .collect()
}

fn mutations_outside(mutations: &[FieldMutation], live: LiveSources) -> Vec<&FieldMutation> {
    mutations
        .iter()
        .filter(|mutation| !looked_up(&mutation.name, live))
        .collect()
}

fn sources_outside(sources: &[String], live: LiveSources) -> Vec<&String> {
    sources
        .iter()
        .filter(|name| Source::parse(name).is_none_or(|source| !live.contains(source)))
        .collect()
}

/// Why `filled` cannot stand in for `reviewed`, or `None` when it adds
/// what the `live` sources looked up and nothing else. `scanned` holds
/// each file's scanned stat, the pin of a file the preview left alone.
fn differs(
    reviewed: &[PlannedItem],
    filled: &[PlannedItem],
    live: LiveSources,
    scanned: &HashMap<String, String>,
) -> Option<&'static str> {
    if reviewed.len() != filled.len() {
        return Some("the album's files changed");
    }
    // The preview read the album no earlier than its newest pinned file
    // changed: a file changed later was changed after the preview.
    let read_after = reviewed
        .iter()
        .filter_map(|item| item.desired.plan.as_ref()?.fingerprint.stat)
        .map(|stat| stat.ctime_ns)
        .max();
    for (old, new) in reviewed.iter().zip(filled) {
        // The preview did not ask the sources it deferred, so it said
        // nothing about them. A source asked now that does not answer says
        // so, and the file carries that warning (and no other new one).
        let gains_only_unanswered =
            new.facts.warnings.iter().all(|warning| {
                old.facts.warnings.contains(warning) || is_unanswered_warning(warning)
            });
        if old.track_id != new.track_id
            || old.album_id != new.album_id
            || old.album_revision != new.album_revision
            || old.source_root != new.source_root
            || old.source_rel != new.source_rel
            || old.dest_root != new.dest_root
            || old.dest_rel != new.dest_rel
            // A file loses the warnings its deferred sources gave it.
            || !(old.eligibility == new.eligibility
                || (old.eligibility == Eligibility::Warning
                    && new.eligibility == Eligibility::Eligible)
                || (old.eligibility == Eligibility::Eligible
                    && new.eligibility == Eligibility::Warning
                    && gains_only_unanswered))
        {
            return Some("a file is planned differently");
        }
        if !gains_only_unanswered {
            return Some("a file gains a warning");
        }
        let facts = |item: &PlannedItem| super::models::ItemFacts {
            warnings: Vec::new(),
            ..item.facts.clone()
        };
        if facts(old) != facts(new) {
            return Some("a file's facts changed");
        }
        let (was, now) = (&old.desired, &new.desired);
        if was.recycle_first != now.recycle_first
            || was.recycle_incoming != now.recycle_incoming
            || fields_outside(&was.fields, live) != fields_outside(&now.fields, live)
            || (!live.contains(Source::Cover) && was.artwork != now.artwork)
        {
            return Some("a field outside the looked-up sources changes");
        }
        let (was, now) = (&old.diff, &new.diff);
        // A looked-up value only fills a gap, or makes a change the
        // preview showed: one the file holds was shown as kept.
        if now.field_mutations.iter().any(|mutation| {
            looked_up(&mutation.name, live)
                && !is_empty(&mutation.before)
                && !was.field_mutations.contains(mutation)
        }) {
            return Some("a looked-up value replaces one the file holds");
        }
        if mutations_outside(&was.field_mutations, live)
            != mutations_outside(&now.field_mutations, live)
            || sources_outside(&was.deferred_sources, live)
                != sources_outside(&now.deferred_sources, live)
            || was.path_changed != now.path_changed
            || was.sidecars != now.sidecars
            || was.removed_generated != now.removed_generated
            || was.scrubbed_raw_tags != now.scrubbed_raw_tags
            || (was.tags_changed && !now.tags_changed)
            || (!live.contains(Source::Cover) && was.artwork_changed != now.artwork_changed)
        {
            return Some("a change outside the looked-up sources differs");
        }
        let generated_fits = was
            .generated
            .iter()
            .all(|file| now.generated.contains(file))
            && now
                .generated
                .iter()
                .filter(|file| !was.generated.contains(file))
                .all(|file| match file.kind.as_str() {
                    "artwork" => live.contains(Source::Cover),
                    "lyrics" => live.contains(Source::Lrclib),
                    _ => false,
                });
        if !generated_fits {
            return Some("a generated file differs");
        }
        match (&old.desired.plan, &new.desired.plan) {
            (None, None) => {}
            (Some(_), None) => return Some("a reviewed write is gone"),
            (Some(was), Some(now)) => {
                if !same_bytes(&was.fingerprint, &now.fingerprint) {
                    return Some("a file changed since the preview");
                }
                if !outputs_fit(&was.outputs, &now.outputs, live) {
                    return Some("a generated file differs");
                }
                match (plan_outside(was, live), plan_outside(now, live)) {
                    (Ok(was), Ok(now)) if was == now => {}
                    _ => return Some("the write differs outside the looked-up sources"),
                }
            }
            // A file the preview left alone pinned nothing: its scanned
            // size and mtime, and a ctime no newer than the album's pinned
            // files, stand in for the bytes reviewed.
            (None, Some(now)) => {
                let scanned = old.track_id.as_ref().and_then(|id| scanned.get(id));
                let pinned = now.fingerprint.stat.as_ref().is_some_and(|stat| {
                    read_after.is_some_and(|read| stat.ctime_ns <= read)
                        && scanned.is_some_and(|scanned| {
                            *scanned == crate::scan::exact_stat_revision(stat.size, stat.mtime_ns)
                        })
                }) && (old.fingerprint.is_empty()
                    || now.fingerprint.sha256.is_empty()
                    || old.fingerprint == now.fingerprint.sha256);
                if !pinned {
                    return Some("a file changed since the preview");
                }
                let adds_only = now.kind == PlanKind::SamePath
                    && now.sidecars.is_empty()
                    && now.removals.is_empty()
                    && now.replaces.is_none()
                    && now.adopt.is_none()
                    && !now.normalize_tags
                    && now.raw_header_restore.is_none()
                    && updates_outside(&now.managed_updates, live).is_empty()
                    && outputs_fit(&[], &now.outputs, live);
                if !adds_only {
                    return Some("a file the preview left alone gains other changes");
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::OperationKind;
    use crate::management::models::{DesiredDocument, ItemDiff, ItemFacts, Revisions, Summary};
    use droppedneedle_kernel::db::{Db, DbError};

    fn item(ordinal: i64, deferred: &[&str]) -> PlannedItem {
        PlannedItem {
            ordinal,
            bundle_ordinal: 0,
            album_id: "al-fill".to_owned(),
            artist_id: None,
            album_revision: 1,
            track_id: None,
            source_root: "r1".to_owned(),
            source_rel: format!("Artist/Box/{ordinal:04}.flac"),
            dest_root: Some("r1".to_owned()),
            dest_rel: Some(format!("Artist/Box/{ordinal:04}.flac")),
            eligibility: Eligibility::Eligible,
            estimated_bytes: 0,
            fingerprint: format!("fp-{ordinal:04}"),
            desired: DesiredDocument::default(),
            diff: ItemDiff {
                deferred_sources: deferred.iter().map(|s| (*s).to_owned()).collect(),
                ..ItemDiff::default()
            },
            facts: ItemFacts::default(),
        }
    }

    #[test]
    fn fill_in_chunked_over_500_is_atomic_on_crash_and_swaps_cleanly() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("mgmt-fill-in-505").unwrap();
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();

        db.write_blocking(Lane::Foreground, "test.seed_fill_in", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                   VALUES ('ar-fill', 'Artist', 'artist', 'person', 1, 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('al-fill', 'r1', 'g-fill', 'Box', 'box', 'ar-fill', 'automatic', 1, 1);",
            )?;
            Ok::<_, DbError>(())
        })
        .unwrap();

        let count = store::PLAN_ITEM_CHUNK_SIZE + 5;
        let reviewed: Vec<PlannedItem> = (0..count as i64)
            .map(|ord| item(ord, &["listenbrainz"]))
            .collect();
        let mut filled: Vec<PlannedItem> = (0..count as i64).map(|ord| item(ord, &[])).collect();
        let summary = Summary {
            bundle_count: 1,
            item_count: count as i64,
            deferred_bundle_count: 1,
            ..Summary::default()
        };
        let revisions = Revisions {
            profile: "p1".to_owned(),
            settings: "s1".to_owned(),
            naming: "n1".to_owned(),
            policy: "pol1".to_owned(),
            overrides: "ov1".to_owned(),
        };
        let intent = JobIntent::default();
        let new_job = store::NewJob {
            id: "job-fill-505",
            requested_by: None,
            idempotency_key: None,
            mode: JobMode::Apply.as_str(),
            selection_json: "{}",
            profile_snapshot_json: "{}",
            revisions: &revisions,
            catalog_revision: 1,
            now: 100.0,
            expires_at: 200.0,
            target_root_id: None,
            linked_job_id: None,
            summary: &summary,
            origin: Origin::Manual,
            intent: &intent,
            proposed_settings_revision: None,
        };

        db.write_blocking(Lane::Foreground, "test.insert_fill_job", |tx| {
            store::insert_ready_job(tx, &new_job, &reviewed[..500])?;
            let snap = store::snapshot(tx, "job-fill-505")?.expect("snap");
            store::insert_items(tx, "job-fill-505", &snap, &reviewed[500..], 100.0)?;
            tx.execute(
                "UPDATE library_management_job_snapshots SET phase = 'applying' WHERE job_id = 'job-fill-505'",
                [],
            )?;
            tx.execute(
                "UPDATE library_operation_jobs SET state = 'queued' WHERE id = 'job-fill-505'",
                [],
            )?;
            Ok::<_, ManagementError>(())
        })
        .unwrap();

        // A. Simulate crash mid-fill-in under a foreign boot_id: 500 staged rows
        // written at ordinal >= 505. Startup recovery must drop only the staged
        // rows and preserve all 505 reviewed rows intact.
        let foreign_cursor = store::fill_in_staging_cursor("boot-old", 0, count as i64);
        db.write_blocking(Lane::Background, "test.seed_crashed_fill_in", |tx| {
            let snap = store::snapshot(tx, "job-fill-505")?.expect("snap");
            let staged: Vec<PlannedItem> =
                (0..500_i64).map(|i| item(count as i64 + i, &[])).collect();
            store::set_staging_cursor(tx, "job-fill-505", Some(&foreign_cursor))?;
            store::insert_items(tx, "job-fill-505", &snap, &staged, 101.0)?;
            Ok::<_, ManagementError>(())
        })
        .unwrap();
        let active_staged = store::ActiveStaged::default();
        store::recover_staged_jobs(&db, "boot-live", &active_staged, 102.0)
            .expect("recover crashed fill_in");
        db.read_blocking("test.verify_crashed_fill_in", |conn| {
            let snap = store::snapshot(conn, "job-fill-505")?.expect("snap");
            assert!(snap.staging_cursor.is_none());
            let items = store::bundle_items(conn, "job-fill-505", 0)?;
            assert_eq!(items.len(), count);
            assert!(
                items
                    .iter()
                    .all(|it| it.ordinal < count as i64
                        && it.diff.deferred_sources == ["listenbrainz"]),
                "crash rollback must leave original reviewed bundle untouched"
            );
            Ok::<_, ManagementError>(())
        })
        .unwrap();

        // Claim the job as worker "w1".
        let claimed = db
            .write_blocking(Lane::Background, "test.claim_fill_in", |tx| {
                Ok::<_, DbError>(jobs::claim(
                    tx,
                    OperationKind::LibraryManagement,
                    "w1",
                    103.0,
                )?)
            })
            .unwrap()
            .expect("claimed job");
        assert_eq!(claimed.id, "job-fill-505");

        // B. Wrong worker loses lease without mutating staged rows or cursor.
        let lost = store_fill_in_chunked(
            &db,
            "boot-live",
            &active_staged,
            "job-fill-505",
            0,
            "stale-worker",
            &reviewed,
            &mut filled,
            true,
            103.0,
        )
        .expect("lease check");
        assert!(!lost);

        // C. In-process leftover fill_in: cursor is rolled back even when
        // triggered while processing a different bundle ordinal.
        let live_cursor = store::fill_in_staging_cursor("boot-live", 0, count as i64);
        db.write_blocking(Lane::Background, "test.seed_leftover_fill_in", |tx| {
            let snap = store::snapshot(tx, "job-fill-505")?.expect("snap");
            let mut extra = item(count as i64, &[]);
            extra.ordinal = count as i64;
            store::set_staging_cursor(tx, "job-fill-505", Some(&live_cursor))?;
            store::insert_items(tx, "job-fill-505", &snap, &[extra], 103.0)?;
            Ok::<_, ManagementError>(())
        })
        .unwrap();
        assert!(
            settle_leftover_fill_in(&db, &active_staged, "job-fill-505", 7, "w1", 103.0)
                .expect("settle leftover for mismatched bundle ordinal")
                .is_none()
        );
        db.read_blocking("test.verify_leftover_cleared", |conn| {
            let snap = store::snapshot(conn, "job-fill-505")?.expect("snap");
            assert!(snap.staging_cursor.is_none());
            assert_eq!(store::bundle_items(conn, "job-fill-505", 0)?.len(), count);
            Ok::<_, ManagementError>(())
        })
        .unwrap();

        // C2. finish_fill_in_swap terminates with Ok(false) when the cursor
        // changed externally and deletes 0 rows while old rows remain.
        let stale_swap_cursor = store::fill_in_swap_cursor("boot-live", 0, count as i64);
        let completed = finish_fill_in_swap(
            &db,
            "job-fill-505",
            0,
            count as i64,
            "w1",
            &stale_swap_cursor,
            103.0,
        )
        .expect("finish_fill_in_swap terminates on mismatched cursor");
        assert!(!completed);

        // D. Completed multi-chunk fill-in swaps atomically and clears
        // deferred_bundle_count once.
        let stored = store_fill_in_chunked(
            &db,
            "boot-live",
            &active_staged,
            "job-fill-505",
            0,
            "w1",
            &reviewed,
            &mut filled,
            true,
            104.0,
        )
        .expect("store_fill_in_chunked succeeds");
        assert!(stored);
        db.read_blocking("test.verify_filled", |conn| {
            let snap = store::snapshot(conn, "job-fill-505")?.expect("snap");
            assert!(snap.staging_cursor.is_none());
            assert_eq!(snap.summary().deferred_bundle_count, 0);
            let items = store::bundle_items(conn, "job-fill-505", 0)?;
            assert_eq!(items.len(), count);
            assert!(
                items
                    .iter()
                    .all(|it| it.ordinal >= count as i64 && it.diff.deferred_sources.is_empty()),
                "completed fill-in must atomically replace all old reviewed rows"
            );
            Ok::<_, ManagementError>(())
        })
        .unwrap();
    }
}
