//! The request ledger: `request_history`, its requesters, and dismissals.
//!
//! [`RequestStore`] owns reads, inserts, waiting-queue admission, and requester
//! attachment in this module; status transitions, task linking, library
//! settlement, generation-CAS claims, cancellations, dismissals, and pruning
//! live in [`transitions`].

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Params, Transaction, params, params_from_iter};

use super::super::error::RequestsError;
use super::super::ledger::{
    BeginOutcome, QuotaGate, QuotaRefusal, RequestRecord, RequestStatus, Requester,
};
use super::super::models::RequestKind;
use super::super::sql;
use super::super::waits;
use super::{lane_error, ms_from_secs, read, secs_from_ms, unknown_value};
use crate::db::{AcquireDb, to_i64, to_u64};
use crate::dispatch::DispatchOrigin;
use crate::follows::FollowAsk;
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
};
use droppedneedle_auth::Principal;
use droppedneedle_catalog::discover::record::MadeFrom;
use droppedneedle_kernel::db::statement::ListLen;

mod transitions;

droppedneedle_kernel::sql_choice! {
    /// The history list's sort.
    pub(crate) enum HistoryOrder {
        /// Newest ask first.
        Newest,
        /// Oldest ask first.
        Oldest,
        /// By status, newest first within one.
        Status,
    }
}

impl HistoryOrder {
    /// The sort a history request names; anything else is newest first.
    fn from_param(sort: &str) -> Self {
        match sort {
            "oldest" => Self::Oldest,
            "status" => Self::Status,
            _ => Self::Newest,
        }
    }
}

/// Most ids bound into one `IN (...)` list.
const MAX_BINDS: usize = 500;

/// Ledger key for one row.
pub(crate) fn row_key(kind: RequestKind, key: &str) -> String {
    let lower = key.trim().to_lowercase();
    match kind {
        RequestKind::Album => lower,
        RequestKind::Track => format!("track:{lower}"),
    }
}

/// The bare MBID of a ledger key.
fn bare_key(stored: &str) -> String {
    stored.strip_prefix("track:").unwrap_or(stored).to_owned()
}

/// Decode one record selected by `RECORD_SELECT` (requesters attach
/// later). A kind, status or origin outside its set fails the read.
fn record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RequestRecord> {
    let stored: String = row.get(0)?;
    let origin: String = row.get(22)?;
    let origin = DispatchOrigin::parse(&origin)
        .ok_or_else(|| unknown_value(22, "request_history.origin", &origin))?;
    Ok(RequestRecord {
        direct_at: row.get(23)?,
        origin,
        key: bare_key(&stored),
        kind: row.get(1)?,
        status: row.get(2)?,
        artist_name: row.get(3)?,
        album_title: row.get(4)?,
        artist_mbid: row.get(5)?,
        year: row
            .get::<_, Option<i64>>(6)?
            .and_then(|year| i32::try_from(year).ok()),
        release_mbid: row.get(7)?,
        track_title: row.get(8)?,
        duration_seconds: row.get(9)?,
        track_release_group_mbid: row.get(10)?,
        user_id: row.get(11)?,
        requested_by_name: row.get(12)?,
        requesters: Vec::new(),
        requested_at: secs_from_ms(row.get(13)?),
        completed_at: row.get::<_, Option<i64>>(14)?.map(secs_from_ms),
        task_id: row.get(15)?,
        generation: to_u64(row.get(16)?),
        dispatch_authorized: row.get::<_, i64>(17)? != 0,
        monitor_artist: row.get::<_, i64>(18)? != 0,
        auto_download_artist: row.get::<_, i64>(19)? != 0,
        reviewed_by_name: row.get(20)?,
        reviewed_at: row.get::<_, Option<i64>>(21)?.map(secs_from_ms),
        scheduled_for: row.get(24)?,
    })
}

/// One full record inside a write transaction, listeners included.
pub(super) fn load_record_tx(
    tx: &Transaction,
    stored: &str,
) -> rusqlite::Result<Option<RequestRecord>> {
    let Some(mut record) = tx
        .query_row(sql::RECORD_BY_KEY.text(), params![stored], record_from_row)
        .optional()?
    else {
        return Ok(None);
    };
    let mut statement = tx.prepare_cached(sql::ROW_LISTENERS.text())?;
    let rows = statement.query_map(params![stored], |row| {
        Ok(Requester {
            user_id: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    for requester in rows {
        let requester = requester?;
        if record.user_id.as_deref() != Some(requester.user_id.as_str()) {
            record.requesters.push(requester);
        }
    }
    Ok(Some(record))
}

/// Asks one listener made since `since`, on a pooled read or inside a write.
/// A row still waiting for quota room has used none yet.
fn count_asks_on(conn: &Connection, user_id: &str, since: u64) -> rusqlite::Result<u32> {
    let count: i64 = conn.query_row(
        sql::COUNT_ASKS.text(),
        params![user_id, ms_from_secs(since)],
        |row| row.get(0),
    )?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Asks one listener made since `since`, inside a write transaction.
fn count_asks_tx(tx: &Transaction, user_id: &str, since: u64) -> rusqlite::Result<u32> {
    count_asks_on(tx, user_id, since)
}

/// Whether `owner` may make one more ask at `now` under `gate`.
fn has_room(
    tx: &Transaction,
    owner: &str,
    gate: Option<&QuotaGate>,
    now: u64,
) -> rusqlite::Result<bool> {
    let Some(gate) = gate.filter(|gate| gate.limit > 0) else {
        return Ok(true);
    };
    let since = now.saturating_sub(u64::from(gate.window_days.max(1)) * 86_400);
    let used = count_asks_tx(tx, owner, since)?;
    Ok(used.saturating_add(gate.new_requests) <= gate.limit)
}

/// The refusal `gate` gives `owner`'s asks at `now`, counted once before
/// any row of the write.
pub(super) fn gate_refusal(
    tx: &Transaction,
    owner: &str,
    gate: Option<QuotaGate>,
    now: u64,
) -> rusqlite::Result<Option<QuotaRefusal>> {
    let Some(gate) = gate.filter(|gate| gate.limit > 0) else {
        return Ok(None);
    };
    let since = now.saturating_sub(u64::from(gate.window_days.max(1)) * 86_400);
    let used = count_asks_tx(tx, owner, since)?;
    Ok(
        (used.saturating_add(gate.new_requests) > gate.limit).then_some(QuotaRefusal {
            used,
            limit: gate.limit,
            window_days: gate.window_days,
        }),
    )
}

/// Whether one user owns or listens to a row, inside a write transaction.
fn is_member_tx(tx: &Transaction, stored: &str, user_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(sql::IS_MEMBER.text(), params![stored, user_id], |row| {
        row.get(0)
    })
}

/// Claim one generation for a record inside a write transaction. A
/// live or cancelling row wins over the
/// newcomer; a terminal row is replaced, and its listeners and dismissals
/// go with it. People who were waiting on the old row keep waiting, and
/// the new owner waits too, approved when their ask needs no admin.
pub(super) fn begin_tx(
    tx: &Transaction,
    mut record: RequestRecord,
    made_from: Option<MadeFrom>,
) -> rusqlite::Result<BeginOutcome> {
    let stored = row_key(record.kind, &record.key);
    let existing: Option<(RequestStatus, i64)> = tx
        .query_row(sql::ROW_STATE.text(), params![stored], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    if let Some((status, _)) = &existing
        && (status.is_active() || *status == RequestStatus::Cancelling)
    {
        let current = load_record_tx(tx, &stored)?;
        return Ok(match current {
            Some(current) => BeginOutcome::Existing(current),
            None => BeginOutcome::Existing(record),
        });
    }
    let generation = existing
        .as_ref()
        .map_or(1, |(_, generation)| generation.saturating_add(1));
    record.generation = to_u64(generation);
    record.requesters.clear();
    if existing.is_some() {
        tx.execute(sql::DELETE_ROW.text(), params![stored])?;
    }
    // A cancel or a rejection stopped the album's watch; a new ask is a new
    // intent, so the watch arms again.
    if record.kind == RequestKind::Album
        && existing.as_ref().is_some_and(|(status, _)| {
            matches!(status, RequestStatus::Cancelled | RequestStatus::Rejected)
        })
    {
        rearm_stopped_watch(tx, &stored, &record)?;
    }
    tx.execute(
        sql::INSERT_ROW.text(),
        params![
            stored,
            record.key,
            record.artist_name,
            record.album_title,
            record.artist_mbid,
            record.year,
            ms_from_secs(record.requested_at),
            record.completed_at.map(ms_from_secs),
            record.status,
            record.monitor_artist,
            record.auto_download_artist,
            record.user_id,
            record.requested_by_name,
            record.reviewed_by_name,
            record.reviewed_at.map(ms_from_secs),
            record.task_id,
            record.release_mbid,
            record.kind,
            record.track_title,
            record.duration_seconds,
            record.track_release_group_mbid,
            record.dispatch_authorized,
            generation,
            record.origin.as_str(),
            record.scheduled_for,
        ],
    )?;
    if let Some(at) = record.direct_at {
        tx.execute(sql::MARK_DIRECT_TRACK.text(), params![stored, at])?;
    }
    if let Some(owner) = &record.user_id {
        tx.execute(
            sql::INSERT_OWNER.text(),
            params![
                owner,
                stored,
                ms_from_secs(record.requested_at),
                record.requested_by_name,
                made_from
            ],
        )?;
        waits::request(
            tx,
            &stored,
            owner,
            record.dispatch_authorized,
            ms_from_secs(record.requested_at),
        )?;
    }
    Ok(BeginOutcome::Won(record))
}

/// Arm album `stored`'s stopped watch again for `record`'s ask: it
/// watches for the new owner, first checked one recheck interval out, as
/// a new watch is, so it does not search while the ask's own download
/// starts.
fn rearm_stopped_watch(
    tx: &Transaction,
    stored: &str,
    record: &RequestRecord,
) -> rusqlite::Result<()> {
    let date: Option<Option<String>> = tx
        .query_row(sql::STOPPED_WATCH_DATE.text(), params![stored], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(date) = date else {
        return Ok(());
    };
    let now = record.requested_at;
    let interval = crate::flows::loops::interval_seconds(
        date.as_deref(),
        0,
        i64::try_from(now).unwrap_or(i64::MAX),
    );
    let due = now.saturating_add(u64::try_from(interval).unwrap_or(0));
    tx.execute(
        sql::REARM_STOPPED_WATCH.text(),
        params![stored, ms_from_secs(now), ms_from_secs(due), record.user_id],
    )?;
    Ok(())
}

/// Attach a listener to a live row, with where they asked when known; they
/// wait for it from now, `approved` when an admin's grant covers their
/// join. Terminal and cancelling rows refuse; the generation is untouched.
pub(super) fn attach_tx(
    tx: &Transaction,
    stored: &str,
    user_id: &str,
    name: Option<&str>,
    now: u64,
    made_from: Option<MadeFrom>,
    approved: bool,
) -> rusqlite::Result<bool> {
    let status: Option<RequestStatus> = tx
        .query_row(sql::ROW_STATUS.text(), params![stored], |row| row.get(0))
        .optional()?;
    if !status.is_some_and(RequestStatus::is_active) {
        return Ok(false);
    }
    tx.execute(
        sql::ATTACH_LISTENER.text(),
        params![user_id, stored, ms_from_secs(now), name, made_from],
    )?;
    waits::request(tx, stored, user_id, approved, ms_from_secs(now))?;
    Ok(true)
}

/// Optional generation guard as SQL: NULL matches any generation.
fn guard(expected: Option<u64>) -> Option<i64> {
    expected.map(to_i64)
}

/// Run one record statement and attach listeners to every row, on one
/// connection so the rows and their listeners agree.
fn read_records(
    conn: &Connection,
    text: &str,
    values: impl Params,
) -> rusqlite::Result<Vec<RequestRecord>> {
    let mut statement = conn.prepare_cached(text)?;
    let mut records = statement
        .query_map(values, record_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    attach_listeners(conn, &mut records)?;
    Ok(records)
}

/// Fill each record's listeners (owner excluded) in one query.
fn attach_listeners(conn: &Connection, records: &mut [RequestRecord]) -> rusqlite::Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = records
        .iter()
        .map(|record| row_key(record.kind, &record.key))
        .collect();
    let mut statement = conn.prepare(&sql::listeners_in(ListLen::new(keys.len())))?;
    let rows = statement.query_map(params_from_iter(&keys), |row| {
        Ok((
            row.get::<_, String>(0)?,
            Requester {
                user_id: row.get(1)?,
                name: row.get(2)?,
            },
        ))
    })?;
    let mut by_key: HashMap<String, Vec<Requester>> = HashMap::new();
    for row in rows {
        let (stored, requester) = row?;
        by_key.entry(stored).or_default().push(requester);
    }
    for (record, key) in records.iter_mut().zip(keys) {
        if let Some(listeners) = by_key.remove(&key) {
            record.requesters = listeners
                .into_iter()
                .filter(|listener| record.user_id.as_deref() != Some(listener.user_id.as_str()))
                .collect();
        }
    }
    Ok(())
}

/// Durable request ledger.
#[derive(Clone)]
pub struct RequestStore {
    pub(super) db: AcquireDb,
}

impl RequestStore {
    /// Ledger over one database.
    pub fn new(db: AcquireDb) -> Self {
        Self { db }
    }

    /// Read one row with its listeners.
    pub async fn get(
        &self,
        kind: RequestKind,
        key: &str,
    ) -> Result<Option<RequestRecord>, RequestsError> {
        let stored = row_key(kind, key);
        read(&self.db, "requests.get", move |conn| {
            Ok(read_records(conn, sql::RECORD_BY_KEY.text(), params![stored])?.pop())
        })
        .await
    }

    /// The status and download task of the rows of `kind` that `keys`
    /// (bare MBIDs) name, by lowercased bare MBID. Keys with no row are left
    /// out.
    pub async fn states_of(
        &self,
        kind: RequestKind,
        keys: &[String],
    ) -> Result<HashMap<String, (RequestStatus, Option<String>)>, RequestsError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let mut seen = HashSet::with_capacity(keys.len());
        let stored: Vec<String> = keys
            .iter()
            .map(|key| row_key(kind, key))
            .filter(|key| seen.insert(key.clone()))
            .collect();
        let mut states = HashMap::new();
        for chunk in stored.chunks(MAX_BINDS) {
            let chunk = chunk.to_vec();
            let batch = read(&self.db, "requests.states_of", move |conn| {
                let mut statement =
                    conn.prepare(&sql::request_states(ListLen::new(chunk.len())))?;
                let rows =
                    statement.query_map(params_from_iter(&chunk), sql::RequestState::read)?;
                let mut out = Vec::new();
                for row in rows {
                    let row = row?;
                    let status = RequestStatus::parse(&row.status)
                        .ok_or_else(|| unknown_value(1, "status", &row.status))?;
                    out.push((bare_key(&row.stored_key), (status, row.task_id)));
                }
                Ok(out)
            })
            .await?;
            states.extend(batch);
        }
        Ok(states)
    }

    /// Lowercased MBIDs with a live row of one kind (the
    /// batch dedupe read).
    pub async fn active_mbids(&self, kind: RequestKind) -> Result<HashSet<String>, RequestsError> {
        let rows: Vec<String> = read(&self.db, "requests.active_mbids", move |conn| {
            let mut statement = conn.prepare_cached(sql::ACTIVE_KEYS.text())?;
            let rows = statement.query_map(params![kind], |row| row.get(0))?;
            rows.collect()
        })
        .await?;
        Ok(rows
            .into_iter()
            .map(|stored| stored.strip_prefix("track:").unwrap_or(&stored).to_owned())
            .collect())
    }

    /// Claim one row, enforcing the quota gate inside the same write. A
    /// won row writes the follow it asks for and where the owner asked
    /// (`made_from`) in the same write.
    pub async fn begin(
        &self,
        record: RequestRecord,
        owner: &str,
        gate: Option<QuotaGate>,
        follow: Option<FollowAsk>,
        made_from: Option<MadeFrom>,
    ) -> Result<Result<BeginOutcome, QuotaRefusal>, RequestsError> {
        match self
            .begin_following(vec![(record, follow)], owner, gate, made_from)
            .await?
        {
            Err(refusal) => Ok(Err(refusal)),
            Ok(outcomes) => outcomes
                .into_iter()
                .next()
                .map(Ok)
                .ok_or_else(|| RequestsError::internal(&"request begin returned no outcome")),
        }
    }

    /// Claim several rows in one write. The quota gate counts the asker's
    /// window once, against `gate.new_requests`, before any row is written;
    /// a refusal writes nothing.
    pub async fn begin_batch(
        &self,
        records: Vec<RequestRecord>,
        owner: &str,
        gate: Option<QuotaGate>,
    ) -> Result<Result<Vec<BeginOutcome>, QuotaRefusal>, RequestsError> {
        let records = records.into_iter().map(|record| (record, None)).collect();
        self.begin_following(records, owner, gate, None).await
    }

    /// [`Self::begin_batch`] where each row may carry the follow its ask
    /// names: a won row follows for `owner` in the same write, so a
    /// refused or lost claim follows nobody. Each won row keeps where the
    /// owner asked (`made_from`).
    pub async fn begin_following(
        &self,
        records: Vec<(RequestRecord, Option<FollowAsk>)>,
        owner: &str,
        gate: Option<QuotaGate>,
        made_from: Option<MadeFrom>,
    ) -> Result<Result<Vec<BeginOutcome>, QuotaRefusal>, RequestsError> {
        let owner = owner.to_owned();
        let now = records.first().map_or(0, |(record, _)| record.requested_at);
        let clock = self.db.clock().clone();
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.begin", move |tx| {
                if let Some(refusal) = gate_refusal(tx, &owner, gate, now)? {
                    return Ok(Err(refusal));
                }
                let mut outcomes = Vec::with_capacity(records.len());
                let mut waiting_approvals = Vec::new();
                for (record, follow) in records {
                    let outcome = begin_tx(tx, record, made_from)?;
                    if let BeginOutcome::Won(won) = &outcome {
                        if let Some(follow) = follow {
                            follow.apply(
                                tx,
                                &owner,
                                &row_key(won.kind, &won.key),
                                crate::follows::now_ms(clock.as_ref()),
                            )?;
                        }
                        if won.status == RequestStatus::AwaitingApproval {
                            waiting_approvals.push(won.clone());
                        }
                    }
                    outcomes.push(outcome);
                }
                if !waiting_approvals.is_empty()
                    && notifications.accepts(NotificationEventKind::ApprovalWaiting)
                {
                    let event = if waiting_approvals.len() == 1 {
                        let w = &waiting_approvals[0];
                        NotificationEvent {
                            kind: NotificationEventKind::ApprovalWaiting,
                            audience: NotificationAudience::Admins,
                            dedupe_key: format!(
                                "approval_waiting:req:{}:{}",
                                row_key(w.kind, &w.key),
                                w.generation
                            ),
                            payload: NotificationPayload {
                                artist: Some(w.artist_name.clone()),
                                title: Some(w.album_title.clone()),
                                track_title: w.track_title.clone(),
                                requester_name: w.requested_by_name.clone(),
                                request_kind: Some(w.kind.as_str().to_owned()),
                                count: Some(1),
                                ..Default::default()
                            },
                        }
                    } else {
                        NotificationEvent {
                            kind: NotificationEventKind::ApprovalWaiting,
                            audience: NotificationAudience::Admins,
                            dedupe_key: format!("approval_waiting:batch:{owner}:{now}"),
                            payload: NotificationPayload {
                                requester_name: waiting_approvals[0].requested_by_name.clone(),
                                count: Some(
                                    u32::try_from(waiting_approvals.len()).unwrap_or(u32::MAX),
                                ),
                                ..Default::default()
                            },
                        }
                    };
                    notifications.record(tx, event)?;
                }
                Ok(Ok(outcomes))
            })
            .await
            .map_err(|error| lane_error("requests.begin", error))
    }

    /// Claim one row that never refuses for quota: when `hold` is set or
    /// the gate has no room, the row is stored queued with no task and
    /// waits for room (see [`Self::admit_waiting`]).
    pub async fn begin_or_wait(
        &self,
        mut record: RequestRecord,
        owner: &str,
        gate: Option<QuotaGate>,
        hold: bool,
    ) -> Result<BeginOutcome, RequestsError> {
        let owner = owner.to_owned();
        self.db
            .write("requests.begin", move |tx| {
                if hold || !has_room(tx, &owner, gate.as_ref(), record.requested_at)? {
                    record.status = RequestStatus::Queued;
                }
                Ok(begin_tx(tx, record, None)?)
            })
            .await
            .map_err(|error| lane_error("requests.begin", error))
    }

    /// Start one row that waits for quota room when `asker`'s gate has
    /// room now: it moves to pending, and the asks of `asker` and of the
    /// row's owner count from `now`. Answers the started row, or `None`
    /// when it still waits or no longer waits for quota. Runs on the
    /// background lane: the follow poll calls it for waiting rows.
    pub async fn admit_waiting(
        &self,
        kind: RequestKind,
        key: &str,
        asker: &str,
        gate: Option<QuotaGate>,
        now: u64,
    ) -> Result<Option<RequestRecord>, RequestsError> {
        let stored = row_key(kind, key);
        let asker = asker.to_owned();
        self.db
            .write_background("requests.admit_waiting", move |tx| {
                if !has_room(tx, &asker, gate.as_ref(), now)? {
                    return Ok(None);
                }
                let moved = tx.execute(sql::START_WAITING.text(), params![stored])?;
                if moved == 0 {
                    return Ok(None);
                }
                tx.execute(
                    sql::RESTAMP_ASKS.text(),
                    params![stored, asker, ms_from_secs(now)],
                )?;
                Ok(load_record_tx(tx, &stored)?)
            })
            .await
            .map_err(|error| lane_error("requests.admit_waiting", error))
    }

    /// Put a pending row back to waiting when its download could not be
    /// queued, behind the generation guard. Answers whether it moved.
    pub async fn requeue_waiting(
        &self,
        kind: RequestKind,
        key: &str,
        expected_generation: u64,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let expected = to_i64(expected_generation);
        self.db
            .write_background("requests.requeue_waiting", move |tx| {
                let moved = tx.execute(sql::REQUEUE_WAITING.text(), params![stored, expected])?;
                Ok(moved > 0)
            })
            .await
            .map_err(|error| lane_error("requests.requeue_waiting", error))
    }

    /// Rows waiting to start, oldest first, with their owner's account:
    /// rows waiting for quota room or put back by a busy database. The
    /// account is `None` for a row whose owner no longer exists; each
    /// owner's account is read once.
    pub async fn waiting_for_quota(
        &self,
    ) -> Result<Vec<(RequestRecord, Option<Principal>)>, RequestsError> {
        let records = read(&self.db, "requests.waiting_for_quota", |conn| {
            read_records(conn, sql::WAITING_FOR_QUOTA.text(), [])
        })
        .await?;
        let mut accounts: HashMap<String, Option<Principal>> = HashMap::new();
        let mut out = Vec::with_capacity(records.len());
        for record in records {
            let account = match record.user_id.as_deref() {
                Some(owner) => match accounts.get(owner) {
                    Some(account) => account.clone(),
                    None => {
                        let account = self.account_of(owner).await?;
                        accounts.insert(owner.to_owned(), account.clone());
                        account
                    }
                },
                None => None,
            };
            out.push((record, account));
        }
        Ok(out)
    }

    /// Authorized `pending` rows with no task, asked or approved before
    /// `before`: a busy database kept them from going back to waiting
    /// after their download could not be queued.
    pub async fn stalled_starts(&self, before: u64) -> Result<Vec<RequestRecord>, RequestsError> {
        read(&self.db, "requests.stalled_starts", move |conn| {
            read_records(
                conn,
                sql::STALLED_STARTS.text(),
                params![ms_from_secs(before)],
            )
        })
        .await
    }

    /// Earliest UTC release date (`YYYY-MM-DD`) among active scheduled rows,
    /// read via the partial index `idx_request_history_scheduled`.
    pub async fn next_scheduled_date(&self) -> Result<Option<String>, RequestsError> {
        read(&self.db, "requests.next_scheduled_date", |conn| {
            conn.prepare_cached(sql::NEXT_SCHEDULED_DATE.text())?
                .query_row([], |row| row.get::<_, Option<String>>(0))
        })
        .await
    }

    /// Due scheduled rows (`scheduled_for <= today_utc`), oldest first, capped
    /// at `limit`, read via `idx_request_history_scheduled`.
    pub async fn due_scheduled(
        &self,
        today_utc: &str,
        limit: usize,
    ) -> Result<Vec<RequestRecord>, RequestsError> {
        let today = today_utc.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        read(&self.db, "requests.due_scheduled", move |conn| {
            read_records(conn, sql::DUE_SCHEDULED.text(), params![today, limit])
        })
        .await
    }

    /// Clear `scheduled_for` on a queued row behind the generation CAS so it
    /// enters normal admission (`start_one` / `start_waiting`). Answers the
    /// updated row when the CAS won, or `None` when the row moved on.
    pub async fn clear_scheduled_for(
        &self,
        kind: RequestKind,
        key: &str,
        expected_generation: u64,
    ) -> Result<Option<RequestRecord>, RequestsError> {
        let stored = row_key(kind, key);
        let expected = to_i64(expected_generation);
        self.db
            .write_background("requests.clear_scheduled_for", move |tx| {
                let moved =
                    tx.execute(sql::CLEAR_SCHEDULED_FOR.text(), params![stored, expected])?;
                if moved == 0 {
                    return Ok(None);
                }
                Ok(load_record_tx(tx, &stored)?)
            })
            .await
            .map_err(|error| lane_error("requests.clear_scheduled_for", error))
    }

    /// Atomically check `asker`'s quota gate, clear `scheduled_for`, move a
    /// queued scheduled row to `pending` behind its generation CAS, and
    /// restamp asks to `now` on the foreground writer lane.
    pub async fn claim_scheduled_dispatch(
        &self,
        kind: RequestKind,
        key: &str,
        asker: &str,
        gate: Option<QuotaGate>,
        expected_generation: u64,
        now: u64,
    ) -> Result<Result<Option<RequestRecord>, QuotaRefusal>, RequestsError> {
        let stored = row_key(kind, key);
        let asker = asker.to_owned();
        let expected = to_i64(expected_generation);
        self.db
            .write("requests.claim_scheduled_dispatch", move |tx| {
                if let Some(refusal) = gate_refusal(tx, &asker, gate, now)? {
                    return Ok(Err(refusal));
                }
                let moved = tx.execute(
                    sql::CLAIM_SCHEDULED_DISPATCH.text(),
                    params![stored, expected],
                )?;
                if moved == 0 {
                    return Ok(Ok(None));
                }
                tx.execute(
                    sql::RESTAMP_ASKS.text(),
                    params![stored, asker, ms_from_secs(now)],
                )?;
                Ok(Ok(load_record_tx(tx, &stored)?))
            })
            .await
            .map_err(|error| lane_error("requests.claim_scheduled_dispatch", error))
    }

    /// One account as its row has it now, as the principal work done for
    /// it acts as, or `None` when the account does not exist.
    pub async fn account_of(&self, user_id: &str) -> Result<Option<Principal>, RequestsError> {
        let user_id = user_id.to_owned();
        read(&self.db, "requests.account_of", move |conn| {
            droppedneedle_library::holdings::account(conn, &user_id)
        })
        .await
    }

    /// Attach a listener to a live row, a song row marked asked for by a
    /// person at `direct_at` (ms) too, in one write; `approved` when an
    /// admin's standing grant covers their join. Terminal and cancelling
    /// rows refuse; the generation is untouched. Answers whether this set
    /// the mark: a row keeps its first one.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_requester(
        &self,
        kind: RequestKind,
        key: &str,
        user_id: &str,
        name: Option<String>,
        now: u64,
        direct_at: Option<i64>,
        approved: bool,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let user_id = user_id.to_owned();
        self.db
            .write("requests.attach", move |tx| {
                let joined =
                    attach_tx(tx, &stored, &user_id, name.as_deref(), now, None, approved)?;
                let Some(at) = direct_at.filter(|_| joined) else {
                    return Ok(false);
                };
                Ok(tx.execute(sql::MARK_DIRECT_TRACK.text(), params![stored, at])? != 0)
            })
            .await
            .map_err(|error| lane_error("requests.attach", error))
    }

    /// Attach a listener to a live album row with the follow its ask
    /// names and where they asked, in one write: the row's monitoring
    /// flags widen (never narrow) and the listener follows the
    /// artist; `approved` when an admin's standing grant covers their
    /// join. A row that refuses the listener follows nobody.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_following(
        &self,
        key: &str,
        user_id: &str,
        name: Option<String>,
        now: u64,
        follow: Option<FollowAsk>,
        made_from: Option<MadeFrom>,
        approved: bool,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(RequestKind::Album, key);
        let user_id = user_id.to_owned();
        let clock = self.db.clock().clone();
        self.db
            .write("requests.attach", move |tx| {
                if !attach_tx(
                    tx,
                    &stored,
                    &user_id,
                    name.as_deref(),
                    now,
                    made_from,
                    approved,
                )? {
                    return Ok(false);
                }
                tx.execute(sql::OWN_FOLLOW_ROW.text(), params![stored, user_id])?;
                if let Some(follow) = follow {
                    tx.execute(
                        sql::WIDEN_MONITORING.text(),
                        params![stored, follow.auto_download],
                    )?;
                    follow.apply(
                        tx,
                        &user_id,
                        &stored,
                        crate::follows::now_ms(clock.as_ref()),
                    )?;
                }
                Ok(true)
            })
            .await
            .map_err(|error| lane_error("requests.attach", error))
    }
}
