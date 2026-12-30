//! Apply execution, work-row transitions, preflight album discovery, results
//! paging, undo availability counts, and management history queries.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::{KIND, items_page, map_item, map_snapshot, page_of, set_phase};
use crate::jobs::{self, ManagementPhase, NewWork, OperationState, WorkState};
use crate::management::after_apply::RefreshTarget;
use crate::management::models::{
    HistoryFilter, HistoryItem, ItemFilter, ItemScope, ResultItem, ResultPage, ResultState,
};
use crate::management::reasons::{self, ItemReason};
use crate::management::sql::{
    self, ActivationPreflightAlbumRow, AlbumDisplayMetaRow, AlbumScopeRow, AppliedBundle,
    BundleJournalState, LiveUndo, RefreshJobs, UndoCountsRow, WorkOutcome, WritableBundle,
};
use crate::publish::snapshots::sha256_hex;
use droppedneedle_kernel::page::TimeKey;

/// Display metadata for a single local album.
#[derive(Debug, Clone)]
pub struct AlbumDisplayMeta {
    pub title: String,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub has_cover: bool,
}

/// Album display metadata for a single album.
pub fn album_display_meta(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<AlbumDisplayMeta>> {
    conn.prepare_cached(sql::ALBUM_DISPLAY_META.text())?
        .query_row(params![album_id], AlbumDisplayMetaRow::read)
        .optional()
        .map(|opt| {
            opt.map(|r| AlbumDisplayMeta {
                title: r.title,
                album_artist_name: r.album_artist_name,
                year: r.year,
                has_cover: r.has_cover,
            })
        })
}

/// Pick one live matched album for stateless draft preview, optionally limited to `root_id`.
pub fn pick_sample_matched_album(
    conn: &Connection,
    root_id: Option<&str>,
) -> rusqlite::Result<Option<(String, i64)>> {
    conn.prepare_cached(sql::PICK_SAMPLE_MATCHED_ALBUM.text())?
        .query_row(params![root_id], AlbumScopeRow::read)
        .optional()
        .map(|opt| opt.map(|r| (r.id, r.row_revision)))
}

/// Look up one live album by id.
pub fn album_by_id_if_live(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<(String, i64)>> {
    conn.prepare_cached(sql::ALBUM_BY_ID_IF_LIVE.text())?
        .query_row(params![album_id], AlbumScopeRow::read)
        .optional()
        .map(|opt| opt.map(|r| (r.id, r.row_revision)))
}

/// Candidate album metadata for stateless activation preflight sampling.
#[derive(Debug, Clone)]
pub struct PreflightAlbumCandidate {
    pub id: String,
    pub row_revision: i64,
    pub title: String,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub is_compilation: bool,
    pub has_cover: bool,
    pub max_disc: i64,
    pub track_count: i64,
    pub is_matched: bool,
    pub is_flagged: bool,
    pub is_unconfirmed: bool,
    pub is_custom: bool,
    pub is_excluded: bool,
    pub is_taken_over: bool,
    pub has_queue_error: bool,
    pub is_organized: bool,
}

/// All live albums in `root_id` with lightweight stratification signals for
/// stateless activation preflight (strictly read-only).
pub fn activation_preflight_albums(
    conn: &Connection,
    root_id: &str,
    profile_id: &str,
    profile_revisions_json: &str,
    naming_revision: &str,
    tagging_scripts_key: &str,
) -> rusqlite::Result<Vec<PreflightAlbumCandidate>> {
    let mut stmt = conn.prepare_cached(sql::ACTIVATION_PREFLIGHT_ALBUMS.text())?;
    let rows = stmt.query_map(
        params![
            root_id,
            profile_id,
            profile_revisions_json,
            naming_revision,
            tagging_scripts_key
        ],
        ActivationPreflightAlbumRow::read,
    )?;
    rows.map(|row| {
        row.map(|r| PreflightAlbumCandidate {
            id: r.id,
            row_revision: r.row_revision,
            title: r.title,
            album_artist_name: r.album_artist_name,
            year: r.year,
            is_compilation: r.is_compilation,
            has_cover: r.has_cover,
            max_disc: r.max_disc,
            track_count: r.track_count,
            is_matched: r.is_matched,
            is_flagged: r.is_flagged,
            is_unconfirmed: r.is_unconfirmed,
            is_custom: r.is_custom,
            is_excluded: r.is_excluded,
            is_taken_over: r.is_taken_over,
            has_queue_error: r.has_queue_error,
            is_organized: r.is_organized,
        })
    })
    .collect()
}

/// Album bundles of a ready job that have something to write: ordinal,
/// album id and album revision.
pub fn writable_bundles(
    conn: &Connection,
    job_id: &str,
) -> rusqlite::Result<Vec<(i64, String, i64)>> {
    let mut statement = conn.prepare_cached(crate::management::sql::WRITABLE_BUNDLES.text())?;
    let rows = statement.query_map(params![job_id], WritableBundle::read)?;
    rows.map(|row| row.map(|row| (row.bundle_ordinal, row.local_album_id, row.album_revision)))
        .collect()
}

/// Turn a ready preview into queued apply work, one row per album.
pub fn begin_apply(
    tx: &Transaction<'_>,
    job_id: &str,
    mode: &str,
    phase: ManagementPhase,
    idempotency_key: &str,
    bundles: &[(i64, String, i64)],
    now: f64,
) -> rusqlite::Result<()> {
    let input = sha256_hex(job_id.as_bytes());
    for (ordinal, album_id, revision) in bundles {
        jobs::insert_work(
            tx,
            &NewWork {
                job_id,
                ordinal: *ordinal,
                local_album_id: Some(album_id),
                local_track_id: None,
                expected_subject_revision: *revision,
                expected_input_revision: &input,
                action: "manage_album",
                idempotency_key: &format!("management:{job_id}:{ordinal}"),
                now,
            },
        )?;
    }
    tx.execute(
        crate::management::sql::BEGIN_APPLY.text(),
        params![job_id, mode, phase, idempotency_key, crate::clock::ms(now)],
    )?;
    jobs::queue_work(tx, job_id, bundles.len() as i64, now)
}

/// Record one album's outcome and count it.
pub fn finish_work(
    tx: &Transaction<'_>,
    job_id: &str,
    ordinal: i64,
    failure: Option<&ItemReason>,
    result: &serde_json::Value,
    now: f64,
) -> rusqlite::Result<()> {
    let state = if failure.is_some() {
        WorkState::Failed
    } else {
        WorkState::Succeeded
    };
    jobs::finish_work(
        tx,
        job_id,
        ordinal,
        state,
        failure.map(|reason| reason.code.as_str()),
        Some(&result.to_string()),
        now,
    )
}

/// All work is done: the job ends, failed when any album failed. False
/// when `worker` no longer held it.
pub fn finish_apply(
    tx: &Transaction<'_>,
    job_id: &str,
    worker: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let failed = jobs::job(tx, job_id)?.is_some_and(|job| job.failed_count > 0);
    let (state, code) = if failed {
        (OperationState::Failed, "MANAGEMENT_PARTIAL")
    } else {
        (OperationState::Succeeded, "MANAGEMENT_APPLIED")
    };
    let finished = jobs::finish(tx, job_id, worker, state, code, jobs::Tally::AsCounted, now)?;
    if finished {
        set_phase(tx, job_id, ManagementPhase::Complete, now)?;
    }
    Ok(finished)
}

/// The request key a job was applied with, if any.
pub fn apply_key(conn: &Connection, job_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        crate::management::sql::APPLY_KEY.text(),
        params![job_id],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// Remember the request key a job was applied with.
pub fn record_apply_key(tx: &Transaction<'_>, job_id: &str, key: &str) -> rusqlite::Result<()> {
    tx.execute(
        crate::management::sql::RECORD_APPLY_KEY.text(),
        params![job_id, key],
    )?;
    Ok(())
}

/// Note the jobs-table row a server's rescan was queued as for a run.
pub fn record_refresh_job(
    tx: &Transaction<'_>,
    job_id: &str,
    target: RefreshTarget,
    queued: i64,
) -> rusqlite::Result<()> {
    let sql = match target {
        RefreshTarget::Jellyfin => crate::management::sql::SET_JELLYFIN_REFRESH_JOB.text(),
        RefreshTarget::Plex => crate::management::sql::SET_PLEX_REFRESH_JOB.text(),
        RefreshTarget::Navidrome => crate::management::sql::SET_NAVIDROME_REFRESH_JOB.text(),
    };
    tx.execute(sql, params![job_id, queued])?;
    Ok(())
}

/// The rescans a run queued, by server.
pub fn refresh_jobs(
    conn: &Connection,
    job_id: &str,
) -> rusqlite::Result<Vec<(RefreshTarget, i64)>> {
    let ids = conn
        .query_row(
            crate::management::sql::REFRESH_JOBS.text(),
            params![job_id],
            RefreshJobs::read,
        )
        .optional()?
        .map(|row| {
            [
                row.jellyfin_refresh_job_id,
                row.plex_refresh_job_id,
                row.navidrome_refresh_job_id,
            ]
        });
    let targets = [
        RefreshTarget::Jellyfin,
        RefreshTarget::Plex,
        RefreshTarget::Navidrome,
    ];
    Ok(ids
        .map(|ids| {
            targets
                .into_iter()
                .zip(ids)
                .filter_map(|(target, id)| Some((target, id?)))
                .collect()
        })
        .unwrap_or_default())
}

/// Change a job's mode.
pub fn set_mode(tx: &Transaction<'_>, job_id: &str, mode: &str) -> rusqlite::Result<()> {
    tx.execute(
        crate::management::sql::SET_MODE.text(),
        params![job_id, mode],
    )?;
    Ok(())
}

/// The album bundles a job planned.
pub fn bundle_ordinals(conn: &Connection, job_id: &str) -> rusqlite::Result<Vec<i64>> {
    let mut statement = conn.prepare_cached(crate::management::sql::BUNDLE_ORDINALS.text())?;
    let rows = statement.query_map(params![job_id], |row| row.get(0))?;
    rows.collect()
}

/// End a ready job that has nothing to write, as done.
pub fn complete_without_work(
    tx: &Transaction<'_>,
    job_id: &str,
    code: &str,
    now: f64,
) -> rusqlite::Result<()> {
    jobs::complete_ready(tx, job_id, code, now)?;
    set_phase(tx, job_id, ManagementPhase::Complete, now)
}

/// End `worker`'s running job: it cannot go on.
pub fn fail_job(
    tx: &Transaction<'_>,
    job_id: &str,
    worker: &str,
    code: &str,
    now: f64,
) -> rusqlite::Result<()> {
    jobs::finish(
        tx,
        job_id,
        worker,
        OperationState::Failed,
        code,
        jobs::Tally::AsCounted,
        now,
    )
    .map(drop)
}

/// Set a ready preview aside. Only a ready preview can be discarded.
pub fn discard(
    tx: &Transaction<'_>,
    job_id: &str,
    expected_revision: i64,
    now: f64,
) -> rusqlite::Result<bool> {
    jobs::discard_preview(tx, job_id, expected_revision, now)
}

/// Result rows of an applied job, with each album's work outcome. When
/// `failed` is true, pages only files of failed work rows and ignores `scope`.
pub fn results(
    conn: &Connection,
    job_id: &str,
    after_ordinal: i64,
    limit: i64,
    scope: Option<ItemScope>,
    failed: bool,
) -> rusqlite::Result<ResultPage> {
    let page = if failed {
        let (hb, hf, ho) = super::hidden_params(super::hidden_item_slice(conn, job_id)?);
        let mut statement = conn.prepare_cached(sql::FAILED_ITEMS_PAGE.text())?;
        let rows = statement.query_map(
            params![job_id, after_ordinal, limit + 1, hb, hf, ho],
            map_item,
        )?;
        page_of(rows.collect::<rusqlite::Result<Vec<_>>>()?, limit)
    } else {
        let filter = ItemFilter {
            scope,
            ..ItemFilter::default()
        };
        items_page(conn, job_id, after_ordinal, limit, &filter)?
    };
    let mut ordinals: Vec<i64> = page.items.iter().map(|item| item.bundle_ordinal).collect();
    ordinals.sort_unstable();
    ordinals.dedup();
    let mut outcomes: HashMap<i64, WorkOutcome> = HashMap::with_capacity(ordinals.len());
    if !ordinals.is_empty() {
        let json_ordinals = serde_json::to_string(&ordinals).unwrap_or_else(|_| "[]".to_owned());
        let mut work = conn.prepare_cached(sql::WORK_RESULTS.text())?;
        let rows = work.query_map(params![job_id, json_ordinals], WorkOutcome::read)?;
        for row in rows {
            let row = row?;
            outcomes.insert(row.ordinal, row);
        }
    }
    let mut raw = Vec::with_capacity(page.items.len());
    let mut bundle_ids: Vec<String> = Vec::new();
    for plan in page.items {
        let (work_state, failure, result, bundle_id) = match outcomes.get(&plan.bundle_ordinal) {
            Some(work) => {
                let mut result: serde_json::Value = work
                    .result_json
                    .as_deref()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(serde_json::Value::Null);
                // The bundle is shown with the album's outcome.
                if let Some(bundle_id) = &work.bundle_id {
                    if !bundle_ids.contains(bundle_id) {
                        bundle_ids.push(bundle_id.clone());
                    }
                    if result.is_null() {
                        result = serde_json::json!({});
                    }
                    if let Some(object) = result.as_object_mut() {
                        object.insert("bundle_id".to_owned(), bundle_id.clone().into());
                    }
                }
                let failure = result
                    .get("reason")
                    .and_then(|value| serde_json::from_value::<ItemReason>(value.clone()).ok())
                    .or_else(|| {
                        work.failure_code.clone().map(|code| ItemReason {
                            code,
                            message: String::new(),
                            action: String::new(),
                        })
                    });
                (work.state.into(), failure, result, work.bundle_id.clone())
            }
            None => {
                let failure = if plan.eligibility.writes() {
                    plan.diff.changes_anything().then(reasons::not_scheduled)
                } else {
                    plan.reason().cloned()
                };
                (
                    ResultState::NotScheduled,
                    failure,
                    serde_json::Value::Null,
                    None,
                )
            }
        };
        raw.push((plan, work_state, failure, result, bundle_id));
    }
    let mut journals_by_bundle: std::collections::HashMap<String, Vec<BundleJournalState>> =
        std::collections::HashMap::new();
    if !bundle_ids.is_empty() {
        let json_ids = serde_json::to_string(&bundle_ids).unwrap_or_else(|_| "[]".to_owned());
        let mut stmt = conn.prepare_cached(sql::BUNDLE_JOURNAL_STATES.text())?;
        let rows = stmt.query_map(params![json_ids], BundleJournalState::read)?;
        for row in rows {
            let row = row?;
            journals_by_bundle
                .entry(row.bundle_id.clone())
                .or_default()
                .push(row);
        }
    }
    let mut items = Vec::with_capacity(raw.len());
    for (plan, work_state, failure, result, bundle_id) in raw {
        let mut journal_states = Vec::new();
        if let Some(rows) = bundle_id
            .as_deref()
            .and_then(|id| journals_by_bundle.get(id))
        {
            let track_id = plan.track_id.as_deref();
            for row in rows {
                let applies = match (&row.track_id, track_id) {
                    (Some(row_track), Some(item_track)) => row_track == item_track,
                    (None, _) => true,
                    (Some(_), None) => true,
                };
                if applies && !journal_states.contains(&row.state) {
                    journal_states.push(row.state.clone());
                }
            }
        }
        items.push(ResultItem {
            plan,
            work_state,
            failure,
            result,
            journal_states,
        });
    }
    Ok(ResultPage {
        items,
        next_after_ordinal: page.next_after_ordinal,
        has_more: page.has_more,
    })
}

/// An album's revision and its indexed files now.
pub fn album_state(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<(Option<i64>, Vec<String>)> {
    let revision = conn
        .query_row(
            crate::management::sql::ALBUM_REVISION.text(),
            params![album_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut statement = conn.prepare_cached(crate::management::sql::ALBUM_INDEXED_TRACKS.text())?;
    let tracks = statement
        .query_map(params![album_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok((revision, tracks))
}

/// Undo jobs made for `job_id` that still count: not failed, discarded,
/// stopped, or a preview left to expire.
pub fn live_undos(
    conn: &Connection,
    job_id: &str,
    now: f64,
) -> rusqlite::Result<Vec<(OperationState, ManagementPhase)>> {
    let mut statement = conn.prepare_cached(crate::management::sql::LIVE_UNDOS.text())?;
    let rows = statement.query_map(
        params![
            job_id,
            crate::clock::ms(now),
            OperationState::Failed,
            OperationState::Cancelled,
            OperationState::Stopped,
            ManagementPhase::Planning,
            ManagementPhase::Ready,
        ],
        LiveUndo::read,
    )?;
    rows.map(|row| row.map(|row| (row.state, row.phase)))
        .collect()
}

/// Albums of `job_id` an earlier undo already put back (bundle ordinals).
pub fn undone_ordinals(
    conn: &Connection,
    job_id: &str,
) -> rusqlite::Result<std::collections::HashSet<i64>> {
    let mut statement = conn.prepare_cached(crate::management::sql::UNDONE_ORDINALS.text())?;
    let rows = statement.query_map(params![job_id, WorkState::Succeeded], |row| row.get(0))?;
    rows.collect()
}

/// Published bundles of an applied job: (bundle ordinal, bundle id).
/// An album whose publish recovery finished after the job stopped (a
/// crash, then a stop) counts too: its bundle committed.
pub fn applied_bundles(conn: &Connection, job_id: &str) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare_cached(sql::APPLIED_BUNDLES.text())?;
    let rows = statement.query_map(params![job_id, WorkState::Succeeded], AppliedBundle::read)?;
    rows.map(|row| row.map(|row| (row.ordinal, row.bundle_id)))
        .collect()
}

/// How much of a job's apply can still be undone.
#[derive(Debug, Clone, Copy, Default)]
pub struct UndoCounts {
    pub available: i64,
    pub expired: i64,
    /// The day the first remaining undo runs out.
    pub first_expiry_day: Option<i64>,
}

/// Files of a job that can still be undone today, files whose undo ran
/// out (their before-state was purged, or is past its day), and when the
/// next one runs out.
pub fn undo_counts(conn: &Connection, job_id: &str, today: i64) -> rusqlite::Result<UndoCounts> {
    conn.query_row(
        sql::UNDO_COUNTS.text(),
        params![job_id, today * crate::clock::DAY_MS, WorkState::Succeeded],
        UndoCountsRow::read,
    )
    .map(|row| UndoCounts {
        available: row.available,
        expired: row.expired,
        first_expiry_day: row.first_expiry_day,
    })
}

/// Stale plan items of `job_id`: total count and up to 10 sample relative paths.
pub fn stale_inputs(conn: &Connection, job_id: &str) -> rusqlite::Result<(i64, Vec<String>)> {
    let (hb, hf, ho) = super::hidden_params(super::hidden_item_slice(conn, job_id)?);
    let count: i64 = conn.query_row(
        super::sql::STALE_INPUT_COUNT.text(),
        params![job_id, hb, hf, ho],
        |row| row.get(0),
    )?;
    if count == 0 {
        return Ok((0, Vec::new()));
    }
    let mut stmt = conn.prepare_cached(super::sql::STALE_SAMPLE_PATHS.text())?;
    let paths = stmt
        .query_map(params![job_id, hb, hf, ho], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok((count, paths))
}

/// Files of a job with a saved original a baseline restore could use.
pub fn baseline_available(conn: &Connection, job_id: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        crate::management::sql::BASELINE_AVAILABLE.text(),
        params![job_id],
        |row| row.get(0),
    )
}

/// Batched undo availability for a page of history jobs.
fn history_undo_availability(
    conn: &Connection,
    job_ids: &[String],
    today: i64,
) -> rusqlite::Result<HashMap<String, (i64, Option<i64>)>> {
    if job_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json = serde_json::to_string(job_ids).unwrap_or_else(|_| "[]".to_owned());
    let mut stmt = conn.prepare_cached(sql::HISTORY_UNDO_AVAILABILITY.text())?;
    let rows = stmt.query_map(
        params![ids_json, today * crate::clock::DAY_MS, WorkState::Succeeded],
        sql::HistoryUndoRow::read,
    )?;
    let mut out = HashMap::with_capacity(job_ids.len());
    for row in rows {
        let row = row?;
        out.insert(row.job_id, (row.available, row.first_expiry_day));
    }
    Ok(out)
}

/// One page of management history, newest first.
pub fn history(
    conn: &Connection,
    filter: &HistoryFilter,
    today_day: i64,
) -> rusqlite::Result<(Vec<HistoryItem>, Option<TimeKey>)> {
    let (cursor_at, cursor_id) = filter
        .cursor
        .clone()
        .map_or((None, None), |(at, id)| (Some(at), Some(id)));
    let mut statement = conn.prepare_cached(crate::management::sql::HISTORY.text())?;
    let mut rows = statement.query(params![
        KIND,
        filter.origin,
        filter.root_id,
        filter.state,
        filter.mode,
        filter.created_from.map(crate::clock::ms),
        filter.created_to.map(crate::clock::ms),
        filter.profile_id,
        cursor_at.map(crate::clock::ms),
        cursor_id,
        filter.limit + 1,
    ])?;
    let mut snapshots = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(snapshot) = map_snapshot(conn, row)? {
            snapshots.push(snapshot);
        }
    }
    let more = snapshots.len() as i64 > filter.limit;
    snapshots.truncate(usize::try_from(filter.limit).unwrap_or(0));

    let undo_check_ids: Vec<String> = snapshots
        .iter()
        .filter(|snapshot| {
            (snapshot.mode == "apply" || snapshot.mode == "automatic_apply")
                && snapshot.phase == ManagementPhase::Complete
                && snapshot.job.succeeded_count > 0
        })
        .map(|snapshot| snapshot.job.id.clone())
        .collect();
    let undo_map = history_undo_availability(conn, &undo_check_ids, today_day)?;

    let mut items = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let (profile_id, profile_name) = snapshot.profile_label();
        let (undo_available_count, first_expiry_day) =
            undo_map.get(&snapshot.job.id).copied().unwrap_or((0, None));
        items.push(HistoryItem {
            summary: snapshot.summary(),
            selection: serde_json::from_str(&snapshot.selection_json).unwrap_or_default(),
            mode: snapshot.mode,
            origin: snapshot.origin,
            phase: snapshot.phase,
            profile_id,
            profile_name,
            profile_revision: snapshot.profile_revision,
            target_root_id: snapshot.target_root_id,
            activation_preview: snapshot.proposed_settings_revision.is_some(),
            expires_at: snapshot.preview_expires_at,
            undo_available_count,
            undo_expires_at: first_expiry_day.map(|day| day as f64 * 86_400.0),
            job: snapshot.job,
        });
    }
    let next = if more {
        items
            .last()
            .map(|item| (item.job.created_at, item.job.id.clone()))
    } else {
        None
    };
    Ok((items, next))
}
