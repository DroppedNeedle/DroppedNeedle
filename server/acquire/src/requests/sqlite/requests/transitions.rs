//! Request status transitions, task linking, library settlement, claims, cancellations, and queries.

use rusqlite::{OptionalExtension, params};

use super::super::{lane_error, ms_from_secs, read};
use super::{
    HistoryOrder, RequestStore, count_asks_on, guard, is_member_tx, load_record_tx, read_records,
    row_key,
};
use crate::db::{to_i64, to_u64};
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
};
use crate::requests::error::RequestsError;
use crate::requests::ledger::{CancelDecision, RequestRecord, RequestStatus, RetryClaim};
use crate::requests::models::{HistoryRequester, HistoryScope, RequestKind};
use crate::requests::settle::{self, Fulfilled, active_requesters, is_user_origin};
use crate::requests::{sql, waits};

impl RequestStore {
    /// Switch a live album row to `release` while no download serves it,
    /// behind the generation CAS. Answers whether the row moved; a row
    /// whose download has started, or that moved on, keeps its release.
    pub async fn switch_release(
        &self,
        key: &str,
        release: &str,
        expected_generation: u64,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(RequestKind::Album, key);
        let release = release.to_owned();
        self.db
            .write("requests.switch_release", move |tx| {
                let changed = tx.execute(
                    sql::SWITCH_RELEASE.text(),
                    params![stored, release, to_i64(expected_generation)],
                )?;
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.switch_release", error))
    }

    /// Move one row's status behind the generation CAS (`None` skips the
    /// guard). One that becomes cancelled or rejected ends
    /// ([`waits::end_request`]). Answers whether the row moved.
    pub async fn update_status(
        &self,
        kind: RequestKind,
        key: &str,
        status: RequestStatus,
        completed_at: Option<u64>,
        expected_generation: Option<u64>,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let expected = guard(expected_generation);
        self.db
            .write("requests.update_status", move |tx| {
                let changed = tx.execute(
                    sql::UPDATE_STATUS.text(),
                    params![stored, status, completed_at.map(ms_from_secs), expected],
                )?;
                if changed > 0
                    && matches!(status, RequestStatus::Cancelled | RequestStatus::Rejected)
                {
                    waits::end_request(tx, &stored)?;
                }
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.update_status", error))
    }

    /// Mark an approved request failed when initial dispatch fails, notifying
    /// non-dismissed requesters inside the same transaction.
    pub async fn mark_dispatch_failed(
        &self,
        kind: RequestKind,
        key: &str,
        completed_at: u64,
        expected_generation: Option<u64>,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let expected = guard(expected_generation);
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.mark_dispatch_failed", move |tx| {
                let changed = tx.execute(
                    sql::UPDATE_STATUS.text(),
                    params![
                        stored,
                        RequestStatus::Failed,
                        Some(ms_from_secs(completed_at)),
                        expected
                    ],
                )?;
                if changed > 0
                    && notifications.accepts(NotificationEventKind::RequestFailed)
                    && let Some(info) = tx
                        .prepare_cached(sql::REQUEST_NOTIFY_INFO.text())?
                        .query_row(params![&stored], sql::RequestNotifyInfo::read)
                        .optional()?
                    && is_user_origin(&info.origin)
                {
                    let recipients = active_requesters(tx, &stored)?;
                    if !recipients.is_empty() {
                        notifications.record(
                            tx,
                            NotificationEvent {
                                kind: NotificationEventKind::RequestFailed,
                                audience: NotificationAudience::Users(recipients),
                                dedupe_key: format!(
                                    "request_failed:dispatch:{stored}:{completed_at}"
                                ),
                                payload: NotificationPayload {
                                    artist: Some(info.artist_name),
                                    title: Some(info.album_title),
                                    track_title: info.track_title,
                                    request_kind: Some(info.request_kind),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                }
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.mark_dispatch_failed", error))
    }

    /// Cancel one row behind the generation CAS (`None` skips the guard),
    /// stamping `at`. Answers whether the row moved.
    pub async fn cancel(
        &self,
        kind: RequestKind,
        key: &str,
        at: u64,
        expected_generation: Option<u64>,
    ) -> Result<bool, RequestsError> {
        let status = RequestStatus::Cancelled;
        self.update_status(kind, key, status, Some(at), expected_generation)
            .await
    }

    /// Link one row to its download task behind the generation CAS (`None`
    /// skips the guard). A task already retried links the row to its
    /// newest retry. The row reads downloading, and the task records
    /// which request it serves. A row waiting for approval, mid-cancel,
    /// rejected or imported is not linked. Answers `None` when the row did
    /// not move, else whether a person asked for it (it downloads first).
    pub async fn link_task(
        &self,
        kind: RequestKind,
        key: &str,
        task_id: &str,
        expected_generation: Option<u64>,
    ) -> Result<Option<bool>, RequestsError> {
        let stored = row_key(kind, key);
        let bare_key = key.trim().to_ascii_lowercase();
        let task_id = task_id.to_owned();
        let expected = guard(expected_generation);
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.link_task", move |tx| {
                let prior = if notifications.accepts(NotificationEventKind::FollowReleaseQueued) {
                    tx.prepare_cached(sql::PRIOR_LINK_INFO.text())?
                        .query_row(params![&stored], sql::PriorLinkInfo::read)
                        .optional()?
                } else {
                    None
                };
                let task_id = settle::retry_head(tx, &task_id)?;
                let direct = tx
                    .query_row(
                        sql::LINK_ROW.text(),
                        params![stored, task_id, expected],
                        |row| row.get(0),
                    )
                    .optional()?;
                if direct.is_some() {
                    tx.execute(sql::MARK_TASK_REQUEST.text(), params![task_id, stored])?;
                    if let Some(prior) = prior
                        && prior.origin == "follow"
                        && prior.download_task_id.is_none()
                        && let Some(uid) = prior.user_id
                    {
                        notifications.record(
                            tx,
                            NotificationEvent {
                                kind: NotificationEventKind::FollowReleaseQueued,
                                audience: NotificationAudience::Users(vec![uid]),
                                dedupe_key: format!("follow_release_queued:{stored}:{task_id}"),
                                payload: NotificationPayload {
                                    artist: Some(prior.artist_name),
                                    title: Some(prior.album_title),
                                    release_group_mbid: (kind == RequestKind::Album)
                                        .then_some(bare_key),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                }
                Ok(direct)
            })
            .await
            .map_err(|error| lane_error("requests.link_task", error))
    }

    /// The library holds album `key`: settle its request and fulfil its
    /// wanted watch with `watch_outcome` in one write (see
    /// [`settle::on_album_in_library`]). Answers the requests that reached
    /// the library, for the caller to announce.
    pub async fn settle_in_library(
        &self,
        key: &str,
        watch_outcome: crate::requests::ledger::WatchOutcome,
        at: u64,
    ) -> Result<Vec<Fulfilled>, RequestsError> {
        self.settle_in_library_with_notify(key, watch_outcome, at, true)
            .await
    }

    /// Same as [`Self::settle_in_library`] with `request_ready` suppressed
    /// (for synchronous `AlreadyInLibrary` retry-door replies while still
    /// notifying any fulfilled wanted-watch owners).
    pub async fn settle_in_library_quiet(
        &self,
        key: &str,
        watch_outcome: crate::requests::ledger::WatchOutcome,
        at: u64,
    ) -> Result<Vec<Fulfilled>, RequestsError> {
        self.settle_in_library_with_notify(key, watch_outcome, at, false)
            .await
    }

    async fn settle_in_library_with_notify(
        &self,
        key: &str,
        watch_outcome: crate::requests::ledger::WatchOutcome,
        at: u64,
        notify_ready: bool,
    ) -> Result<Vec<Fulfilled>, RequestsError> {
        let key = key.to_owned();
        let notifications = self.db.notifications().clone();
        let mut notify_mask = 0_u32;
        for kind in [
            NotificationEventKind::RequestReady,
            NotificationEventKind::WantedArrived,
            NotificationEventKind::ApprovalWaiting,
        ] {
            if notifications.accepts(kind) {
                notify_mask |= kind.bit();
            }
        }
        self.db
            .write_background("requests.settle_in_library", move |tx| {
                let mut events = Vec::new();
                let fulfilled = settle::on_album_in_library(
                    tx,
                    &key,
                    watch_outcome,
                    ms_from_secs(at),
                    notify_ready,
                    &mut events,
                    notify_mask,
                )?;
                for event in events {
                    notifications.record(tx, event)?;
                }
                Ok(fulfilled)
            })
            .await
            .map_err(|error| lane_error("requests.settle_in_library", error))
    }

    /// Finished tasks whose linked requests did not follow them, with the
    /// status each task settled as.
    pub async fn unsettled_tasks(&self) -> Result<Vec<(String, String)>, RequestsError> {
        self.db
            .db()
            .read("requests.unsettled_tasks", |conn| {
                let mut statement = conn.prepare_cached(sql::UNSETTLED_TASKS.text())?;
                let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .map_err(|error| lane_error("requests.unsettled_tasks", error))
    }

    /// Album requests only the library can settle: open ones with no task
    /// left to follow, and failed ones whose task is gone.
    pub async fn albums_without_task(&self) -> Result<Vec<String>, RequestsError> {
        self.db
            .db()
            .read("requests.albums_without_task", |conn| {
                let mut statement = conn.prepare_cached(sql::ALBUMS_WITHOUT_TASK.text())?;
                let rows = statement.query_map([], |row| row.get(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .map_err(|error| lane_error("requests.albums_without_task", error))
    }

    /// Claim an approval: `awaiting_approval` becomes `target` (`pending` for
    /// immediate dispatch, clearing any expired `scheduled_for`, or `queued`
    /// keeping `scheduled_for` intact for unreleased albums) with the reviewer
    /// stamped and dispatch authorized.
    pub async fn claim_approval(
        &self,
        kind: RequestKind,
        key: &str,
        target: RequestStatus,
        reviewer_name: Option<String>,
        reviewed_at: u64,
        expected_generation: u64,
    ) -> Result<Option<RequestRecord>, RequestsError> {
        let stored = row_key(kind, key);
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.claim_approval", move |tx| {
                let statement = if target == RequestStatus::Queued {
                    sql::CLAIM_APPROVAL_SCHEDULED.text()
                } else {
                    sql::CLAIM_APPROVAL.text()
                };
                let changed = tx.execute(
                    statement,
                    params![
                        stored,
                        target,
                        reviewer_name,
                        ms_from_secs(reviewed_at),
                        RequestStatus::AwaitingApproval,
                        to_i64(expected_generation)
                    ],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                waits::approve(tx, &stored)?;
                let record = load_record_tx(tx, &stored)?;
                if let Some(ref rec) = record
                    && notifications.accepts(NotificationEventKind::RequestDecided)
                {
                    let recipients = active_requesters(tx, &stored)?;
                    if !recipients.is_empty() {
                        notifications.record(
                            tx,
                            NotificationEvent {
                                kind: NotificationEventKind::RequestDecided,
                                audience: NotificationAudience::Users(recipients),
                                dedupe_key: format!(
                                    "request_decided:approve:{stored}:{expected_generation}"
                                ),
                                payload: NotificationPayload {
                                    artist: Some(rec.artist_name.clone()),
                                    title: Some(rec.album_title.clone()),
                                    track_title: rec.track_title.clone(),
                                    request_kind: Some(rec.kind.as_str().to_owned()),
                                    approved: Some(1),
                                    rejected: Some(0),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                }
                Ok(record)
            })
            .await
            .map_err(|error| lane_error("requests.claim_approval", error))
    }

    /// Claim a rejection: `awaiting_approval` becomes `rejected`, and an
    /// album's wanted watch stops in the same write.
    pub async fn claim_rejection(
        &self,
        kind: RequestKind,
        key: &str,
        reviewer_name: Option<String>,
        now: u64,
        expected_generation: u64,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.claim_rejection", move |tx| {
                let changed = tx.execute(
                    sql::CLAIM_REJECTION.text(),
                    params![
                        stored,
                        RequestStatus::Rejected,
                        reviewer_name,
                        ms_from_secs(now),
                        RequestStatus::AwaitingApproval,
                        to_i64(expected_generation)
                    ],
                )?;
                if changed > 0 {
                    waits::end_request(tx, &stored)?;
                    if notifications.accepts(NotificationEventKind::RequestDecided)
                        && let Some(info) = tx
                            .prepare_cached(sql::REQUEST_NOTIFY_INFO.text())?
                            .query_row(params![&stored], sql::RequestNotifyInfo::read)
                            .optional()?
                    {
                        let recipients = active_requesters(tx, &stored)?;
                        if !recipients.is_empty() {
                            notifications.record(
                                tx,
                                NotificationEvent {
                                    kind: NotificationEventKind::RequestDecided,
                                    audience: NotificationAudience::Users(recipients),
                                    dedupe_key: format!(
                                        "request_decided:reject:{stored}:{expected_generation}"
                                    ),
                                    payload: NotificationPayload {
                                        artist: Some(info.artist_name),
                                        title: Some(info.album_title),
                                        track_title: info.track_title,
                                        request_kind: Some(info.request_kind),
                                        approved: Some(0),
                                        rejected: Some(1),
                                        ..Default::default()
                                    },
                                },
                            )?;
                        }
                    }
                }
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.claim_rejection", error))
    }

    /// Claim a retry generation: only retryable rows move, and anyone but an
    /// admin must already be a listener. A presser on the request asks for
    /// it now; everyone else on it waits again. An admin's press approves
    /// its owner.
    #[allow(clippy::too_many_arguments)]
    pub async fn claim_retry(
        &self,
        kind: RequestKind,
        key: &str,
        user_id: &str,
        target: RequestStatus,
        dispatch_authorized: bool,
        by_admin: bool,
        requested_at: u64,
        expected_generation: u64,
    ) -> Result<RetryClaim, RequestsError> {
        let stored = row_key(kind, key);
        let user_id = user_id.to_owned();
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.claim_retry", move |tx| {
                let row: Option<(RequestStatus, i64)> = tx
                    .query_row(sql::ROW_STATE.text(), params![stored], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .optional()?;
                let Some((status, generation)) = row else {
                    return Ok(RetryClaim::Lost);
                };
                let member = is_member_tx(tx, &stored, &user_id)?;
                if !status.is_retryable()
                    || to_u64(generation) != expected_generation
                    || !(by_admin || member)
                {
                    return Ok(RetryClaim::Lost);
                }
                tx.execute(
                    sql::CLAIM_RETRY.text(),
                    params![
                        stored,
                        target,
                        dispatch_authorized,
                        ms_from_secs(requested_at)
                    ],
                )?;
                if member {
                    waits::ask(tx, &stored, &user_id, false, ms_from_secs(requested_at))?;
                }
                waits::ask_for_listeners(tx, &stored, by_admin, None)?;
                let next_gen = to_u64(generation).saturating_add(1);
                if target == RequestStatus::AwaitingApproval
                    && notifications.accepts(NotificationEventKind::ApprovalWaiting)
                    && let Some(info) = tx
                        .prepare_cached(sql::REQUEST_NOTIFY_INFO.text())?
                        .query_row(params![&stored], sql::RequestNotifyInfo::read)
                        .optional()?
                {
                    notifications.record(
                        tx,
                        NotificationEvent {
                            kind: NotificationEventKind::ApprovalWaiting,
                            audience: NotificationAudience::Admins,
                            dedupe_key: format!("approval_waiting:retry:{stored}:{next_gen}"),
                            payload: NotificationPayload {
                                artist: Some(info.artist_name),
                                title: Some(info.album_title),
                                track_title: info.track_title,
                                requester_name: info.requested_by_name,
                                request_kind: Some(info.request_kind),
                                count: Some(1),
                                ..Default::default()
                            },
                        },
                    )?;
                }
                Ok(RetryClaim::Claimed {
                    generation: next_gen,
                    target_status: target,
                })
            })
            .await
            .map_err(|error| lane_error("requests.claim_retry", error))
    }

    /// Whether one user owns or listens to a row.
    pub async fn is_requester(
        &self,
        kind: RequestKind,
        key: &str,
        user_id: &str,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let user_id = user_id.to_owned();
        read(&self.db, "requests.is_requester", move |conn| {
            conn.query_row(sql::IS_MEMBER.text(), params![stored, user_id], |row| {
                row.get(0)
            })
        })
        .await
    }

    /// The atomic requester-cancel decision:
    /// strangers are denied, listeners
    /// detach, waiting rows cancel outright, and owners of task rows move
    /// through `cancelling` so a failed task-cancel can restore the prior
    /// status instead of stranding the row. With `withdraw`, only a row
    /// still waiting (for approval, or to start) that nobody else asked
    /// for is touched; any other is denied, decided in the same write.
    pub async fn prepare_requester_cancel(
        &self,
        kind: RequestKind,
        key: &str,
        user_id: &str,
        now: u64,
        withdraw: bool,
    ) -> Result<Option<CancelDecision>, RequestsError> {
        let stored = row_key(kind, key);
        let user_id = user_id.to_owned();
        self.db
            .write("requests.prepare_cancel", move |tx| {
                let Some(record) = load_record_tx(tx, &stored)? else {
                    return Ok(None);
                };
                let prior = record.status;
                if !is_member_tx(tx, &stored, &user_id)? {
                    return Ok(Some(CancelDecision::Denied {
                        prior_status: prior,
                    }));
                }
                if withdraw {
                    let waiting = matches!(
                        prior,
                        RequestStatus::AwaitingApproval
                            | RequestStatus::Pending
                            | RequestStatus::Queued
                    );
                    let others: bool =
                        tx.query_row(sql::OTHERS_ASKED.text(), params![stored, user_id], |row| {
                            row.get(0)
                        })?;
                    if !waiting || others {
                        return Ok(Some(CancelDecision::Denied {
                            prior_status: prior,
                        }));
                    }
                }
                if record.user_id.as_deref() != Some(user_id.as_str()) {
                    tx.execute(sql::DETACH_LISTENER.text(), params![stored, user_id])?;
                    waits::end(tx, &stored, &user_id)?;
                    return Ok(Some(CancelDecision::Detached));
                }
                if record.status == RequestStatus::AwaitingApproval
                    || (record.status == RequestStatus::Queued && record.task_id.is_none())
                {
                    tx.execute(
                        sql::CANCEL_ROW.text(),
                        params![stored, RequestStatus::Cancelled, ms_from_secs(now)],
                    )?;
                    waits::end_request(tx, &stored)?;
                    return Ok(Some(CancelDecision::CancelledDirect));
                }
                if !record.status.is_cancellable() {
                    return Ok(Some(CancelDecision::Denied {
                        prior_status: prior,
                    }));
                }
                tx.execute(
                    sql::SET_STATUS.text(),
                    params![stored, RequestStatus::Cancelling],
                )?;
                Ok(Some(CancelDecision::CancelTask {
                    prior_status: prior,
                    task_id: record.task_id.clone(),
                    task_owner: record.user_id.clone().unwrap_or(user_id),
                    generation: record.generation.saturating_add(1),
                }))
            })
            .await
            .map_err(|error| lane_error("requests.prepare_cancel", error))
    }

    /// Restore a row's status after a failed cancel, but only when the row
    /// still sits in the expected status and generation.
    pub async fn restore_status(
        &self,
        kind: RequestKind,
        key: &str,
        status: RequestStatus,
        expected_status: RequestStatus,
        expected_generation: u64,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        self.db
            .write("requests.restore_status", move |tx| {
                let changed = tx.execute(
                    sql::RESTORE_STATUS.text(),
                    params![stored, status, expected_status, to_i64(expected_generation)],
                )?;
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.restore_status", error))
    }

    /// Revoke or restore the persisted dispatch capability.
    pub async fn set_dispatch_authorized(
        &self,
        kind: RequestKind,
        key: &str,
        value: bool,
    ) -> Result<(), RequestsError> {
        let stored = row_key(kind, key);
        self.db
            .write("requests.set_dispatch_authorized", move |tx| {
                tx.execute(sql::SET_DISPATCH_AUTHORIZED.text(), params![stored, value])?;
                Ok(())
            })
            .await
            .map_err(|error| lane_error("requests.set_dispatch_authorized", error))
    }

    /// Drop a row outright; its listeners, their waits and hides go with
    /// it (admin history-clear).
    pub async fn delete(&self, kind: RequestKind, key: &str) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        self.db
            .write("requests.delete", move |tx| {
                tx.execute(sql::END_ROW_WAITS.text(), params![stored])?;
                let changed = tx.execute(sql::DELETE_ROW.text(), params![stored])?;
                Ok(changed > 0)
            })
            .await
            .map_err(|error| lane_error("requests.delete", error))
    }

    /// Hide a row from one user's own history (non-admin history-clear):
    /// they no longer wait for it.
    pub async fn dismiss(
        &self,
        kind: RequestKind,
        key: &str,
        user_id: &str,
        now: u64,
    ) -> Result<bool, RequestsError> {
        let stored = row_key(kind, key);
        let user_id = user_id.to_owned();
        self.db
            .write("requests.dismiss", move |tx| {
                let exists: bool =
                    tx.query_row(sql::ROW_EXISTS.text(), params![stored], |row| row.get(0))?;
                if !exists {
                    return Ok(false);
                }
                tx.execute(
                    sql::DISMISS_ROW.text(),
                    params![user_id, stored, ms_from_secs(now)],
                )?;
                waits::end(tx, &stored, &user_id)?;
                Ok(true)
            })
            .await
            .map_err(|error| lane_error("requests.dismiss", error))
    }

    /// Live rows, newest first, optionally for one member and one kind.
    pub async fn active(
        &self,
        user_id: Option<&str>,
        kind: Option<RequestKind>,
    ) -> Result<Vec<RequestRecord>, RequestsError> {
        let user = user_id.map(str::to_owned);
        read(&self.db, "requests.active", move |conn| {
            read_records(conn, sql::ACTIVE_ROWS.text(), params![user, kind])
        })
        .await
    }

    /// One page of history rows with the status filter and sort, plus the
    /// total row count.
    pub(crate) async fn history(
        &self,
        scope: HistoryScope<'_>,
        kind: Option<RequestKind>,
        status: Option<&str>,
        sort: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<RequestRecord>, u32), RequestsError> {
        use sql::HistoryFilter;
        let (user, filter) = match scope {
            HistoryScope::All => (None, HistoryFilter::Member),
            HistoryScope::Member(id) => (Some(id.to_owned()), HistoryFilter::Member),
            HistoryScope::Owner(id, HistoryRequester::Mine) => {
                (Some(id.to_owned()), HistoryFilter::Mine)
            }
            HistoryScope::Owner(id, HistoryRequester::Others) => {
                (Some(id.to_owned()), HistoryFilter::Others)
            }
        };
        let page = sql::history_page(HistoryOrder::from_param(sort), filter);
        let count = sql::history_count(filter);
        let status = status.map(str::to_owned);
        let (rows, total) = read(&self.db, "requests.history", move |conn| {
            let total: i64 =
                conn.query_row(&count, params![user, kind, status], |row| row.get(0))?;
            let rows = read_records(
                conn,
                &page,
                params![user, kind, status, i64::from(limit), i64::from(offset)],
            )?;
            Ok((rows, total))
        })
        .await?;
        Ok((rows, u32::try_from(total).unwrap_or(u32::MAX)))
    }

    /// Rows waiting for review, oldest first.
    pub async fn pending_approvals(&self) -> Result<Vec<RequestRecord>, RequestsError> {
        read(&self.db, "requests.pending_approvals", |conn| {
            read_records(
                conn,
                sql::ROWS_IN_STATUS.text(),
                params![RequestStatus::AwaitingApproval],
            )
        })
        .await
    }

    /// Album rows in one status the wanted sweep may watch: a watch a person
    /// removed is not enrolled again until the row is next written.
    pub async fn to_watch(
        &self,
        status: RequestStatus,
    ) -> Result<Vec<RequestRecord>, RequestsError> {
        read(&self.db, "requests.to_watch", move |conn| {
            read_records(conn, sql::ROWS_TO_WATCH.text(), params![status])
        })
        .await
    }

    /// Rows of one kind in one status, oldest first.
    pub async fn with_status(
        &self,
        kind: RequestKind,
        status: RequestStatus,
    ) -> Result<Vec<RequestRecord>, RequestsError> {
        read(&self.db, "requests.with_status", move |conn| {
            read_records(
                conn,
                sql::ROWS_IN_STATUS_OF_KIND.text(),
                params![status, kind],
            )
        })
        .await
    }

    /// Asks one listener made since `since` (quota usage).
    pub async fn count_asks_since(&self, user_id: &str, since: u64) -> Result<u32, RequestsError> {
        let user_id = user_id.to_owned();
        read(&self.db, "requests.count_asks", move |conn| {
            count_asks_on(conn, &user_id, since)
        })
        .await
    }

    /// Delete terminal requests settled before `cutoff` (epoch seconds),
    /// keeping any a live wanted watch still points at; their requester
    /// and dismissal rows and the waits of the people on them go with
    /// them. Returns the requests deleted.
    pub async fn prune_terminal(&self, cutoff: u64) -> Result<u64, RequestsError> {
        self.db
            .write_background("requests.prune", move |tx| {
                let cutoff = ms_from_secs(cutoff);
                tx.execute(sql::END_PRUNED_WAITS.text(), params![cutoff])?;
                let deleted = tx.execute(sql::PRUNE_TERMINAL.text(), params![cutoff])?;
                Ok(u64::try_from(deleted).unwrap_or(0))
            })
            .await
            .map_err(|error| lane_error("requests.prune", error))
    }
}
