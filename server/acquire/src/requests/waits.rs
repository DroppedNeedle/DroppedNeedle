//! Who waits for what they asked for (`acquire_album_waits`): one row per
//! person and request key, however they asked. The key is the request's
//! stored key: an album's id, `track:<recording>` for a song, or
//! `task:<download>` for a search pick that names no album.
//!
//! Only a person's ask writes a wait, and only their own press sets its
//! time: anyone else's act leaves them waiting as of their own last ask.
//! Whatever lands the key reads the waits, and nothing else, to know whose
//! library it goes to ([`super::settle`]), so it does not matter whose
//! download brought it. A failed or replaced request ends no wait; a
//! cancel, a rejection, leaving, hiding the request or its row going does.
//! Stopping a download or a watch ends the person's wait too, unless a
//! request of theirs for the key is still under way.

use rusqlite::{Connection, params};

use super::sql;
use crate::dispatch::DispatchOrigin;
use crate::downloads::plan::TaskPlan;
use crate::downloads::queue_rows::Viewer;
use crate::downloads::store::{DownloadStore, StoreError, TaskRow};

/// User `user_id` asked for `key` at `at_ms`, `approved` when the ask needs
/// no admin: their role or a grant covers it, or an admin made it.
pub(crate) fn ask(
    conn: &Connection,
    key: &str,
    user_id: &str,
    approved: bool,
    at_ms: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::ASK.text())?
        .execute(params![key, user_id, approved, at_ms])?;
    Ok(())
}

/// User `user_id` pressed Request for `key` at `at_ms`: [`ask`], for all of
/// it. A Retry is an [`ask`] alone, so songs they took out one by one since
/// the Request stay out when it lands.
pub(crate) fn request(
    conn: &Connection,
    key: &str,
    user_id: &str,
    approved: bool,
    at_ms: i64,
) -> rusqlite::Result<()> {
    ask(conn, key, user_id, approved, at_ms)?;
    conn.prepare_cached(sql::PRESSED.text())?
        .execute(params![key, user_id, at_ms])?;
    Ok(())
}

/// The ask time of someone whose own ask is not on record: before every
/// removal, so what lands for them never brings back an album they took
/// out.
pub(crate) const NO_OWN_ASK: i64 = 0;

/// Someone else acted for user `user_id`, who then waits for `key` as of
/// their own ask: the one they wait on, else their ask on the request for
/// `key`, else `since_ms`, a time they asked at themselves or
/// [`NO_OWN_ASK`]. Nobody else's act brings back the owner of a cancelled
/// request for `key`.
pub(crate) fn ask_for(
    conn: &Connection,
    key: &str,
    user_id: &str,
    approved: bool,
    since_ms: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::ASK_FOR.text())?
        .execute(params![key, user_id, approved, since_ms])?;
    Ok(())
}

/// `presser` asked at `at_ms` on behalf of `user_id`, themselves or
/// another: only a person's own press moves their ask time. Someone who did
/// not press waits as [`ask_for`] has it.
pub(crate) fn ask_by(
    conn: &Connection,
    key: &str,
    user_id: &str,
    presser: &str,
    approved: bool,
    at_ms: i64,
    since_ms: i64,
) -> rusqlite::Result<()> {
    if presser == user_id {
        ask(conn, key, user_id, approved, at_ms)
    } else {
        ask_for(conn, key, user_id, approved, since_ms)
    }
}

/// Album `key` is watched for again. A request for it that was cancelled
/// starts again with the watch's download, so whoever is still on it waits
/// again, but its owner, whose cancel it was: they come back only by their
/// own press. A rejected one does not start again.
pub(crate) fn ask_for_cancelled(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::ASK_FOR_CANCELLED.text())?
        .execute(params![key, false])?;
    Ok(())
}

/// Album row `album` was removed for a replacement fetched under `key`:
/// everyone whose own library held it waits for the replacement, an added
/// album approved and an ask still asking, as of their own change. A whole
/// library needs no wait: it shows the replacement anyway. A removal that
/// kept no album row carries nobody. Someone who held only a part of it
/// waits for that part ([`super::settle`]).
pub(crate) fn carry_holders(
    conn: &Connection,
    key: &str,
    album: Option<&str>,
) -> rusqlite::Result<()> {
    let parts: Vec<String> = conn
        .prepare_cached(sql::PART_HOLDERS.text())?
        .query_map(params![key, album], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    conn.prepare_cached(sql::CARRY_HOLDERS.text())?
        .execute(params![key, album])?;
    let mut carried = conn.prepare_cached(sql::CARRIED.text())?;
    for user_id in parts {
        carried.execute(params![key, user_id, album])?;
    }
    Ok(())
}

/// Request `key` starts again: whoever is on it and no longer waits does
/// so again, as of their own ask. An admin's press (`by_admin`) approves
/// the request's owner. With `task_id`, only while it follows that
/// download.
pub(crate) fn ask_for_listeners(
    conn: &Connection,
    key: &str,
    by_admin: bool,
    task_id: Option<&str>,
) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::ASK_FOR_LISTENERS.text())?
        .execute(params![key, by_admin, task_id])?;
    Ok(())
}

/// An admin approved request `key`, for its owner.
pub(crate) fn approve(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::APPROVE_OWNER.text())?
        .execute(params![key, true])?;
    Ok(())
}

/// `presser` pressed Retry on download `task` at `at_ms`: whoever is on a
/// request that follows it waits again, and its owner asks for it. Nobody
/// waits as of the download's own time.
pub(crate) fn ask_again(
    store: &DownloadStore<'_>,
    task: &TaskRow,
    presser: &Viewer,
    at_ms: i64,
) -> Result<(), StoreError> {
    if let Some(key) = task.request_key() {
        ask_for_listeners(store.conn(), &key, false, Some(&task.id))?;
    }
    ask_for_owner(store, task, None, presser, at_ms, NO_OWN_ASK)
}

/// `presser` picked a copy for download `task`, or retried it, at `at_ms`:
/// its owner asks for what it fetches, approved when an admin pressed, and
/// as of `since_ms` when someone else did. Pass `loaded_plan` when the
/// caller already loaded the task's plan to avoid reading it twice.
pub(crate) fn ask_for_owner(
    store: &DownloadStore<'_>,
    task: &TaskRow,
    loaded_plan: Option<&TaskPlan>,
    presser: &Viewer,
    at_ms: i64,
    since_ms: i64,
) -> Result<(), StoreError> {
    if let Some(key) = task.request_key()
        && owner_asked(store, task, loaded_plan)?
    {
        let (conn, owner) = (store.conn(), &task.user_id);
        let (by, approved) = (&presser.user_id, presser.admin);
        ask_by(conn, &key, owner, by, approved, at_ms, since_ms)?;
    }
    Ok(())
}

/// A person stopped download `task`: its owner no longer waits, unless a
/// request of theirs is still under way.
pub(crate) fn end_for_owner(store: &DownloadStore<'_>, task: &TaskRow) -> Result<(), StoreError> {
    if let Some(key) = task.request_key()
        && owner_asked(store, task, None)?
    {
        end_unrequested(store.conn(), &key, &task.user_id)?;
    }
    Ok(())
}

/// Whether `task` is something its owner asked to have: not an upgrade or
/// an edition fill. A retried edition fill reads as a plain retry, so its
/// plan tells. A plan that does not read answers no, so a download stuck
/// on one can still be stopped, and its wait is left as it is.
fn owner_asked(
    store: &DownloadStore<'_>,
    task: &TaskRow,
    loaded_plan: Option<&TaskPlan>,
) -> Result<bool, StoreError> {
    if matches!(
        task.origin,
        DispatchOrigin::Upgrade | DispatchOrigin::Edition
    ) {
        return Ok(false);
    }
    if let Some(plan) = loaded_plan {
        return Ok(plan.planned_album.is_none() && plan.album_wanted.is_empty());
    }
    let plan = match store.task_plan(&task.id) {
        Err(error @ StoreError::Plan { .. }) => {
            tracing::warn!(%error, "who waits for a download was left as it is");
            return Ok(false);
        }
        plan => plan?,
    };
    Ok(plan.planned_album.is_none() && plan.album_wanted.is_empty())
}

/// User `user_id` stopped a download of `key` or the watch on it: they no
/// longer wait, unless a request of theirs for it is still under way.
pub(crate) fn end_unrequested(conn: &Connection, key: &str, user_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::END_UNREQUESTED_WAIT.text())?
        .execute(params![key, user_id])?;
    Ok(())
}

/// User `user_id` left request `key`: they no longer wait for it.
pub(crate) fn end(conn: &Connection, key: &str, user_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::END_WAIT.text())?
        .execute(params![key, user_id])?;
    Ok(())
}

/// Request `key` was cancelled or rejected: the wanted watch does not
/// download the album again, and nobody on the request waits any more.
pub(crate) fn end_request(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    for ended in [sql::STOP_ROW_WATCH, sql::END_ROW_WAITS] {
        conn.prepare_cached(ended.text())?.execute(params![key])?;
    }
    Ok(())
}

/// The wait of a pick that names no album moves from download `from` to
/// its retry `to`.
pub(crate) fn follow_retry(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::WAIT_FOLLOWS_RETRY.text())?
        .execute(params![from, to])?;
    Ok(())
}
