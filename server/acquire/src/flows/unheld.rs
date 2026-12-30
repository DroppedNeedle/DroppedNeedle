//! Opt-in grace-period recycling for songs nobody holds anymore.
//!
//! When `AdvancedSettings.unheld_songs_auto_recycle_enabled` is enabled, each
//! store-prune pass tracks indexed tracks that at least one person explicitly
//! removed from their library, that nobody currently holds or asks for, and
//! that nothing else keeps (user playlists including v2 local entries,
//! non-expired shares, live Jams, open waits, or active wanted watches).
//!
//! Tracks stay in `acquire_unheld_songs` until `unheld_songs_retention_days`
//! have elapsed, then move into the recycle bin through
//! `Mutations::recycle_songs` (never straight deletion, never discarding held
//! downloads or stopping wanted watches, and guarded atomically inside the
//! commit by `HolderCheck::AnyHolder`).
//!
//! Idle and disabled discipline:
//! - While disabled, once `acquire_unheld_songs` is confirmed empty the pass
//!   executes zero database reads and zero writes.
//! - While enabled at steady state, discovery runs inside one WAL read
//!   snapshot on `read_long_async` and executes zero writer transactions when
//!   the tracked set and clocks are unchanged.
//! - Live settings are re-read before every writer chunk and every album
//!   removal so turning the switch off or raising the wait takes effect
//!   immediately.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_library::holdings;
use droppedneedle_library::removal::{
    LIBRARY_BUSY, LIBRARY_FOLDER_MISSING, LIBRARY_OFF, MutationError, NO_RECYCLE_BIN,
    OTHERS_HAVE_IT, RECYCLE_BIN_UNKNOWN, REMOVAL_CHANGED, STALE_ALBUM_REMOVAL,
};
use rusqlite::{Connection, params};

use super::loops::{PruneDeps, PruneSettings};
use super::sql;
use crate::requests::error::RequestsError;

/// System actor recorded on automatic unheld-song recycle actions.
pub const ACTOR: &str = "system:unheld_songs";
/// Maximum songs recycled in one store-prune pass (whole albums stay atomic).
pub const SONGS_A_PASS: u64 = 200;
/// Maximum ids passed per chunked read or background writer turn.
const CHUNK_LIMIT: usize = 500;
/// Rows per keyset page when walking due unheld tracks.
const DUE_PAGE_LIMIT: i64 = 400;
/// Seconds in one day.
const DAY: i64 = 86_400;

/// Read-only dry-run summary of songs currently unheld and songs due now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnheldPreview {
    /// Indexed unheld songs currently eligible for tracking/recycling.
    pub unheld_tracks: u64,
    /// Distinct albums holding those unheld songs.
    pub unheld_albums: u64,
    /// Combined file size of those unheld songs, in bytes.
    pub unheld_bytes: u64,
    /// Tracked songs already past `days` (always `0` when tracking is off).
    pub due_now_tracks: u64,
    /// Combined file size of `due_now_tracks`, in bytes (always `0` when off).
    pub due_now_bytes: u64,
    /// Accounts currently in `whole` library mode (whose unremoved songs stay protected).
    pub whole_library_users: u64,
}

#[derive(Debug, Default)]
struct LookAgain {
    album_total: usize,
    stale_forget: Vec<String>,
    stale_reset: Vec<String>,
    ready: Vec<String>,
}

enum LiveSetting {
    Enabled(u64),
    Disabled,
    Unreadable,
}

fn live_setting(settings: &Live<AdvancedSettings>) -> LiveSetting {
    let Some(section) = settings.read() else {
        return LiveSetting::Unreadable;
    };
    match PruneSettings::from_section(&section).unheld_days {
        Some(days) => LiveSetting::Enabled(days),
        None => LiveSetting::Disabled,
    }
}

fn cutoff_secs(now: i64, days: u64) -> i64 {
    let span = i64::try_from(days.saturating_mul(DAY as u64)).unwrap_or(i64::MAX);
    now.saturating_sub(span)
}

fn json_ids(ids: &[String]) -> Result<String, DbError> {
    serde_json::to_string(ids)
        .map_err(|error| DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error))))
}

/// Clear all tracked rows in `acquire_unheld_songs` in bounded 500-row
/// [`Lane::Background`] chunks. Takes zero writer turns when the table is
/// already empty.
pub async fn clear_tracked_if_any(db: &Db, cancel: &CancellationToken) -> Result<u64, DbError> {
    if cancel.is_cancelled() {
        return Ok(0);
    }
    let has_any = db
        .read_long_async("acquire.unheld.any", |conn| {
            let exists: bool = conn
                .prepare_cached(sql::UNHELD_ANY.text())?
                .query_row([], |row| row.get(0))?;
            Ok::<_, DbError>(exists)
        })
        .await?;
    if !has_any {
        return Ok(0);
    }
    let mut cleared = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Ok(cleared);
        }
        let deleted = db
            .write(Lane::Background, "acquire.unheld.clear_chunk", |tx| {
                Ok::<_, DbError>(
                    tx.prepare_cached(sql::DELETE_UNHELD_CHUNK.text())?
                        .execute([])?,
                )
            })
            .await?;
        cleared += deleted as u64;
        if deleted < CHUNK_LIMIT {
            return Ok(cleared);
        }
    }
}

/// Compute a read-only dry-run preview of unheld songs inside a single WAL
/// snapshot on `read_long_async`. When `tracking_active` is false, `due_now_*`
/// is always forced to `0` because enabling auto-recycle starts every clock
/// fresh.
pub async fn preview_unheld(
    db: &Db,
    now_secs: i64,
    days: i64,
    tracking_active: bool,
) -> Result<UnheldPreview, DbError> {
    let clamped_days = u64::try_from(days.clamp(1, 3650)).unwrap_or(30);
    let now_ms = now_secs.saturating_mul(1_000);
    let cutoff = cutoff_secs(now_secs, clamped_days);
    db.read_long_async("acquire.unheld.preview", move |conn| {
        // Single WAL snapshot (held by Db's read pool across this closure) for
        // candidates, kept filters, tracked clocks, track stats, and user count.
        let candidates = holdings::taken_out_by_all(conn)?;
        let unheld = filter_out_kept(conn, candidates, now_ms)?;
        let whole_library_users: i64 = conn
            .prepare_cached(sql::WHOLE_LIBRARY_USER_COUNT.text())?
            .query_row([], |row| row.get(0))?;
        let mut preview = UnheldPreview {
            whole_library_users: u64::try_from(whole_library_users).unwrap_or(0),
            ..UnheldPreview::default()
        };
        let ids: Vec<String> = unheld.keys().cloned().collect();
        let mut albums: HashSet<String> = HashSet::new();
        for chunk in ids.chunks(CHUNK_LIMIT) {
            let chunk_json = holdings::json_ids(chunk)?;
            let mut stmt = conn.prepare_cached(sql::PREVIEW_TRACK_STATS.text())?;
            let rows = stmt.query_map(params![chunk_json, cutoff], sql::PreviewTrackStat::read)?;
            for row in rows {
                let row = row?;
                let bytes = u64::try_from(row.file_size_bytes).unwrap_or(0);
                preview.unheld_tracks += 1;
                preview.unheld_bytes = preview.unheld_bytes.saturating_add(bytes);
                albums.insert(row.local_album_id);
                if tracking_active && row.due_now {
                    preview.due_now_tracks += 1;
                    preview.due_now_bytes = preview.due_now_bytes.saturating_add(bytes);
                }
            }
        }
        preview.unheld_albums = albums.len() as u64;
        Ok::<_, DbError>(preview)
    })
    .await
}

/// Run one unheld-song tracking and recycling pass at `now` (unix seconds).
pub async fn recycle_unheld(
    now: i64,
    deps: &PruneDeps,
    cancel: &CancellationToken,
) -> Result<u64, RequestsError> {
    let db = deps.db.db();
    match live_setting(&deps.settings) {
        LiveSetting::Unreadable => return Ok(0),
        LiveSetting::Disabled => {
            if deps.unheld_clean_while_off.load(Ordering::Relaxed) {
                return Ok(0);
            }
            clear_tracked_if_any(db, cancel)
                .await
                .map_err(|error| RequestsError::internal(&error.to_string()))?;
            if !cancel.is_cancelled() {
                deps.unheld_clean_while_off.store(true, Ordering::Relaxed);
            }
            return Ok(0);
        }
        LiveSetting::Enabled(_) => {}
    }

    deps.unheld_clean_while_off.store(false, Ordering::Relaxed);
    if cancel.is_cancelled() {
        return Ok(0);
    }

    // Step 2: discover unheld candidates and diff against tracked clocks inside
    // one consistent WAL read snapshot.
    let now_ms = now.saturating_mul(1_000);
    let (to_forget, to_upsert) = db
        .read_long_async("acquire.unheld.discover", move |conn| {
            // Single WAL snapshot (held by Db's read pool) across
            // TAKEN_OUT_BY_ALL, KEPT_SONGS, and ALL_TRACKED_UNHELD.
            let candidates = holdings::taken_out_by_all(conn)?;
            let unheld = filter_out_kept(conn, candidates, now_ms)?;
            let tracked = read_all_tracked(conn)?;
            let mut to_forget = Vec::new();
            for id in tracked.keys() {
                if !unheld.contains_key(id) {
                    to_forget.push(id.clone());
                }
            }
            let mut to_upsert = Vec::new();
            for (id, &removed_at_ms) in &unheld {
                match tracked.get(id) {
                    None => to_upsert.push(id.clone()),
                    Some(&since) if removed_at_ms.div_euclid(1_000) > since => {
                        to_upsert.push(id.clone());
                    }
                    Some(_) => {}
                }
            }
            Ok::<_, DbError>((to_forget, to_upsert))
        })
        .await
        .map_err(|error| RequestsError::internal(&error.to_string()))?;

    // Apply forget/upsert chunks with live setting re-check before every turn.
    for chunk in to_forget.chunks(CHUNK_LIMIT) {
        if cancel.is_cancelled() {
            return Ok(0);
        }
        match live_setting(&deps.settings) {
            LiveSetting::Enabled(_) => {}
            LiveSetting::Disabled => {
                if let Err(error) = clear_tracked_if_any(db, cancel).await {
                    tracing::warn!(%error, "could not clear unheld song clocks after disable");
                }
                return Ok(0);
            }
            LiveSetting::Unreadable => return Ok(0),
        }
        forget_ids(db, chunk)
            .await
            .map_err(|error| RequestsError::internal(&error.to_string()))?;
    }
    for chunk in to_upsert.chunks(CHUNK_LIMIT) {
        if cancel.is_cancelled() {
            return Ok(0);
        }
        match live_setting(&deps.settings) {
            LiveSetting::Enabled(_) => {}
            LiveSetting::Disabled => {
                if let Err(error) = clear_tracked_if_any(db, cancel).await {
                    tracing::warn!(%error, "could not clear unheld song clocks after disable");
                }
                return Ok(0);
            }
            LiveSetting::Unreadable => return Ok(0),
        }
        upsert_ids(db, chunk, now)
            .await
            .map_err(|error| RequestsError::internal(&error.to_string()))?;
    }

    // Steps 3-4: keyset-paginated due-album walk (zero TEMP B-TREE) with
    // per-album live settings re-read, scan check, and album-scoped look_again.
    let mut gone = 0u64;
    let mut seen_albums: HashSet<String> = HashSet::new();
    let mut after_since = -1i64;
    let mut after_track_id = String::new();

    'pages: loop {
        if gone >= SONGS_A_PASS || cancel.is_cancelled() {
            break;
        }
        let LiveSetting::Enabled(live_days) = live_setting(&deps.settings) else {
            break;
        };
        let cutoff = cutoff_secs(now, live_days);
        let cursor_since = after_since;
        let cursor_track = after_track_id.clone();
        let page = db
            .read_long_async("acquire.unheld.due_page", move |conn| {
                let mut stmt = conn.prepare_cached(sql::DUE_UNHELD_TRACKS.text())?;
                let rows = stmt
                    .query_map(
                        params![cutoff, cursor_since, &cursor_track, DUE_PAGE_LIMIT],
                        sql::DueUnheldTrack::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .await
            .map_err(|error| RequestsError::internal(&error.to_string()))?;
        if page.is_empty() {
            break;
        }
        let fetched = page.len();
        if let Some(last) = page.last() {
            after_since = last.unheld_since;
            after_track_id = last.local_track_id.clone();
        }
        let mut batch_albums = Vec::new();
        for row in page {
            if seen_albums.insert(row.local_album_id.clone()) {
                batch_albums.push(row.local_album_id);
            }
        }
        for album in batch_albums {
            if gone >= SONGS_A_PASS || cancel.is_cancelled() {
                break 'pages;
            }
            let live_days = match live_setting(&deps.settings) {
                LiveSetting::Enabled(days) => days,
                LiveSetting::Disabled => {
                    if let Err(error) = clear_tracked_if_any(db, cancel).await {
                        tracing::warn!(
                            %error,
                            "could not clear unheld song clocks after disable"
                        );
                    }
                    break 'pages;
                }
                LiveSetting::Unreadable => break 'pages,
            };
            let live_cutoff = cutoff_secs(now, live_days);
            let albums_for_scan = deps.albums.clone();
            let scanning = tokio::task::spawn_blocking(move || albums_for_scan.is_scanning())
                .await
                .map_err(|error| RequestsError::internal(&error.to_string()))?;
            if scanning {
                tracing::debug!("skipping unheld song recycle while a library scan is active");
                break 'pages;
            }
            let fresh_now = now.max(deps.db.clock().now_unix());
            let fresh_now_ms = fresh_now.saturating_mul(1_000);
            let album_read = album.clone();
            let looked = db
                .read("acquire.unheld.look_again", move |conn| {
                    // Single WAL snapshot (held by Db's read pool) for due
                    // tracks, holdings re-check, and kept check.
                    let due: Vec<sql::DueUnheldForAlbum> = conn
                        .prepare_cached(sql::DUE_UNHELD_FOR_ALBUM.text())?
                        .query_map(
                            params![&album_read, live_cutoff],
                            sql::DueUnheldForAlbum::read,
                        )?
                        .collect::<rusqlite::Result<_>>()?;
                    if due.is_empty() {
                        return Ok::<_, DbError>(LookAgain::default());
                    }
                    let album_total: i64 = conn
                        .prepare_cached(sql::ALBUM_INDEXED_TRACK_COUNT.text())?
                        .query_row(params![&album_read], |row| row.get(0))?;
                    let ids: Vec<String> = due.iter().map(|d| d.local_track_id.clone()).collect();
                    let still_unheld: HashMap<String, i64> =
                        holdings::unheld_among(conn, &ids)?.into_iter().collect();
                    let kept = kept_ids(conn, &ids, fresh_now_ms)?;
                    let mut stale_forget = Vec::new();
                    let mut stale_reset = Vec::new();
                    let mut ready = Vec::new();
                    for row in due {
                        let Some(&removed_at_ms) = still_unheld.get(&row.local_track_id) else {
                            stale_forget.push(row.local_track_id);
                            continue;
                        };
                        if kept.contains(&row.local_track_id) {
                            stale_forget.push(row.local_track_id);
                            continue;
                        }
                        if removed_at_ms.div_euclid(1_000) > row.unheld_since {
                            stale_reset.push(row.local_track_id);
                            continue;
                        }
                        ready.push(row.local_track_id);
                    }
                    Ok(LookAgain {
                        album_total: usize::try_from(album_total).unwrap_or(usize::MAX),
                        stale_forget,
                        stale_reset,
                        ready,
                    })
                })
                .await
                .map_err(|error| RequestsError::internal(&error.to_string()))?;

            for chunk in looked.stale_forget.chunks(CHUNK_LIMIT) {
                if cancel.is_cancelled() {
                    break 'pages;
                }
                match live_setting(&deps.settings) {
                    LiveSetting::Enabled(_) => {}
                    LiveSetting::Disabled => {
                        if let Err(error) = clear_tracked_if_any(db, cancel).await {
                            tracing::warn!(
                                %error,
                                "could not clear unheld song clocks after disable"
                            );
                        }
                        break 'pages;
                    }
                    LiveSetting::Unreadable => break 'pages,
                }
                forget_ids(db, chunk)
                    .await
                    .map_err(|error| RequestsError::internal(&error.to_string()))?;
            }
            for chunk in looked.stale_reset.chunks(CHUNK_LIMIT) {
                if cancel.is_cancelled() {
                    break 'pages;
                }
                match live_setting(&deps.settings) {
                    LiveSetting::Enabled(_) => {}
                    LiveSetting::Disabled => {
                        if let Err(error) = clear_tracked_if_any(db, cancel).await {
                            tracing::warn!(
                                %error,
                                "could not clear unheld song clocks after disable"
                            );
                        }
                        break 'pages;
                    }
                    LiveSetting::Unreadable => break 'pages,
                }
                upsert_ids(db, chunk, fresh_now)
                    .await
                    .map_err(|error| RequestsError::internal(&error.to_string()))?;
            }
            let mut ready = looked.ready;
            if ready.is_empty() {
                continue;
            }
            let remaining = usize::try_from(SONGS_A_PASS.saturating_sub(gone)).unwrap_or(0);
            if ready.len() < looked.album_total && ready.len() > remaining {
                ready.truncate(remaining);
            }
            if ready.is_empty() || cancel.is_cancelled() {
                break 'pages;
            }
            match live_setting(&deps.settings) {
                LiveSetting::Enabled(current_days) => {
                    if cutoff_secs(now, current_days) < live_cutoff {
                        continue;
                    }
                }
                LiveSetting::Disabled => {
                    if let Err(error) = clear_tracked_if_any(db, cancel).await {
                        tracing::warn!(
                            %error,
                            "could not clear unheld song clocks after disable"
                        );
                    }
                    break 'pages;
                }
                LiveSetting::Unreadable => break 'pages,
            }
            let albums = deps.albums.clone();
            let album_id = album.clone();
            let result =
                tokio::task::spawn_blocking(move || albums.recycle_songs(&album_id, &ready, ACTOR))
                    .await
                    .map_err(|error| RequestsError::internal(&error.to_string()))?;
            match result {
                Ok(count) => {
                    gone += count as u64;
                    if count > 0 {
                        tracing::info!(
                            %album,
                            songs = count,
                            "songs nobody has any more went to the recycle bin"
                        );
                    }
                }
                Err(MutationError::Conflict(reason))
                    if reason == LIBRARY_OFF
                        || reason.code == RECYCLE_BIN_UNKNOWN
                        || reason == NO_RECYCLE_BIN
                        || reason == LIBRARY_FOLDER_MISSING
                        || reason == LIBRARY_BUSY =>
                {
                    tracing::info!(%album, code = reason.code, "stopping unheld song recycle pass");
                    break 'pages;
                }
                Err(MutationError::Conflict(reason))
                    if reason == OTHERS_HAVE_IT
                        || reason == STALE_ALBUM_REMOVAL
                        || reason == REMOVAL_CHANGED =>
                {
                    tracing::debug!(%album, code = reason.code, "album changed before unheld recycle");
                }
                Err(MutationError::NotFound(_)) => {
                    tracing::debug!(%album, "album gone before unheld recycle");
                }
                Err(error) => {
                    tracing::warn!(%album, %error, "could not recycle unheld songs");
                }
            }
        }
        if fetched < DUE_PAGE_LIMIT as usize {
            break;
        }
    }

    Ok(gone)
}

fn filter_out_kept(
    conn: &Connection,
    candidates: Vec<(String, i64)>,
    now_ms: i64,
) -> rusqlite::Result<HashMap<String, i64>> {
    if candidates.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<String> = candidates.iter().map(|(id, _)| id.clone()).collect();
    let kept = kept_ids(conn, &ids, now_ms)?;
    Ok(candidates
        .into_iter()
        .filter(|(id, _)| !kept.contains(id))
        .collect())
}

fn kept_ids(conn: &Connection, ids: &[String], now_ms: i64) -> rusqlite::Result<HashSet<String>> {
    let mut kept = HashSet::new();
    for chunk in ids.chunks(CHUNK_LIMIT) {
        let mut stmt = conn.prepare_cached(sql::KEPT_SONGS.text())?;
        let rows = stmt.query_map(params![holdings::json_ids(chunk)?, now_ms], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            kept.insert(row?);
        }
    }
    Ok(kept)
}

fn read_all_tracked(conn: &Connection) -> rusqlite::Result<HashMap<String, i64>> {
    let mut stmt = conn.prepare_cached(sql::ALL_TRACKED_UNHELD.text())?;
    let rows = stmt.query_map([], |row| {
        let parsed = sql::TrackedUnheld::read(row)?;
        Ok((parsed.local_track_id, parsed.unheld_since))
    })?;
    rows.collect()
}

async fn forget_ids(db: &Db, ids: &[String]) -> Result<usize, DbError> {
    if ids.is_empty() {
        return Ok(0);
    }
    let ids_json = json_ids(ids)?;
    db.write(Lane::Background, "acquire.unheld.forget", move |tx| {
        Ok::<_, DbError>(
            tx.prepare_cached(sql::FORGET_UNHELD_BY_IDS.text())?
                .execute(params![ids_json])?,
        )
    })
    .await
}

async fn upsert_ids(db: &Db, ids: &[String], now: i64) -> Result<usize, DbError> {
    if ids.is_empty() {
        return Ok(0);
    }
    let ids_json = json_ids(ids)?;
    db.write(Lane::Background, "acquire.unheld.upsert", move |tx| {
        Ok::<_, DbError>(
            tx.prepare_cached(sql::UPSERT_UNHELD_BY_IDS.text())?
                .execute(params![ids_json, now])?,
        )
    })
    .await
}

#[cfg(test)]
#[path = "unheld_tests.rs"]
mod tests;
