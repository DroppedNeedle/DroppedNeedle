//! The one place a request follows its download.
//!
//! A request's status moves inside the transaction that settles what it
//! waits for: the journal write that finishes its task, or the write that
//! records its album reaching the library. Requests that reach the
//! library come back as [`Fulfilled`] and are announced once, after that
//! transaction commits ([`announce_fulfilled`]). A repeated settle finds
//! the rows already moved and announces nothing.
//!
//! The same writes land what arrived in the libraries of the people who
//! wait for it ([`super::waits`], [`droppedneedle_library::holdings::land`]).
//! Once it has landed whole, or the library holds it already, the waits
//! end. A partial landing and a held import land people too but keep the
//! waits, so a retry that puts the rest on another album row still reaches
//! them; landing again never undoes a newer Remove. An upgrade or an
//! edition fill asks for nobody but someone who has a part of the album and
//! presses for the rest, so background work never undoes one either.

use droppedneedle_library::edition::coverage::{CopyCoverage, judge_copy};
use droppedneedle_library::holdings::{self, AskedLanded, Holder, Placed, Wants};
use droppedneedle_library::identity::reads::{
    copy_for_group, group_owned, recording_album, recording_tracks,
};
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
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
};

/// A request that reached the library (or moved in `SETTLE_TASK_ROWS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fulfilled {
    /// The request's MBID (the release group for albums).
    pub key: String,
    /// Whether this request is for an album or a single track.
    pub kind: RequestKind,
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
            let parsed_kind = RequestKind::parse(&kind).unwrap_or(RequestKind::Album);
            let release_group_mbid = match parsed_kind {
                RequestKind::Album => key.clone(),
                RequestKind::Track => track_group.unwrap_or_default(),
            };
            Ok(Fulfilled {
                key,
                kind: parsed_kind,
                user_id,
                release_group_mbid,
            })
        })?
        .collect()
}

/// The recording a song's stored key names; `None` for an album's key and a
/// pick's.
fn song_of(key: &str) -> Option<&str> {
    key.strip_prefix("track:")
}

/// Someone waiting for a key, and the album they held a part of while it is
/// being replaced: only that part comes back to them.
struct Waiting {
    holder: Holder,
    carried_from: Option<String>,
}

/// Everyone waiting for `key`: a song's key asks for that song, any other
/// for the whole album.
fn waiting(conn: &Connection, key: &str) -> rusqlite::Result<Vec<Waiting>> {
    let wants = if song_of(key).is_some() {
        Wants::Songs
    } else {
        Wants::Album
    };
    conn.prepare_cached(sql::WAITS.text())?
        .query_map(params![key], sql::WaitRow::read)?
        .map(|row| {
            row.map(|row| Waiting {
                holder: Holder {
                    user_id: row.user_id,
                    approval: row.approved,
                    asked_at: row.asked_at,
                    wants: if row.carried_from.is_some() {
                        Wants::Songs
                    } else {
                        wants
                    },
                    pressed_at: row.pressed_at,
                },
                carried_from: row.carried_from,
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

/// Whether a request row's origin represents a user-facing ask (excluding
/// automatic background follow, upgrade, and edition work).
pub(crate) fn is_user_origin(origin: &str) -> bool {
    !matches!(origin, "follow" | "upgrade" | "edition")
}

/// Non-dismissed requesters (primary owner and co-requesters) of stored request `stored_key`.
pub(crate) fn active_requesters(
    conn: &Connection,
    stored_key: &str,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(sql::ACTIVE_REQUESTERS.text())?
        .query_map(params![stored_key], |row| row.get(0))?
        .collect()
}

/// Append `approval_waiting` alerts for restricted users whose library received
/// newly `asked` rows (`changed > 0`).
pub(crate) fn push_asked_events(
    out: &mut Vec<NotificationEvent>,
    asked: Vec<AskedLanded>,
    scope_key: &str,
    at_ms: i64,
    notify_mask: u32,
) {
    if (notify_mask & NotificationEventKind::ApprovalWaiting.bit()) == 0 {
        return;
    }
    for entry in asked {
        out.push(NotificationEvent {
            kind: NotificationEventKind::ApprovalWaiting,
            audience: NotificationAudience::Admins,
            dedupe_key: format!(
                "approval_waiting:land:{scope_key}:{}:{at_ms}",
                entry.user_id
            ),
            payload: NotificationPayload {
                subject: Some("library_add".to_owned()),
                requester_name: entry.requester_name,
                count: Some(u32::try_from(entry.count).unwrap_or(u32::MAX)),
                request_kind: entry.songs.then(|| "track".to_owned()),
                ..Default::default()
            },
        });
    }
}

/// Append `request_ready` events for settled rows whose origin is user-facing
/// and whose requesters now see what landed.
fn push_ready_events(
    conn: &Connection,
    rows: &[Fulfilled],
    landed: &[Placed],
    dedupe_scope: &str,
    out: &mut Vec<NotificationEvent>,
    notify_mask: u32,
) -> rusqlite::Result<()> {
    if (notify_mask & NotificationEventKind::RequestReady.bit()) == 0 || rows.is_empty() {
        return Ok(());
    }
    let mut info_stmt = conn.prepare_cached(sql::REQUEST_NOTIFY_INFO.text())?;
    for row in rows {
        let stored = row_key(row.kind, &row.key);
        let Some(info) = info_stmt
            .query_row(params![&stored], sql::RequestNotifyInfo::read)
            .optional()?
        else {
            continue;
        };
        if !is_user_origin(&info.origin) {
            continue;
        }
        let mut recipients = Vec::new();
        for user_id in active_requesters(conn, &stored)? {
            if holdings::user_sees_landed(conn, &user_id, landed)? {
                recipients.push(user_id);
            }
        }
        if recipients.is_empty() {
            continue;
        }
        out.push(NotificationEvent {
            kind: NotificationEventKind::RequestReady,
            audience: NotificationAudience::Users(recipients),
            dedupe_key: format!("request_ready:{dedupe_scope}:{stored}"),
            payload: NotificationPayload {
                artist: Some(info.artist_name),
                title: Some(info.album_title),
                track_title: info.track_title,
                release_group_mbid: (!row.release_group_mbid.is_empty())
                    .then(|| row.release_group_mbid.clone()),
                request_kind: Some(info.request_kind),
                ..Default::default()
            },
        });
    }
    Ok(())
}

/// Append `request_failed` events only for rows that `SETTLE_TASK_ROWS` just
/// transitioned into `'failed'` on a terminal download failure.
fn push_failed_events(
    conn: &Connection,
    rows: &[Fulfilled],
    task: &SettledTask<'_>,
    reason: Option<&str>,
    out: &mut Vec<NotificationEvent>,
    notify_mask: u32,
) -> rusqlite::Result<()> {
    if (notify_mask & NotificationEventKind::RequestFailed.bit()) == 0 || rows.is_empty() {
        return Ok(());
    }
    let mut info_stmt = conn.prepare_cached(sql::REQUEST_NOTIFY_INFO.text())?;
    for row in rows {
        let stored = row_key(row.kind, &row.key);
        let Some(info) = info_stmt
            .query_row(params![&stored], sql::RequestNotifyInfo::read)
            .optional()?
        else {
            continue;
        };
        if !is_user_origin(&info.origin) {
            continue;
        }
        let recipients = active_requesters(conn, &stored)?;
        if recipients.is_empty() {
            continue;
        }
        out.push(NotificationEvent {
            kind: NotificationEventKind::RequestFailed,
            audience: NotificationAudience::Users(recipients),
            dedupe_key: format!("request_failed:task:{}:{stored}", task.id),
            payload: NotificationPayload {
                artist: Some(info.artist_name),
                title: Some(info.album_title),
                track_title: info.track_title,
                release_group_mbid: info.track_release_group_mbid.or_else(|| {
                    (!task.release_group_mbid.is_empty())
                        .then(|| task.release_group_mbid.to_owned())
                }),
                request_kind: Some(info.request_kind),
                reason: reason.map(str::to_owned),
                ..Default::default()
            },
        });
    }
    Ok(())
}

/// Fulfil active (`state = 'watching'`) wanted watches for `group` and emit
/// `wanted_arrived` for each watch that transitioned out of `'watching'`.
fn fulfil_watch_and_notify(
    conn: &Connection,
    group: &str,
    outcome: impl rusqlite::ToSql,
    at_ms: i64,
    out: &mut Vec<NotificationEvent>,
    notify_mask: u32,
) -> rusqlite::Result<()> {
    let watches: Vec<sql::FulfilledWatch> = conn
        .prepare_cached(sql::FULFIL_WATCH.text())?
        .query_map(params![group, outcome, at_ms], sql::FulfilledWatch::read)?
        .collect::<rusqlite::Result<_>>()?;
    if (notify_mask & NotificationEventKind::WantedArrived.bit()) == 0 {
        return Ok(());
    }
    for watch in watches {
        out.push(NotificationEvent {
            kind: NotificationEventKind::WantedArrived,
            audience: NotificationAudience::Users(vec![watch.user_id.clone()]),
            dedupe_key: format!(
                "wanted_arrived:{}:{}",
                watch.release_group_mbid_lower, watch.user_id
            ),
            payload: NotificationPayload {
                artist: Some(watch.artist_name),
                title: Some(watch.album_title),
                release_group_mbid: Some(watch.release_group_mbid_lower),
                ..Default::default()
            },
        });
    }
    Ok(())
}

/// Land `placed` for `holders` waiting on `key`. With `whole` their waits
/// end here; with nothing to land they keep waiting.
fn land(
    conn: &Connection,
    key: &str,
    placed: &[Placed],
    holders: &[Waiting],
    whole: bool,
    at_ms: i64,
) -> rusqlite::Result<Vec<AskedLanded>> {
    if placed.is_empty() || holders.is_empty() {
        return Ok(Vec::new());
    }
    let mut plain = Vec::with_capacity(holders.len());
    let mut asked = Vec::new();
    for Waiting {
        holder,
        carried_from,
    } in holders
    {
        match carried_from {
            None => plain.push(holder.clone()),
            Some(from) => {
                let theirs = holdings::same_songs(conn, &holder.user_id, from, placed)?;
                asked.extend(holdings::land(
                    conn,
                    &theirs,
                    std::slice::from_ref(holder),
                    at_ms,
                )?);
            }
        }
    }
    asked.extend(holdings::land(conn, placed, &plain, at_ms)?);
    if whole {
        conn.prepare_cached(sql::END_WAITS.text())?
            .execute(params![key])?;
    }
    Ok(asked)
}

/// What the library holds of `key` on album `album`: the whole album, or the
/// song the key names.
fn held_on(conn: &Connection, key: &str, album: &str) -> rusqlite::Result<Vec<Placed>> {
    let tracks = match song_of(key) {
        Some(recording) => {
            let tracks = recording_tracks(conn, recording, album)?;
            if tracks.is_empty() {
                return Ok(Vec::new());
            }
            tracks
        }
        None => holdings::album_songs(conn, album)?,
    };
    Ok(vec![Placed {
        album: album.to_owned(),
        tracks,
    }])
}

/// Land the copy the library shows for `group` for `holders` waiting on `key`
/// and end their waits. A song lands from that copy, else from the album that
/// holds it; one the library cannot name keeps its waits.
/// Answers what landed and any newly `asked` holders.
fn land_copy(
    conn: &Connection,
    key: &str,
    group: &str,
    holders: &[Waiting],
    at_ms: i64,
) -> rusqlite::Result<(Vec<Placed>, Vec<AskedLanded>)> {
    let group = group.trim();
    let mut placed = Vec::new();
    if !group.is_empty()
        && let Some(copy) = copy_for_group(conn, group)?
    {
        placed = held_on(conn, key, &copy.album_id)?;
    }
    if placed.is_empty()
        && let Some(recording) = song_of(key)
        && let Some(album) = recording_album(conn, recording)?
    {
        placed = held_on(conn, key, &album)?;
    }
    let asked = land(conn, key, &placed, holders, true, at_ms)?;
    Ok((placed, asked))
}

/// Whether the library's copy of album `group` proves short of its edition,
/// as one holding only songs someone asked for: it does not answer an ask
/// for the album.
pub(crate) fn copy_is_short(conn: &Connection, group: &str) -> rusqlite::Result<bool> {
    let Some(copy) = copy_for_group(conn, &group.trim().to_lowercase())? else {
        return Ok(false);
    };
    Ok(matches!(
        judge_copy(conn, &copy.album_id)?,
        CopyCoverage::Missing(_)
    ))
}

/// Whether the library answers an ask for album `group`: it holds a copy, and
/// not one proven short of its edition. A copy the ask's own download left
/// short counts, as a person finishes that one from the album page.
pub(crate) fn answers_album_ask(conn: &Connection, group: &str) -> rusqlite::Result<bool> {
    let group = group.trim();
    if !group_owned(conn, group)? {
        return Ok(false);
    }
    if !copy_is_short(conn, group)? {
        return Ok(true);
    }
    let status: Option<RequestStatus> = conn
        .prepare_cached(sql::ROW_STATUS.text())?
        .query_row(params![group.to_lowercase()], |row| row.get(0))
        .optional()?;
    Ok(status == Some(RequestStatus::Incomplete))
}

/// The library holds what `key` asks for: the copy of album
/// `release_group_mbid` it shows lands for everyone waiting.
pub(crate) fn land_library_copy(
    conn: &Connection,
    key: &str,
    release_group_mbid: &str,
    at_ms: i64,
) -> rusqlite::Result<(Vec<Placed>, Vec<AskedLanded>)> {
    let group = release_group_mbid.trim();
    if group.is_empty() {
        return Ok((Vec::new(), Vec::new()));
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
) -> rusqlite::Result<Vec<AskedLanded>> {
    let holders = waiting(conn, key)?;
    let placed = held_on(conn, key, album)?;
    land(conn, key, &placed, &holders, true, at_ms)
}

/// Who a held import at `at_ms` is for: the person who pressed it
/// (`presser`, with whether they are an admin; none for the held loop's
/// retry), an upload's `owner` as of when they uploaded it, and everyone
/// waiting for what download `task` fetches, but someone whose part of an
/// album is being replaced: that comes when the download settles. A
/// download's own owner is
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
                    Ok(waiting(store.conn(), &key)?
                        .into_iter()
                        .filter(|waiting| waiting.carried_from.is_none())
                        .map(|waiting| waiting.holder)
                        .collect())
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
                // The files placed, not all of an album others fill.
                wants: Wants::Songs,
                pressed_at: None,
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

/// Settle the request that follows `task`, which just settled as
/// `outcome`: a live row takes the task's result, and a completed task also
/// imports a failed or incomplete row (a retry that served it) and one
/// mid-cancel (the download won the race). A row waiting for approval or
/// already final stays as it is. A completed album also fulfils its
/// wanted watch, and a row this cancels ends as any cancelled one does.
/// Whatever the outcome, the albums the task placed files on land for
/// whoever waits; a completed task that placed none, because the library
/// held everything already, lands the library's copy. Answers the rows
/// that reached the library.
pub(crate) fn on_task_settled(
    conn: &Connection,
    task: &SettledTask<'_>,
    outcome: TaskStatus,
    at_ms: i64,
    terminal_failure_reason: Option<Option<&str>>,
    out_events: &mut Vec<NotificationEvent>,
    notify_mask: u32,
) -> rusqlite::Result<Vec<Fulfilled>> {
    let Some((status, finished_too)) = settled_status(outcome) else {
        return Ok(Vec::new());
    };
    let stamp = (status != RequestStatus::Incomplete).then_some(at_ms);
    let rows = fulfilled_rows(
        conn.prepare_cached(sql::SETTLE_TASK_ROWS.text())?,
        params![task.id, status, stamp, finished_too],
    )?;
    let completed = outcome == TaskStatus::Completed;
    let mut landed = Vec::new();
    if let Some(key) = task.request_key() {
        let holders = waiting(conn, &key)?;
        if completed || !holders.is_empty() {
            let placed = Placed::group(
                conn.prepare_cached(sql::TASK_PLACED.text())?
                    .query_map(params![task.id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<(String, String)>>>()?,
            );
            if completed && placed.is_empty() {
                let (copy, asked) =
                    land_copy(conn, &key, task.release_group_mbid, &holders, at_ms)?;
                landed = copy;
                push_asked_events(out_events, asked, &key, at_ms, notify_mask);
            } else {
                let asked = land(conn, &key, &placed, &holders, completed, at_ms)?;
                landed = placed;
                push_asked_events(out_events, asked, &key, at_ms, notify_mask);
            }
        }
        if outcome == TaskStatus::Cancelled && !rows.is_empty() {
            waits::end_request(conn, &key)?;
        }
    }
    if !completed {
        if outcome == TaskStatus::Failed
            && let Some(reason) = terminal_failure_reason
        {
            push_failed_events(conn, &rows, task, reason, out_events, notify_mask)?;
        }
        return Ok(Vec::new());
    }
    push_ready_events(
        conn,
        &rows,
        &landed,
        &format!("task:{}", task.id),
        out_events,
        notify_mask,
    )?;
    if task.download_type == "album" && !task.release_group_mbid.is_empty() {
        fulfil_watch_and_notify(
            conn,
            task.release_group_mbid,
            "imported",
            at_ms,
            out_events,
            notify_mask,
        )?;
    }
    Ok(rows)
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
    notify_ready: bool,
    out_events: &mut Vec<NotificationEvent>,
    notify_mask: u32,
) -> rusqlite::Result<Vec<Fulfilled>> {
    let key = release_group_mbid.trim().to_lowercase();
    let rows = fulfilled_rows(
        conn.prepare_cached(sql::SETTLE_ALBUM_ROW.text())?,
        params![key, at_ms],
    )?;
    let (landed, asked) = land_library_copy(conn, &key, &key, at_ms)?;
    push_asked_events(out_events, asked, &key, at_ms, notify_mask);
    if notify_ready {
        push_ready_events(conn, &rows, &landed, "lib", out_events, notify_mask)?;
    }
    fulfil_watch_and_notify(conn, &key, watch_outcome, at_ms, out_events, notify_mask)?;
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
