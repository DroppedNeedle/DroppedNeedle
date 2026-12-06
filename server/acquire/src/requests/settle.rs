//! The one place a request follows its download.
//!
//! A request's status moves inside the transaction that settles what it
//! waits for: the journal write that finishes its task, or the write that
//! records its album reaching the library. Requests that reach the
//! library come back as [`Fulfilled`] and are announced once, after that
//! transaction commits ([`announce_fulfilled`]). A repeated settle finds
//! the rows already moved and announces nothing. The notices to the people
//! who asked, about rows that reached the library or failed, are queued
//! inside the transaction ([`TickSink::queue_notices`]).
//!
//! The same writes land what arrived in the libraries of the people who
//! wait for it ([`super::waits`], [`droppedneedle_library::holdings::land`]).
//! Once it has landed whole, or the library holds it already, the waits
//! end. A partial landing and a held import land people too but keep the
//! waits, so a retry that puts the rest on another album row still reaches
//! them; landing again never undoes a newer Remove. An upgrade or an
//! edition fill asks for nobody, so background work never undoes one
//! either.

use droppedneedle_library::holdings::{self, Holder};
use droppedneedle_library::identity::reads::copy_for_group;
use rusqlite::{Connection, OptionalExtension, params};

use super::ledger::{RequestStatus, WatchOutcome};
use super::models::RequestKind;
use super::sql;
use super::sqlite::row_key;
use super::waits;
use crate::downloads::journal::Journal;
use crate::downloads::sql::TaskSettleKey;
use crate::downloads::state::TaskStatus;
use crate::downloads::store::{StoreError, TaskRow};
use crate::flows::seams::{FlowEvent, TickSink};

/// A request that reached the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fulfilled {
    /// The request's MBID (the release group for albums).
    pub key: String,
    /// The row's key as stored (`track:` before a song's MBID).
    pub stored_key: String,
    /// Who asked, when the row has an owner.
    pub user_id: Option<String>,
    /// The album that arrived (empty for a track whose album is unknown).
    pub release_group_mbid: String,
}

/// The status a request takes when its task settles as `outcome`, and
/// whether failed, incomplete and mid-cancel rows follow too. `None` for
/// a task that is still live.
fn settled_status(outcome: TaskStatus) -> Option<(RequestStatus, bool)> {
    match outcome {
        TaskStatus::Completed => Some((RequestStatus::Imported, true)),
        TaskStatus::Partial => Some((RequestStatus::Incomplete, false)),
        TaskStatus::Failed => Some((RequestStatus::Failed, false)),
        TaskStatus::Cancelled => Some((RequestStatus::Cancelled, false)),
        TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Processing => None,
    }
}

/// Decode the rows a settle moved, each as a request that reached the
/// library.
fn fulfilled_rows(
    mut statement: rusqlite::CachedStatement<'_>,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<Fulfilled>> {
    statement
        .query_map(params, |row| {
            let stored: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let user_id: Option<String> = row.get(2)?;
            let track_group: Option<String> = row.get(3)?;
            let key = stored.strip_prefix("track:").unwrap_or(&stored).to_owned();
            let release_group_mbid = match RequestKind::parse(&kind) {
                Some(RequestKind::Album) => key.clone(),
                _ => track_group.unwrap_or_default(),
            };
            Ok(Fulfilled {
                key,
                stored_key: stored,
                user_id,
                release_group_mbid,
            })
        })?
        .collect()
}

/// Everyone waiting for `key`.
fn waiting(conn: &Connection, key: &str) -> rusqlite::Result<Vec<Holder>> {
    conn.prepare_cached(sql::WAITS.text())?
        .query_map(params![key], sql::WaitRow::read)?
        .map(|row| {
            row.map(|row| Holder {
                user_id: row.user_id,
                approval: row.approved,
                asked_at: row.asked_at,
            })
        })
        .collect()
}

/// The key people wait for a download under: the stored key of a request for
/// what it fetches, or the download itself when a search pick names no album.
/// `None` for a song with no recording.
pub(crate) fn task_request_key(
    id: &str,
    download_type: &str,
    release_group_mbid: &str,
    recording_mbid: Option<&str>,
) -> Option<String> {
    if download_type == "track" {
        let recording = recording_mbid.filter(|id| !id.is_empty())?;
        return Some(row_key(RequestKind::Track, recording));
    }
    let key = row_key(RequestKind::Album, release_group_mbid);
    Some(if key.is_empty() {
        format!("task:{id}")
    } else {
        key
    })
}

/// The fields of a finished download needed to settle its requests and waits.
pub(crate) struct SettledTask<'a> {
    pub id: &'a str,
    pub download_type: &'a str,
    pub release_group_mbid: &'a str,
    pub recording_mbid: Option<&'a str>,
}

impl<'a> SettledTask<'a> {
    pub(crate) fn from_key(id: &'a str, row: &'a TaskSettleKey) -> Self {
        Self {
            id,
            download_type: &row.download_type,
            release_group_mbid: &row.release_group_mbid,
            recording_mbid: row.recording_mbid.as_deref(),
        }
    }

    fn request_key(&self) -> Option<String> {
        task_request_key(
            self.id,
            self.download_type,
            self.release_group_mbid,
            self.recording_mbid,
        )
    }
}

/// Land `albums` for `holders` waiting on `key`. With `whole` their waits
/// end here; with no album to land on they keep waiting.
fn land(
    conn: &Connection,
    key: &str,
    albums: &[String],
    holders: &[Holder],
    whole: bool,
    at_ms: i64,
) -> rusqlite::Result<()> {
    if albums.is_empty() || holders.is_empty() {
        return Ok(());
    }
    holdings::land(conn, albums, holders, at_ms)?;
    if whole {
        conn.prepare_cached(sql::END_WAITS.text())?
            .execute(params![key])?;
    }
    Ok(())
}

/// Land the copy the library shows for `group` for `holders` waiting on `key`
/// and end their waits.
fn land_copy(
    conn: &Connection,
    key: &str,
    group: &str,
    holders: &[Holder],
    at_ms: i64,
) -> rusqlite::Result<()> {
    let group = group.trim();
    if group.is_empty() || holders.is_empty() {
        return Ok(());
    }
    let copy = copy_for_group(conn, group)?.map(|copy| copy.album_id);
    land(conn, key, copy.as_slice(), holders, true, at_ms)
}

/// The library holds what `key` asks for: the copy of album
/// `release_group_mbid` it shows lands for everyone waiting.
pub(crate) fn land_library_copy(
    conn: &Connection,
    key: &str,
    release_group_mbid: &str,
    at_ms: i64,
) -> rusqlite::Result<()> {
    let group = release_group_mbid.trim();
    if group.is_empty() {
        return Ok(());
    }
    let holders = waiting(conn, key)?;
    land_copy(conn, key, group, &holders, at_ms)
}

/// The server holds what `key` asks for on album `album`: it lands for
/// everyone waiting, and their waits end.
pub(crate) fn land_held(
    conn: &Connection,
    key: &str,
    album: &str,
    at_ms: i64,
) -> rusqlite::Result<()> {
    let holders = waiting(conn, key)?;
    land(conn, key, &[album.to_owned()], &holders, true, at_ms)
}

/// Who a held import at `at_ms` is for: the person who pressed it
/// (`presser`, with whether they are an admin; none for the held loop's
/// retry), an upload's `owner` as of when they uploaded it, and everyone
/// waiting for what download `task` fetches. A download's own owner is
/// not asked: an upgrade has one, and lands nobody. An admin's press
/// approves everyone's add.
pub(crate) async fn held_import_holders(
    journal: &Journal,
    presser: Option<(&str, bool)>,
    owner: Option<(&str, i64)>,
    task: Option<&TaskRow>,
    at_ms: i64,
) -> Result<Vec<Holder>, StoreError> {
    let mut found = match task.and_then(TaskRow::request_key) {
        Some(key) => {
            journal
                .read("held.holders", move |store| {
                    Ok(waiting(store.conn(), &key)?)
                })
                .await?
        }
        None => Vec::new(),
    };
    let pressed = presser.map(|(user_id, _)| (user_id, at_ms));
    for (user_id, asked_at) in owner.into_iter().chain(pressed) {
        match found.iter_mut().find(|holder| holder.user_id == user_id) {
            Some(holder) => holder.asked_at = holder.asked_at.max(asked_at),
            None => found.push(Holder {
                user_id: user_id.to_owned(),
                approval: false,
                asked_at,
            }),
        }
    }
    if presser.is_some_and(|(_, admin)| admin) {
        for holder in &mut found {
            holder.approval = true;
        }
    }
    Ok(found)
}

/// The rows one task's settle moved.
#[derive(Debug, Default)]
pub(crate) struct TaskSettled {
    /// The rows that reached the library.
    pub(crate) fulfilled: Vec<Fulfilled>,
    /// The stored keys of the rows that failed.
    pub(crate) failed: Vec<String>,
}

/// Settle the request that follows `task`, which just settled as
/// `outcome`: a live row takes the task's result, and a completed task also
/// imports a failed or incomplete row (a retry that served it) and one
/// mid-cancel (the download won the race). A row waiting for approval or
/// already final stays as it is. A completed album also fulfils its
/// wanted watch, and a row this cancels ends as any cancelled one does.
/// Whatever the outcome, the albums the task placed files on land for
/// whoever waits; a completed task that placed none, because the library
/// held everything already, lands the library's copy. Answers the rows
/// that reached the library and the rows that failed.
pub(crate) fn on_task_settled(
    conn: &Connection,
    task: &SettledTask<'_>,
    outcome: TaskStatus,
    at_ms: i64,
) -> rusqlite::Result<TaskSettled> {
    let Some((status, finished_too)) = settled_status(outcome) else {
        return Ok(TaskSettled::default());
    };
    let stamp = (status != RequestStatus::Incomplete).then_some(at_ms);
    let rows = fulfilled_rows(
        conn.prepare_cached(sql::SETTLE_TASK_ROWS.text())?,
        params![task.id, status, stamp, finished_too],
    )?;
    let completed = outcome == TaskStatus::Completed;
    if let Some(key) = task.request_key() {
        let holders = waiting(conn, &key)?;
        if !holders.is_empty() {
            let placed: Vec<String> = conn
                .prepare_cached(sql::TASK_PLACED_ALBUMS.text())?
                .query_map(params![task.id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if completed && placed.is_empty() {
                land_copy(conn, &key, task.release_group_mbid, &holders, at_ms)?;
            } else {
                land(conn, &key, &placed, &holders, completed, at_ms)?;
            }
        }
        if outcome == TaskStatus::Cancelled && !rows.is_empty() {
            waits::end_request(conn, &key)?;
        }
    }
    if outcome == TaskStatus::Failed {
        let failed = rows.into_iter().map(|row| row.stored_key).collect();
        return Ok(TaskSettled {
            failed,
            ..TaskSettled::default()
        });
    }
    if !completed {
        return Ok(TaskSettled::default());
    }
    if task.download_type == "album" && !task.release_group_mbid.is_empty() {
        conn.prepare_cached(sql::FULFIL_WATCH.text())?
            .execute(params![task.release_group_mbid, "imported", at_ms])?;
    }
    Ok(TaskSettled {
        fulfilled: rows,
        failed: Vec::new(),
    })
}

/// The library now holds album `release_group_mbid`: its open, waiting or
/// failed request is imported and its wanted watch fulfilled with
/// `watch_outcome`, whether or not a request moved. A cancelled, rejected
/// or mid-cancel request stays as it is. The copy the library shows lands
/// for everyone waiting for the album. Answers the rows that moved.
pub(crate) fn on_album_in_library(
    conn: &Connection,
    release_group_mbid: &str,
    watch_outcome: WatchOutcome,
    at_ms: i64,
) -> rusqlite::Result<Vec<Fulfilled>> {
    let key = release_group_mbid.trim().to_lowercase();
    let rows = fulfilled_rows(
        conn.prepare_cached(sql::SETTLE_ALBUM_ROW.text())?,
        params![key, at_ms],
    )?;
    land_library_copy(conn, &key, &key, at_ms)?;
    conn.prepare_cached(sql::FULFIL_WATCH.text())?
        .execute(params![key, watch_outcome, at_ms])?;
    Ok(rows)
}

/// The task a row being linked to `task_id` should follow: the newest
/// retry of it when it already failed and was retried before the link
/// landed, else `task_id` itself.
pub(crate) fn retry_head(conn: &Connection, task_id: &str) -> rusqlite::Result<String> {
    let head: Option<String> = conn
        .prepare_cached(sql::RETRY_HEAD.text())?
        .query_row(params![task_id], |row| row.get(0))
        .optional()?;
    Ok(head.unwrap_or_else(|| task_id.to_owned()))
}

/// Point every request that followed `from` at its retry `to`: the row
/// reads downloading again, and the retry records which request it serves.
/// Rows a person decided, waiting for approval or mid-cancel stay put, and
/// a cancelled row moves only when a person retried the stopped download.
pub(crate) fn relink(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    let keys: Vec<String> = conn
        .prepare_cached(sql::RELINK_ROWS.text())?
        .query_map(params![from, to], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if let Some(key) = keys.last() {
        conn.prepare_cached(sql::MARK_TASK_REQUEST.text())?
            .execute(params![to, key])?;
    }
    Ok(())
}

/// Clear any stored release pin on request rows linked to `task_id` after a
/// retry drops its edition pin.
pub(crate) fn clear_request_release(conn: &Connection, task_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::CLEAR_REQUEST_RELEASE_FOR_TASK.text())?
        .execute(params![task_id])?;
    Ok(())
}

/// Tell plugins and the flow log once per request that reached the
/// library. Called only after the settling transaction committed.
pub fn announce_fulfilled(ticks: &dyn TickSink, fulfilled: Vec<Fulfilled>, now: i64) {
    for row in fulfilled {
        ticks.emit(
            "request_fulfilled",
            &format!("request {} imported", row.key),
            now,
        );
        ticks.announce(FlowEvent::RequestFulfilled {
            request_id: row.key,
            user_id: row.user_id.unwrap_or_default(),
            release_group_mbid: row.release_group_mbid,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::ledger::can_request_transition;
    use super::*;

    /// Statuses a row may hold when a settle or link touches it, as the
    /// statements list them.
    const LIVE: [RequestStatus; 3] = [
        RequestStatus::Pending,
        RequestStatus::Queued,
        RequestStatus::Downloading,
    ];

    // Every move the statements make is one the transition table allows.
    #[test]
    fn every_settle_and_link_is_a_legal_move() {
        for outcome in TaskStatus::ALL {
            let Some((to, finished_too)) = settled_status(outcome) else {
                continue;
            };
            let mut from = LIVE.to_vec();
            if finished_too {
                from.extend([
                    RequestStatus::Failed,
                    RequestStatus::Incomplete,
                    RequestStatus::Cancelling,
                ]);
            }
            for from in from {
                assert!(
                    from == to || can_request_transition(from, to),
                    "{from} -> {to}"
                );
            }
        }
        for from in [
            RequestStatus::Pending,
            RequestStatus::Queued,
            RequestStatus::Downloading,
            RequestStatus::AwaitingApproval,
            RequestStatus::Failed,
            RequestStatus::Incomplete,
        ] {
            assert!(
                can_request_transition(from, RequestStatus::Imported),
                "{from} -> imported"
            );
        }
        for from in [
            RequestStatus::Pending,
            RequestStatus::Queued,
            RequestStatus::Failed,
            RequestStatus::Incomplete,
            RequestStatus::Cancelled,
        ] {
            assert!(
                can_request_transition(from, RequestStatus::Downloading),
                "{from} -> downloading"
            );
        }
    }
}
