//! Durable management jobs over the tables v2 left in the baseline.
//!
//! A job is a `library_operation_jobs` row of kind `library_management`
//! plus a `library_management_job_snapshots` row with what it pinned.
//! Planned files live in `library_management_plan_items`; applying adds
//! one `library_operation_work` row per album (`ordinal` is the album's
//! bundle ordinal). The job and work rows are written through
//! [`crate::jobs`]; this module holds the snapshot and plan SQL. Migrated v2
//! history reads through the same queries. Plain SQL on a caller's
//! connection; the service owns the transactions.

mod execution;
pub(crate) mod sql;
mod staging;
mod state;
#[cfg(test)]
mod tests;

pub use execution::{
    AlbumDisplayMeta, PreflightAlbumCandidate, UndoCounts, activation_preflight_albums,
    album_by_id_if_live, album_display_meta, album_state, applied_bundles, apply_key,
    baseline_available, begin_apply, bundle_ordinals, complete_without_work, discard, fail_job,
    finish_apply, finish_work, history, live_undos, pick_sample_matched_album, record_apply_key,
    record_refresh_job, refresh_jobs, results, set_mode, stale_inputs, undo_counts,
    undone_ordinals, writable_bundles,
};
pub use staging::{
    ActiveStaged, ActiveStagedGuard, HiddenItemSlice, PLAN_ITEM_CHUNK_SIZE, ReadyJobCommit,
    ReadyJobStore, StagingCursor, cleanup_staged_job, commit_ready_job, delete_bundle_items,
    delete_bundle_items_before_chunk, delete_bundle_items_from_chunk, delete_job_items_chunk,
    fill_in_staging_cursor, fill_in_swap_cursor, has_bundle_items_before, has_replan_hold,
    is_unpublished_staged, parse_staging_cursor, recover_staged_jobs, replan_staging_cursor,
    replan_swap_cursor, set_staging_cursor, staged_cursor, swap_staging_cursor,
};
use staging::{hidden_item_slice, hidden_params};
pub(super) use state::edit_override_revisions_for_ordinals;
pub use state::{
    FolderArtwork, ManagedMark, OverridesBatch, TrackState, advance_folder_artwork_hash,
    album_folder_artwork, album_folder_artwork_file, bump_plan_changed, edit_override_revisions,
    load_overrides_for_album, load_overrides_for_albums, lookup_track_at_path, mark_managed,
    mark_restored, mark_undone, revert_tag_edit, save_tag_edit, track_state,
    unchanged_clean_albums,
};

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::models::{
    AlbumBucket, AlbumFilter, AlbumPage, AlbumRiskTier, DesiredDocument, Eligibility, ItemDiff,
    ItemFacts, ItemFilter, ItemPage, ItemScope, JobIntent, JobMode, Origin, PlannedAlbum,
    PlannedItem, Revisions, Summary, album_will_fetch_on_apply, classify_album_bucket,
    classify_album_risk,
};
use super::reasons::ItemReason;
use super::sql as mgmt_sql;
use crate::clock::at_secs;
use crate::jobs::{self, ManagementPhase, NewJob as NewJobRow, OperationJob, OperationKind};
use crate::publish::snapshots::sha256_hex;
use mgmt_sql::{ItemRow, PreviewBundleItemRow, SnapshotRow};

pub const KIND: &str = OperationKind::LibraryManagement.as_str();

/// A job's snapshot row with its operation.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub job: OperationJob,
    pub mode: String,
    pub origin: String,
    pub phase: ManagementPhase,
    pub selection_json: String,
    pub profile_revision: String,
    pub settings_revision: String,
    pub naming_revision: String,
    pub policy_revision: String,
    pub catalog_revision: i64,
    pub profile_snapshot_json: String,
    pub preview_created_at: Option<f64>,
    pub preview_expires_at: Option<f64>,
    pub target_root_id: Option<String>,
    pub linked_job_id: Option<String>,
    pub intent_json: String,
    pub summary_json: String,
    pub idempotency_key: Option<String>,
    pub lease_expires_at: Option<f64>,
    pub heartbeat_at: Option<f64>,
    /// For an activation dry run: the settings it was made for.
    pub proposed_settings_revision: Option<String>,
    /// Active boot-scoped staging cursor, if a multi-chunk operation holds it.
    pub staging_cursor: Option<String>,
}

impl Snapshot {
    pub fn summary(&self) -> Summary {
        serde_json::from_str(&self.summary_json).unwrap_or_default()
    }

    /// What the job carries besides its selection; v2 rows read as empty.
    pub fn intent(&self) -> JobIntent {
        serde_json::from_str(&self.intent_json).unwrap_or_default()
    }

    pub fn job_mode(&self) -> Option<JobMode> {
        JobMode::parse(&self.mode)
    }

    /// The pinned profile's id and name, from v3 or v2 snapshots alike.
    pub fn profile_label(&self) -> (String, String) {
        let value: serde_json::Value =
            serde_json::from_str(&self.profile_snapshot_json).unwrap_or_default();
        let text = |pointer: &str| {
            value
                .pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        if value
            .get("root_profiles")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|map| map.len() > 1)
        {
            return (String::new(), "Folder defaults".to_owned());
        }
        (text("/profile/id"), text("/profile/name"))
    }
}

fn map_snapshot(conn: &Connection, row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Snapshot>> {
    let row = SnapshotRow::read(row)?;
    let Some(job) = jobs::job(conn, &row.id)? else {
        return Ok(None);
    };
    Ok(Some(Snapshot {
        job,
        mode: row.mode,
        origin: row.origin,
        phase: row.phase,
        selection_json: row.selection_json,
        profile_revision: row.profile_revision,
        settings_revision: row.settings_revision,
        naming_revision: row.naming_revision,
        policy_revision: row.policy_revision,
        catalog_revision: row.catalog_revision,
        profile_snapshot_json: row.profile_snapshot_json,
        preview_created_at: row.preview_created_at.map(at_secs),
        preview_expires_at: row.preview_expires_at.map(at_secs),
        target_root_id: row.target_root_id,
        linked_job_id: row.linked_operation_job_id,
        intent_json: row.intent_json,
        summary_json: row.summary_json,
        idempotency_key: row.idempotency_key,
        lease_expires_at: row.lease_expires_at.map(at_secs),
        heartbeat_at: row.heartbeat_at.map(at_secs),
        proposed_settings_revision: row.proposed_settings_revision,
        staging_cursor: row.staging_cursor,
    }))
}

/// One management job, or `None` when the id names no management job.
pub fn snapshot(conn: &Connection, job_id: &str) -> rusqlite::Result<Option<Snapshot>> {
    let mut statement = conn.prepare_cached(crate::management::sql::SNAPSHOT.text())?;
    let mut rows = statement.query(params![job_id, KIND])?;
    match rows.next()? {
        Some(row) => map_snapshot(conn, row),
        None => Ok(None),
    }
}

/// The job an idempotency key already made, if any.
pub fn job_for_key(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    Ok(jobs::job_by_key(conn, key)?.map(|job| job.id))
}

/// A job to create.
pub struct NewJob<'a> {
    pub id: &'a str,
    pub requested_by: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub mode: &'a str,
    pub selection_json: &'a str,
    pub profile_snapshot_json: &'a str,
    pub revisions: &'a Revisions,
    pub catalog_revision: i64,
    pub now: f64,
    pub expires_at: f64,
    pub target_root_id: Option<&'a str>,
    pub linked_job_id: Option<&'a str>,
    pub summary: &'a Summary,
    pub origin: Origin,
    pub intent: &'a JobIntent,
    pub proposed_settings_revision: Option<&'a str>,
}

/// Create a queued job in its planning phase.
pub fn insert_job(
    tx: &Transaction<'_>,
    job: &NewJob<'_>,
) -> Result<(), super::models::ManagementError> {
    jobs::insert(
        tx,
        &NewJobRow {
            id: job.id,
            kind: OperationKind::LibraryManagement,
            requested_by: job.requested_by,
            idempotency_key: job.idempotency_key,
            catalog_revision: Some(job.catalog_revision),
            expected_work_count: 0,
            now: job.now,
        },
    )?;
    insert_snapshot_row(tx, job, ManagementPhase::Planning, None)
}

/// Create a ready job and its plan items. Uses one foreground transaction when
/// `items.len() <= PLAN_ITEM_CHUNK_SIZE`; see [`staging::commit_ready_job`].
pub fn insert_ready_job(
    tx: &Transaction<'_>,
    job: &NewJob<'_>,
    items: &[PlannedItem],
) -> Result<OperationJob, super::models::ManagementError> {
    jobs::insert_ready(
        tx,
        &NewJobRow {
            id: job.id,
            kind: OperationKind::LibraryManagement,
            requested_by: job.requested_by,
            idempotency_key: job.idempotency_key,
            catalog_revision: Some(job.catalog_revision),
            expected_work_count: 0,
            now: job.now,
        },
    )?;
    insert_snapshot_row(tx, job, ManagementPhase::Ready, None)?;
    let snap = snapshot(tx, job.id)?.ok_or_else(|| {
        super::models::ManagementError::Store("inserted ready management job missing".to_owned())
    })?;
    if !items.is_empty() {
        insert_items(tx, job.id, &snap, items, job.now)?;
    }
    Ok(snap.job)
}

/// Create a completed job snapshot (used when a single-pass auto-managed import
/// writes files directly under the folder's pinned profile).
pub fn insert_completed_job(
    tx: &Transaction<'_>,
    job: &NewJob<'_>,
    terminal_code: &str,
    work_count: i64,
) -> Result<(), super::models::ManagementError> {
    jobs::insert_completed(
        tx,
        &NewJobRow {
            id: job.id,
            kind: OperationKind::LibraryManagement,
            requested_by: job.requested_by,
            idempotency_key: job.idempotency_key,
            catalog_revision: Some(job.catalog_revision),
            expected_work_count: work_count,
            now: job.now,
        },
        terminal_code,
    )?;
    insert_snapshot_row(tx, job, ManagementPhase::Complete, None)
}

fn insert_snapshot_row(
    tx: &Transaction<'_>,
    job: &NewJob<'_>,
    phase: ManagementPhase,
    staging_cursor: Option<&str>,
) -> Result<(), super::models::ManagementError> {
    tx.execute(
        sql::INSERT_JOB.text(),
        params![
            job.id,
            job.mode,
            job.selection_json,
            job.revisions.profile,
            job.revisions.settings,
            job.revisions.naming,
            job.revisions.policy,
            job.catalog_revision,
            job.profile_snapshot_json,
            crate::clock::ms(job.now),
            crate::clock::ms(job.expires_at),
            job.target_root_id,
            job.linked_job_id,
            serde_json::to_string(&JobIntent {
                overrides_revision: job.revisions.overrides.clone(),
                ..job.intent.clone()
            })?,
            serde_json::to_string(job.summary)?,
            job.origin.as_str(),
            job.proposed_settings_revision,
            phase,
            staging_cursor,
        ],
    )?;
    Ok(())
}

/// A job's phase, or `None` when the id names no management job.
pub fn phase(conn: &Connection, job_id: &str) -> rusqlite::Result<Option<ManagementPhase>> {
    conn.query_row(
        crate::management::sql::PHASE.text(),
        params![job_id],
        |row| row.get(0),
    )
    .optional()
}

/// Move a job to `phase`.
fn set_phase(
    tx: &Transaction<'_>,
    job_id: &str,
    phase: ManagementPhase,
    now: f64,
) -> rusqlite::Result<()> {
    tx.execute(
        crate::management::sql::SET_PHASE.text(),
        params![job_id, phase, crate::clock::ms(now)],
    )?;
    Ok(())
}

/// Drop planned files before (re)planning.
pub fn clear_items(conn: &Connection, job_id: &str) -> rusqlite::Result<()> {
    conn.execute(crate::management::sql::CLEAR_ITEMS.text(), params![job_id])?;
    Ok(())
}

/// The previews never applied that are done with at `now_ms` and still
/// hold plan items or generated files.
pub fn dead_previews(conn: &Connection, now_ms: i64) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare_cached(crate::management::sql::DEAD_PREVIEWS.text())?;
    let rows = statement.query_map(params![now_ms], |row| row.get(0))?;
    rows.collect()
}

/// What one chunk of a dead preview's cleanup removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cleared {
    pub items: usize,
    pub refs: usize,
}

/// Remove up to `limit` plan items of preview `job_id`, and once fewer
/// are left its hold on its generated files, while it is still done with
/// at `now_ms`. Its revisions move when anything went.
pub fn clear_dead_chunk(
    tx: &Transaction<'_>,
    job_id: &str,
    now_ms: i64,
    limit: usize,
) -> rusqlite::Result<Cleared> {
    let items = tx
        .prepare_cached(crate::management::sql::CLEAR_DEAD_ITEMS.text())?
        .execute(params![
            job_id,
            now_ms,
            i64::try_from(limit).unwrap_or(i64::MAX)
        ])?;
    let refs = if items < limit {
        tx.prepare_cached(crate::management::sql::DROP_DEAD_PREVIEW_REFS.text())?
            .execute(params![job_id, now_ms])?
    } else {
        0
    };
    if items + refs > 0 {
        tx.prepare_cached(crate::jobs::sql::PLAN_CHANGED.text())?
            .execute(params![job_id])?;
        crate::jobs::bump_operation_stream(tx)?;
    }
    Ok(Cleared { items, refs })
}

/// Store one album's planned files.
pub fn insert_items(
    tx: &Transaction<'_>,
    job_id: &str,
    snapshot: &Snapshot,
    items: &[PlannedItem],
    now: f64,
) -> Result<(), super::models::ManagementError> {
    write_items(
        tx,
        crate::management::sql::INSERT_ITEMS.text(),
        job_id,
        snapshot,
        items,
        now,
    )
}

fn write_items(
    tx: &Transaction<'_>,
    sql_text: &str,
    job_id: &str,
    snapshot: &Snapshot,
    items: &[PlannedItem],
    now: f64,
) -> Result<(), super::models::ManagementError> {
    let mut statement = tx.prepare_cached(sql_text)?;
    for item in items {
        let plan = item.desired.plan.as_ref();
        let positive = |value: u64| i64::try_from(value).ok().filter(|value| *value >= 1);
        let desired = serde_json::to_string(&item.desired)?;
        statement.execute(params![
            job_id,
            item.ordinal,
            item.bundle_ordinal,
            item.album_id,
            item.track_id,
            (item.album_revision >= 1).then_some(item.album_revision),
            plan.and_then(|plan| positive(plan.identity.mapping_revision)),
            plan.and_then(|plan| positive(plan.identity.album_identity_revision)),
            plan.map(|plan| plan.override_revision.to_string()),
            snapshot.catalog_revision,
            snapshot.policy_revision,
            snapshot.profile_revision,
            item.source_root,
            item.source_rel,
            plan.map(|plan| plan.fingerprint.size.to_string())
                .unwrap_or_default(),
            item.fingerprint,
            format!("{}/{}", item.source_root, item.source_rel),
            item.dest_root,
            item.dest_rel,
            desired,
            sha256_hex(desired.as_bytes()),
            serde_json::to_string(&item.diff)?,
            serde_json::to_string(&item.facts)?,
            item.eligibility.as_str(),
            item.reason().map(|reason| reason.code.clone()),
            i64::try_from(item.estimated_bytes).unwrap_or(i64::MAX),
            crate::clock::ms(now),
        ])?;
    }
    Ok(())
}

/// Planning is done: the preview waits for apply.
pub fn finish_planning(
    tx: &Transaction<'_>,
    job_id: &str,
    worker: &str,
    summary: &Summary,
    now: f64,
) -> Result<bool, super::models::ManagementError> {
    if !jobs::park_ready(tx, job_id, worker, now)? {
        return Ok(false);
    }
    tx.execute(
        crate::management::sql::FINISH_PLANNING.text(),
        params![
            job_id,
            serde_json::to_string(summary)?,
            crate::clock::ms(now),
            ManagementPhase::Ready
        ],
    )?;
    Ok(true)
}

fn map_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<PlannedItem> {
    let row = ItemRow::read(row)?;
    let desired: DesiredDocument =
        serde_json::from_str(&row.desired_document_json).unwrap_or_default();
    let diff: ItemDiff = serde_json::from_str(&row.diff_json).unwrap_or_default();
    let mut facts: ItemFacts = serde_json::from_str(&row.capability_json).unwrap_or_default();
    if facts.reason.is_none()
        && let Some(code) = row.reason_code
    {
        // v2 rows carry only the code; the pages label it.
        facts.reason = Some(ItemReason {
            message: String::new(),
            action: String::new(),
            code,
        });
    }
    Ok(PlannedItem {
        ordinal: row.ordinal,
        bundle_ordinal: row.bundle_ordinal,
        album_id: row.local_album_id.unwrap_or_default(),
        artist_id: row.local_artist_id,
        album_revision: row.expected_album_revision.unwrap_or(0),
        track_id: row.local_track_id,
        source_root: row.expected_root_id,
        source_rel: row.expected_relative_path,
        dest_root: row.destination_root_id,
        dest_rel: row.destination_relative_path,
        eligibility: row.eligibility,
        estimated_bytes: u64::try_from(row.estimated_temporary_bytes).unwrap_or(0),
        fingerprint: row.expected_file_fingerprint,
        desired,
        diff,
        facts,
    })
}

/// One page of planned files, cutting `limit + 1` fetched rows.
fn page_of(mut items: Vec<PlannedItem>, limit: i64) -> ItemPage {
    let has_more = items.len() as i64 > limit;
    items.truncate(usize::try_from(limit).unwrap_or(0));
    ItemPage {
        next_after_ordinal: if has_more {
            items.last().map(|item| item.ordinal)
        } else {
            None
        },
        has_more,
        items,
    }
}

/// One page of planned files after `after_ordinal`.
pub fn items_page(
    conn: &Connection,
    job_id: &str,
    after_ordinal: i64,
    limit: i64,
    filter: &ItemFilter,
) -> rusqlite::Result<ItemPage> {
    let change = filter.change_kind.as_deref();
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut statement = conn.prepare_cached(mgmt_sql::ITEMS_PAGE.text())?;
    let rows = statement.query_map(
        params![
            job_id,
            after_ordinal,
            filter.eligibility.map(Eligibility::as_str),
            filter.reason_code,
            filter.root_id,
            filter.album_id,
            filter.audio_format,
            change,
            limit + 1,
            filter.scope.map(ItemScope::as_str),
            filter.artist_id,
            hb,
            hf,
            ho,
        ],
        map_item,
    )?;
    let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(page_of(items, limit))
}

/// Every planned file of one album bundle.
pub fn bundle_items(
    conn: &Connection,
    job_id: &str,
    bundle_ordinal: i64,
) -> rusqlite::Result<Vec<PlannedItem>> {
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut statement = conn.prepare_cached(mgmt_sql::BUNDLE_ITEMS.text())?;
    let rows = statement.query_map(params![job_id, bundle_ordinal, hb, hf, ho], map_item)?;
    rows.collect()
}

/// Planned files for a batch of bundle ordinals in `job_id`, grouped by
/// `bundle_ordinal` in ascending `ordinal` order.
pub fn bundle_items_for_ordinals(
    conn: &Connection,
    job_id: &str,
    ordinals: &[i64],
) -> rusqlite::Result<HashMap<i64, Vec<PlannedItem>>> {
    const CHUNK: usize = 500;
    let mut out: HashMap<i64, Vec<PlannedItem>> = HashMap::new();
    if ordinals.is_empty() {
        return Ok(out);
    }
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut statement = conn.prepare_cached(mgmt_sql::BUNDLE_ITEMS_FOR_ORDINALS.text())?;
    for chunk in ordinals.chunks(CHUNK) {
        let ordinals_json = serde_json::to_string(chunk)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        for row in statement.query_map(params![job_id, ordinals_json, hb, hf, ho], map_item)? {
            let item = row?;
            out.entry(item.bundle_ordinal).or_default().push(item);
        }
    }
    Ok(out)
}

/// Unfiltered album-bundle counts per review bucket for a preview job.
#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewBucketCounts {
    pub ready: i64,
    pub needs_call: i64,
    pub organized: i64,
    pub deferred: i64,
    pub stale: i64,
    pub deferred_no_change: i64,
}

/// Count album bundles in each review bucket for `job_id` without view filters.
pub fn preview_album_bucket_counts(
    conn: &Connection,
    job_id: &str,
) -> rusqlite::Result<PreviewBucketCounts> {
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    conn.query_row(
        mgmt_sql::PREVIEW_ALBUM_BUCKET_COUNTS.text(),
        params![job_id, hb, hf, ho],
        |row| {
            Ok(PreviewBucketCounts {
                ready: row.get(0)?,
                needs_call: row.get(1)?,
                organized: row.get(2)?,
                deferred: row.get(3)?,
                stale: row.get(4)?,
                deferred_no_change: row.get(5)?,
            })
        },
    )
}

/// One page of album-grouped bundles after `after_bundle_ordinal`.
/// Never splits an album across pages and runs in a single connection snapshot.
pub fn albums_page(
    conn: &Connection,
    job_id: &str,
    after_bundle_ordinal: i64,
    limit: i64,
    filter: &AlbumFilter,
) -> rusqlite::Result<AlbumPage> {
    let search = filter
        .search
        .as_deref()
        .map(droppedneedle_kernel::db::fold_text)
        .filter(|text| !text.is_empty())
        .map(|folded| {
            let escaped = folded
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{escaped}%")
        });
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut bundles_stmt = conn.prepare_cached(mgmt_sql::PREVIEW_ALBUM_BUNDLES.text())?;
    let mut ordinals = bundles_stmt
        .query_map(
            params![
                job_id,
                after_bundle_ordinal,
                filter.bucket.map(AlbumBucket::as_str),
                filter.risk.map(AlbumRiskTier::as_str),
                filter.root_id,
                filter.change_kind,
                search,
                limit + 1,
                hb,
                hf,
                ho,
            ],
            |row| row.get::<_, i64>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = ordinals.len() as i64 > limit;
    ordinals.truncate(usize::try_from(limit).unwrap_or(0));
    if ordinals.is_empty() {
        return Ok(AlbumPage {
            albums: Vec::new(),
            next_after_bundle_ordinal: None,
            has_more: false,
        });
    }
    let next_after_bundle_ordinal = if has_more {
        ordinals.last().copied()
    } else {
        None
    };
    let ordinals_json = serde_json::to_string(&ordinals).unwrap_or_else(|_| "[]".to_owned());
    let mut items_stmt = conn.prepare_cached(mgmt_sql::PREVIEW_BUNDLES_ITEMS.text())?;
    let rows = items_stmt
        .query_map(
            params![job_id, ordinals_json, hb, hf, ho],
            PreviewBundleItemRow::read,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    struct GroupedBundle {
        bundle_ordinal: i64,
        local_album_id: Option<String>,
        title: Option<String>,
        album_artist_name: Option<String>,
        year: Option<i64>,
        has_cover: bool,
        items: Vec<PlannedItem>,
    }
    let mut grouped: Vec<GroupedBundle> = Vec::new();
    for row in rows {
        let desired: DesiredDocument =
            serde_json::from_str(&row.desired_document_json).unwrap_or_default();
        let diff: ItemDiff = serde_json::from_str(&row.diff_json).unwrap_or_default();
        let mut facts: ItemFacts = serde_json::from_str(&row.capability_json).unwrap_or_default();
        if facts.reason.is_none()
            && let Some(code) = row.reason_code
        {
            facts.reason = Some(ItemReason {
                message: String::new(),
                action: String::new(),
                code,
            });
        }
        let bundle_ordinal = row.bundle_ordinal;
        let album_id_opt = row.local_album_id.clone().filter(|id| !id.is_empty());
        let item = PlannedItem {
            ordinal: row.ordinal,
            bundle_ordinal,
            album_id: row.local_album_id.unwrap_or_default(),
            artist_id: row.local_artist_id,
            album_revision: row.expected_album_revision.unwrap_or(0),
            track_id: row.local_track_id,
            source_root: row.expected_root_id,
            source_rel: row.expected_relative_path,
            dest_root: row.destination_root_id,
            dest_rel: row.destination_relative_path,
            eligibility: row.eligibility,
            estimated_bytes: u64::try_from(row.estimated_temporary_bytes).unwrap_or(0),
            fingerprint: row.expected_file_fingerprint,
            desired,
            diff,
            facts,
        };
        match grouped.last_mut() {
            Some(group) if group.bundle_ordinal == bundle_ordinal => group.items.push(item),
            _ => grouped.push(GroupedBundle {
                bundle_ordinal,
                local_album_id: album_id_opt,
                title: row.album_title,
                album_artist_name: row.album_artist_name,
                year: row.album_year,
                has_cover: row.has_cover,
                items: vec![item],
            }),
        }
    }

    let albums = grouped
        .into_iter()
        .map(|group| {
            let fallback_title = group
                .items
                .first()
                .and_then(|item| item.facts.catalog_album_title.clone())
                .unwrap_or_default();
            let fallback_artist = group
                .items
                .first()
                .and_then(|item| item.facts.catalog_artist_name.clone());
            let bucket = classify_album_bucket(&group.items);
            let risk = classify_album_risk(&group.items);
            let will_fetch_on_apply = album_will_fetch_on_apply(&group.items);
            PlannedAlbum {
                bundle_ordinal: group.bundle_ordinal,
                local_album_id: group.local_album_id,
                title: group.title.unwrap_or(fallback_title),
                album_artist_name: group.album_artist_name.or(fallback_artist),
                year: group.year,
                has_cover: group.has_cover,
                bucket,
                risk,
                will_fetch_on_apply,
                items: group.items,
            }
        })
        .collect();

    Ok(AlbumPage {
        albums,
        next_after_bundle_ordinal,
        has_more,
    })
}

/// Persist updated `intent_json` on a management job snapshot.
pub fn set_intent(
    tx: &Transaction<'_>,
    job_id: &str,
    intent: &JobIntent,
    now: f64,
) -> Result<(), super::models::ManagementError> {
    tx.execute(
        mgmt_sql::SET_INTENT.text(),
        params![
            job_id,
            serde_json::to_string(intent)?,
            crate::clock::ms(now)
        ],
    )?;
    Ok(())
}

/// Distinct roots holding indexed tracks for the given album ids.
pub fn distinct_roots_of_albums(
    conn: &Connection,
    album_ids: &[String],
) -> rusqlite::Result<Vec<String>> {
    if album_ids.is_empty() {
        return Ok(Vec::new());
    }
    let json_ids = serde_json::to_string(album_ids).unwrap_or_else(|_| "[]".to_owned());
    let mut stmt = conn.prepare_cached(mgmt_sql::DISTINCT_ROOTS_OF_ALBUMS.text())?;
    let rows = stmt.query_map(params![json_ids], |row| row.get(0))?;
    rows.collect()
}

/// Distinct live album ids whose apply work row in `job_id` failed.
pub fn failed_live_albums(conn: &Connection, job_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(mgmt_sql::FAILED_LIVE_ALBUMS.text())?;
    let rows = stmt.query_map(params![job_id], |row| row.get(0))?;
    rows.collect()
}

/// Distinct live album ids with at least one blocked or stale plan item in `job_id`.
pub fn blocked_live_albums(conn: &Connection, job_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(mgmt_sql::BLOCKED_LIVE_ALBUMS.text())?;
    let rows = stmt.query_map(params![job_id], |row| row.get(0))?;
    rows.collect()
}

/// Clean confirmed Direct Organize candidates among `album_ids`, mapping
/// each surviving `album_id` to whether it has a `SOURCES_DEFERRED` retry row.
pub fn albums_clean_confirmed(
    conn: &Connection,
    album_ids: &[String],
) -> rusqlite::Result<HashMap<String, bool>> {
    const CHUNK: usize = 500;
    let mut out = HashMap::new();
    if album_ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(mgmt_sql::ALBUM_CLEAN_CONFIRMED_BATCH.text())?;
    for chunk in album_ids.chunks(CHUNK) {
        let ids_json = serde_json::to_string(chunk)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        for row in stmt.query_map(params![ids_json], mgmt_sql::CleanConfirmedRow::read)? {
            let row = row?;
            out.insert(row.album_id, row.has_deferred_retry);
        }
    }
    Ok(out)
}

/// Find the bundle ordinal of `album_id` inside preview `job_id`.
pub fn find_album_bundle(
    conn: &Connection,
    job_id: &str,
    album_id: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached(mgmt_sql::FIND_ALBUM_BUNDLE.text())?
        .query_row(params![job_id, album_id], |row| row.get(0))
}

/// All plan items belonging to other writable bundles in `job_id`, grouped by
/// `bundle_ordinal`.
pub fn other_writable_bundle_items(
    conn: &Connection,
    job_id: &str,
    exclude_bundle_ordinal: i64,
) -> rusqlite::Result<Vec<Vec<PlannedItem>>> {
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut stmt = conn.prepare_cached(mgmt_sql::OTHER_WRITABLE_BUNDLE_ITEMS.text())?;
    let items = stmt
        .query_map(
            params![job_id, exclude_bundle_ordinal, hb, hf, ho],
            map_item,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut groups: Vec<Vec<PlannedItem>> = Vec::new();
    for item in items {
        match groups.last_mut() {
            Some(group)
                if group
                    .first()
                    .is_some_and(|f| f.bundle_ordinal == item.bundle_ordinal) =>
            {
                group.push(item);
            }
            _ => groups.push(vec![item]),
        }
    }
    Ok(groups)
}

/// Hand `each` the items of every bundle `job_id` applies, one bundle at
/// a time, so a large job is never held in memory at once.
pub fn each_applied_bundle(
    conn: &Connection,
    job_id: &str,
    mut each: impl FnMut(&[PlannedItem]),
) -> rusqlite::Result<()> {
    let (hb, hf, ho) = hidden_params(hidden_item_slice(conn, job_id)?);
    let mut stmt = conn.prepare_cached(mgmt_sql::APPLIED_BUNDLE_ITEMS.text())?;
    let mut bundle: Vec<PlannedItem> = Vec::new();
    for item in stmt.query_map(params![job_id, hb, hf, ho], map_item)? {
        let item = item?;
        if bundle
            .first()
            .is_some_and(|first| first.bundle_ordinal != item.bundle_ordinal)
        {
            each(&bundle);
            bundle.clear();
        }
        bundle.push(item);
    }
    if !bundle.is_empty() {
        each(&bundle);
    }
    Ok(())
}

/// Highest plan item ordinal currently present in `job_id` (or -1 if none).
pub fn max_plan_ordinal(conn: &Connection, job_id: &str) -> rusqlite::Result<i64> {
    conn.prepare_cached(mgmt_sql::MAX_PLAN_ORDINAL.text())?
        .query_row(params![job_id], |row| row.get(0))
}

/// Update `summary_json` and bump snapshot `row_revision`.
pub fn update_snapshot_summary(
    tx: &Transaction<'_>,
    job_id: &str,
    summary: &Summary,
    now: f64,
) -> Result<(), super::models::ManagementError> {
    tx.prepare_cached(mgmt_sql::UPDATE_SNAPSHOT_SUMMARY.text())?
        .execute(params![
            job_id,
            serde_json::to_string(summary)?,
            crate::clock::ms(now)
        ])?;
    Ok(())
}
