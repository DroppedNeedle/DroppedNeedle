//! Decisions on recorded asks: approve, reject, cancel, retry and clear.

use super::{
    Dispatched, RequestsService, cancel_linked, dispatch_fault, record_title, stored_dispatch,
};
use crate::dispatch::{DispatchError, DispatchOrigin, DispatchTarget};
use std::collections::HashSet;

use super::held_add::{Held, held_for};
use crate::db::to_u64;
use crate::requests::auth::auto_approves;
use crate::requests::batches::models::{BatchSource, CardDecisionResult};
use crate::requests::batches::store::BatchStore;
use crate::requests::error::RequestsError;
use crate::requests::ledger::{
    CancelDecision, RequestRecord, RequestStatus, WatchOutcome, validate_mbid,
};
use crate::requests::models::{ClearHistoryResponse, RequestKind};
use crate::requests::settle::{land_held, push_asked_events};
use crate::requests::sqlite::{lane_error, row_key};
use droppedneedle_auth::{Admin, Principal};
use droppedneedle_kernel::events::{
    RequestBatchKind, RequestsChanged, RequestsDecided, UserNotice, new_event_id,
};

/// How an admin's stop of one row's download ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminStop {
    /// The download could not be stopped; the row is untouched.
    StopFailed,
    /// The row changed meanwhile and was left as it is.
    Changed,
    /// The row reads cancelled.
    Cancelled,
}

/// How a requester's cancel of one row ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequesterCancel {
    /// No row for the id.
    NotFound,
    /// The caller is not on the row; its status at the time.
    Denied(RequestStatus),
    /// A co-requester left the row, which goes on for the others.
    Detached,
    /// A row with no download was cancelled.
    CancelledDirect,
    /// The download could not be stopped; the row is put back.
    StopFailed,
    /// The row changed meanwhile; it is put back.
    Changed,
    /// The download was stopped and the row reads cancelled.
    CancelledTask,
}

/// How a decision on one ask ended. The routes word the reply
/// ([`crate::requests::http::decided_reply`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decided {
    /// No row for the id.
    NotFound,
    /// Approve or reject on a row not waiting for approval: its status, or
    /// `changed` when the row went away meanwhile.
    NotWaiting {
        /// The row's status.
        status: String,
    },
    /// Approved and its download started.
    Approved {
        /// The row's title.
        title: String,
    },
    /// Approved and held until its future release date.
    ApprovedScheduled {
        /// The row's title.
        title: String,
        /// UTC release date (`YYYY-MM-DD`).
        scheduled_for: String,
    },
    /// Approved, but its download could not start; the row reads failed.
    ApprovedNotStarted {
        /// The row's title.
        title: String,
    },
    /// Approved, but the row moved on before its download was linked.
    ApprovedStale,
    /// Scheduled request overridden to search immediately.
    DispatchedNow {
        /// The row's title.
        title: String,
    },
    /// Rejected.
    Rejected {
        /// The row's title.
        title: String,
    },
    /// A row with no download was cancelled.
    CancelledRequest {
        /// The row's title.
        title: String,
    },
    /// The row's download was stopped and the row reads cancelled.
    CancelledDownload {
        /// The row's title.
        title: String,
    },
    /// A co-requester left the row, which goes on for the others.
    Detached,
    /// The row's status does not allow a cancel.
    CannotCancel {
        /// The row's status.
        status: RequestStatus,
    },
    /// The download could not be stopped.
    StopFailed,
    /// The row changed during the cancel.
    Changed,
    /// The retry waits for an admin's approval.
    RetryAwaitingApproval,
    /// Retried and its download started.
    Retried {
        /// The row's title.
        title: String,
    },
    /// The retry's download could not start; the row is as it was.
    RetryNotStarted,
    /// The row moved on before the retry's download was linked.
    RetryStale,
    /// The row's status does not allow a retry.
    CannotRetry {
        /// The row's status.
        status: RequestStatus,
    },
}

impl Decided {
    /// Whether the decision applied.
    pub fn applied(&self) -> bool {
        matches!(
            self,
            Self::Approved { .. }
                | Self::ApprovedScheduled { .. }
                | Self::DispatchedNow { .. }
                | Self::Rejected { .. }
                | Self::CancelledRequest { .. }
                | Self::CancelledDownload { .. }
                | Self::Detached
                | Self::RetryAwaitingApproval
                | Self::Retried { .. }
        )
    }
}

/// How a batch cancel ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchCancelled {
    /// Rows cancelled or left.
    pub cancelled: u32,
    /// Ids that could not be cancelled.
    pub failed: u32,
}

/// The outcome of a member's cancel. A denial of a row the caller could
/// otherwise cancel means they left it meanwhile, so it answers as unknown.
fn requester_decided(
    outcome: RequesterCancel,
    record: &RequestRecord,
) -> Result<Decided, RequestsError> {
    Ok(match outcome {
        RequesterCancel::NotFound => return Err(RequestsError::NotFound),
        RequesterCancel::Denied(prior_status) => {
            if prior_status.is_cancellable() || prior_status == RequestStatus::AwaitingApproval {
                return Err(RequestsError::NotFound);
            }
            Decided::CannotCancel {
                status: prior_status,
            }
        }
        RequesterCancel::Detached => Decided::Detached,
        RequesterCancel::CancelledDirect => Decided::CancelledRequest {
            title: record_title(record),
        },
        RequesterCancel::StopFailed => Decided::StopFailed,
        RequesterCancel::Changed => Decided::Changed,
        RequesterCancel::CancelledTask => Decided::CancelledDownload {
            title: record_title(record),
        },
    })
}

impl RequestsService {
    /// Tell every requester on `record` (its owner and any co-requesters) that
    /// one of their requests was decided.
    pub(super) fn notify_requesters_changed(&self, record: &RequestRecord) {
        let mut notified = HashSet::new();
        for user_id in record
            .user_id
            .iter()
            .map(String::as_str)
            .chain(record.requesters.iter().map(|r| r.user_id.as_str()))
        {
            if notified.insert(user_id) {
                self.events.notify(
                    user_id,
                    UserNotice::RequestsChanged(RequestsChanged {
                        event_id: new_event_id(),
                    }),
                );
            }
        }
    }

    /// Cancel a batch of asks. Non-admins detach from shared rows and
    /// cancel their own; only an explicit admin cancels anything (a
    /// missing id must never mint admin rights).
    pub async fn cancel_batch(
        &self,
        principal: &Principal,
        ids: &[String],
        kind: RequestKind,
    ) -> Result<BatchCancelled, RequestsError> {
        let is_admin = principal.is_admin();
        let now = self.now_epoch();
        let mut cancelled = 0_u32;
        let mut failed = 0_u32;
        let mut approvals_touched = false;
        let mut seen = std::collections::HashSet::new();
        for raw in ids {
            if !seen.insert(raw.clone()) {
                continue;
            }
            let Ok(mbid) = validate_mbid(raw) else {
                failed = failed.saturating_add(1);
                continue;
            };
            let outcome = if is_admin {
                self.admin_cancel_one(kind, &mbid, now).await?
            } else {
                let was_waiting = self
                    .store
                    .get(kind, &mbid)
                    .await?
                    .is_some_and(|row| row.status == RequestStatus::AwaitingApproval);
                let result = self
                    .requester_cancel(kind, &mbid, principal.user_id(), now, false)
                    .await?;
                if was_waiting
                    && matches!(
                        result,
                        RequesterCancel::CancelledDirect | RequesterCancel::CancelledTask
                    )
                {
                    approvals_touched = true;
                }
                matches!(
                    result,
                    RequesterCancel::Detached
                        | RequesterCancel::CancelledDirect
                        | RequesterCancel::CancelledTask
                )
            };
            if outcome {
                cancelled = cancelled.saturating_add(1);
            } else {
                failed = failed.saturating_add(1);
            }
        }
        if approvals_touched {
            self.events.approvals_changed();
        }
        Ok(BatchCancelled { cancelled, failed })
    }

    /// Approve one waiting ask and dispatch it. The
    /// claim moves the row out of the queue before dispatch so a second
    /// approval loses loudly instead of double-dispatching.
    pub async fn approve_request(
        &self,
        admin: &Admin,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let now = self.now_epoch();
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Ok(Decided::NotFound);
        };
        if record.status != RequestStatus::AwaitingApproval {
            return Ok(Decided::NotWaiting {
                status: record.status.as_str().to_owned(),
            });
        }
        let today = super::scheduled::today_utc(i64::try_from(now).unwrap_or(i64::MAX));
        let hold_scheduled = record
            .scheduled_for
            .as_deref()
            .is_some_and(|date| date > today.as_str());
        let target = if hold_scheduled {
            RequestStatus::Queued
        } else {
            RequestStatus::Pending
        };
        let claimed = self
            .store
            .claim_approval(
                kind,
                &mbid,
                target,
                Some(admin.username_display().to_owned()),
                now,
                record.generation,
            )
            .await?;
        let Some(claimed) = claimed else {
            let status = self
                .store
                .get(kind, &mbid)
                .await?
                .map(|row| row.status.as_str().to_owned())
                .unwrap_or_else(|| "changed".to_owned());
            return Ok(Decided::NotWaiting { status });
        };
        if let Some(scheduled_for) = claimed
            .scheduled_for
            .clone()
            .filter(|_| claimed.is_scheduled())
        {
            self.wake_scheduled();
            self.events.approvals_changed();
            self.notify_requesters_changed(&claimed);
            return Ok(Decided::ApprovedScheduled {
                title: record_title(&record),
                scheduled_for,
            });
        }
        // Shared approvals keep the immutable primary owner; only ownerless
        // legacy rows fall back to the acting admin.
        let owner = claimed
            .user_id
            .clone()
            .unwrap_or_else(|| admin.user_id().to_owned());
        let request = stored_dispatch(&claimed, DispatchOrigin::Approval, &owner);
        match self
            .dispatch_and_link(kind, &mbid, &request, claimed.generation)
            .await?
        {
            Dispatched::Failed(DispatchError::Busy { operation }) => {
                self.store
                    .restore_status(
                        kind,
                        &mbid,
                        RequestStatus::AwaitingApproval,
                        RequestStatus::Pending,
                        claimed.generation,
                    )
                    .await?;
                Err(RequestsError::Busy { operation })
            }
            Dispatched::Failed(DispatchError::Failed(cause)) => {
                tracing::error!(%cause, "approved dispatch failed");
                self.store
                    .mark_dispatch_failed(kind, &mbid, now, Some(claimed.generation))
                    .await?;
                self.events.approvals_changed();
                self.notify_requesters_changed(&claimed);
                Ok(Decided::ApprovedNotStarted {
                    title: record_title(&record),
                })
            }
            Dispatched::Stale => {
                self.events.approvals_changed();
                self.notify_requesters_changed(&claimed);
                Ok(Decided::ApprovedStale)
            }
            Dispatched::Linked(_) => {
                self.events.approvals_changed();
                self.notify_requesters_changed(&claimed);
                Ok(Decided::Approved {
                    title: record_title(&record),
                })
            }
        }
    }

    /// Decide one approval card in one write: the albums in `approve`
    /// still waiting on it are approved and every other album waiting on it
    /// is rejected. Each approved album then starts its download as a
    /// single approval does; one a crash or a busy database leaves
    /// unstarted reads authorized and is started by the waiting pass. The
    /// card's requester hears the outcome once.
    pub async fn decide_card(
        &self,
        admin: &Admin,
        batch_id: &str,
        approve: &[String],
    ) -> Result<CardDecisionResult, RequestsError> {
        let batches = BatchStore::new(self.library.clone());
        let head = batches
            .head(batch_id)
            .await?
            .filter(|head| matches!(head.source, BatchSource::Playlist | BatchSource::Import))
            .ok_or(RequestsError::NotFound)?;
        let waiting = batches.card_items(&head.id).await?;
        let wanted: HashSet<String> = approve
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .collect();
        let on_card: HashSet<&str> = waiting
            .iter()
            .map(|item| item.musicbrainz_id.as_str())
            .collect();
        let skipped = wanted
            .iter()
            .filter(|id| !on_card.contains(id.as_str()))
            .count();
        let claims = waiting
            .iter()
            .map(|item| {
                (
                    item.musicbrainz_id.clone(),
                    to_u64(item.generation),
                    wanted.contains(&item.musicbrainz_id),
                )
            })
            .collect();
        let now = self.now_epoch();
        let today = super::scheduled::today_utc(i64::try_from(now).unwrap_or(i64::MAX));
        let (approved, rejected) = self
            .store
            .decide_card(
                head.request_kind,
                claims,
                Some(admin.username_display().to_owned()),
                now,
                &today,
                Some(crate::requests::sqlite::CardNotifyMeta {
                    batch_id: head.id.clone(),
                    name: head.name.clone(),
                    user_id: head.user_id.clone(),
                }),
            )
            .await?;
        let approved_count = u32::try_from(approved.len()).unwrap_or(u32::MAX);
        // The requester hears as soon as the decision is written, whatever
        // starting the downloads then comes to.
        if approved_count > 0 || rejected > 0 {
            let request_kind = match head.request_kind {
                RequestKind::Album => RequestBatchKind::Album,
                RequestKind::Track => RequestBatchKind::Track,
            };
            self.events.notify(
                &head.user_id,
                UserNotice::RequestsDecided(RequestsDecided {
                    event_id: new_event_id(),
                    batch_id: head.id.clone(),
                    name: head.name.clone(),
                    request_kind,
                    approved: approved_count,
                    rejected,
                }),
            );
            self.events.approvals_changed();
        }
        let mut woke_scheduled = false;
        for claimed in &approved {
            if claimed.is_scheduled() {
                woke_scheduled = true;
            } else {
                self.start_card_item(admin, claimed, now).await;
            }
        }
        if woke_scheduled {
            self.wake_scheduled();
        }
        Ok(CardDecisionResult {
            approved: approved_count,
            rejected,
            skipped: u32::try_from(skipped).unwrap_or(u32::MAX),
        })
    }

    /// Start the download of one album or song a card approved. A busy database
    /// leaves it to the waiting pass; a dispatch that fails reads failed,
    /// as a single approval's does.
    async fn start_card_item(&self, admin: &Admin, claimed: &RequestRecord, now: u64) {
        let owner = claimed
            .user_id
            .clone()
            .unwrap_or_else(|| admin.user_id().to_owned());
        let request = stored_dispatch(claimed, DispatchOrigin::Approval, &owner);
        match self
            .dispatch_and_link(claimed.kind, &claimed.key, &request, claimed.generation)
            .await
        {
            Ok(Dispatched::Linked(_) | Dispatched::Stale) => {}
            Ok(Dispatched::Failed(DispatchError::Busy { .. }))
            | Err(RequestsError::Busy { .. }) => {
                tracing::info!(
                    key = %claimed.key,
                    kind = claimed.kind.as_str(),
                    "approved request left to the waiting pass: the database was busy"
                );
            }
            Ok(Dispatched::Failed(DispatchError::Failed(cause))) => {
                tracing::error!(%cause, "approved dispatch failed");
                if let Err(error) = self
                    .store
                    .mark_dispatch_failed(claimed.kind, &claimed.key, now, Some(claimed.generation))
                    .await
                {
                    tracing::warn!(
                        key = %claimed.key,
                        kind = claimed.kind.as_str(),
                        ?error,
                        "approved request not marked failed"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    key = %claimed.key,
                    kind = claimed.kind.as_str(),
                    ?error,
                    "approved request did not start"
                );
            }
        }
    }

    /// Reject one waiting ask.
    pub async fn reject_request(
        &self,
        admin: &Admin,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let now = self.now_epoch();
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Ok(Decided::NotFound);
        };
        if record.status != RequestStatus::AwaitingApproval {
            return Ok(Decided::NotWaiting {
                status: record.status.as_str().to_owned(),
            });
        }
        let claimed = self
            .store
            .claim_rejection(
                kind,
                &mbid,
                Some(admin.username_display().to_owned()),
                now,
                record.generation,
            )
            .await?;
        if !claimed {
            let status = self
                .store
                .get(kind, &mbid)
                .await?
                .map(|row| row.status.as_str().to_owned())
                .unwrap_or_else(|| "changed".to_owned());
            return Ok(Decided::NotWaiting { status });
        }
        self.events.approvals_changed();
        self.notify_requesters_changed(&record);
        Ok(Decided::Rejected {
            title: record_title(&record),
        })
    }

    /// Cancel one ask. Membership is checked first, so someone else's
    /// request answers as an unknown id whatever its status.
    pub async fn cancel_one(
        &self,
        principal: &Principal,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        self.require_member(principal, kind, &mbid).await?;
        let now = self.now_epoch();
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        if !principal.is_admin() {
            let outcome = self
                .requester_cancel(kind, &mbid, principal.user_id(), now, false)
                .await?;
            if record.status == RequestStatus::AwaitingApproval
                && matches!(
                    outcome,
                    RequesterCancel::CancelledDirect | RequesterCancel::CancelledTask
                )
            {
                self.events.approvals_changed();
            }
            if record.scheduled_for.is_some()
                && matches!(
                    outcome,
                    RequesterCancel::CancelledDirect | RequesterCancel::CancelledTask
                )
            {
                self.wake_scheduled();
            }
            return requester_decided(outcome, &record);
        }
        if record.status == RequestStatus::AwaitingApproval
            || (record.status == RequestStatus::Queued && record.task_id.is_none())
        {
            let was_approval = record.status == RequestStatus::AwaitingApproval;
            if !self
                .store
                .cancel(kind, &mbid, now, Some(record.generation))
                .await?
            {
                return Ok(Decided::Changed);
            }
            // Approval cancellation revokes the persisted capability after
            // winning the generation CAS.
            self.store
                .set_dispatch_authorized(kind, &mbid, false)
                .await?;
            if was_approval {
                self.events.approvals_changed();
            }
            if record.scheduled_for.is_some() {
                self.wake_scheduled();
            }
            return Ok(Decided::CancelledRequest {
                title: record_title(&record),
            });
        }
        if !record.status.is_cancellable() {
            return Ok(Decided::CannotCancel {
                status: record.status,
            });
        }
        Ok(
            match self.admin_stop(kind, &mbid, &record, now, false).await? {
                AdminStop::StopFailed => Decided::StopFailed,
                AdminStop::Changed => Decided::Changed,
                AdminStop::Cancelled => Decided::CancelledDownload {
                    title: record_title(&record),
                },
            },
        )
    }

    /// Withdraw `principal`'s own ask for `mbid`, whatever their role,
    /// while nobody else asked for it too: a request someone else also
    /// waits for is left standing. Work done for a person, such as a synced
    /// playlist taking back what it filed, cancels this way and never as an
    /// admin.
    pub(crate) async fn withdraw_ask(
        &self,
        principal: &Principal,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        if !self
            .store
            .is_requester(kind, &mbid, principal.user_id())
            .await?
        {
            return Err(RequestsError::NotFound);
        }
        // Decided in the cancel's own write: a request that started, or
        // that someone else joined, meanwhile is left standing.
        match self
            .requester_cancel(kind, &mbid, principal.user_id(), self.now_epoch(), true)
            .await?
        {
            RequesterCancel::Denied(_) => Ok(Decided::Changed),
            outcome => {
                if record.status == RequestStatus::AwaitingApproval
                    && matches!(
                        outcome,
                        RequesterCancel::CancelledDirect | RequesterCancel::CancelledTask
                    )
                {
                    self.events.approvals_changed();
                }
                requester_decided(outcome, &record)
            }
        }
    }

    /// After an admin stopped a row's download, make the row read
    /// cancelled. Stopping the download already settles a linked live row
    /// as cancelled in the same write; a row it did not reach is cancelled
    /// here at its current generation, if it may still be (`waiting` lets
    /// a row awaiting approval through) and still follows the download that
    /// was stopped (`stopped`). Answers whether the row reads cancelled.
    async fn land_admin_cancel(
        &self,
        kind: RequestKind,
        mbid: &str,
        stopped: Option<&str>,
        now: u64,
        waiting: bool,
    ) -> Result<bool, RequestsError> {
        let Some(current) = self.store.get(kind, mbid).await? else {
            return Ok(false);
        };
        if current.status == RequestStatus::Cancelled {
            return Ok(true);
        }
        // Linked to a new download meanwhile: that one keeps running.
        if current.task_id.as_deref() != stopped {
            return Ok(false);
        }
        let open = current.status.is_cancellable()
            || (waiting && current.status == RequestStatus::AwaitingApproval);
        if !open {
            return Ok(false);
        }
        self.store
            .cancel(kind, mbid, now, Some(current.generation))
            .await
    }

    /// Retry one terminal ask. An ordinary user may only
    /// dispatch a generation that already carries approval provenance;
    /// anything else rejoins the queue. Membership is checked first, so
    /// someone else's request answers as an unknown id whatever its status.
    pub async fn retry_request(
        &self,
        principal: &Principal,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        self.require_member(principal, kind, &mbid).await?;
        self.retry_with(principal, &mbid, kind, false).await
    }

    /// Refuse a caller who is neither an admin nor on the request with the
    /// unknown-id answer, so the refusal says nothing about the row.
    pub(super) async fn require_member(
        &self,
        principal: &Principal,
        kind: RequestKind,
        mbid: &str,
    ) -> Result<(), RequestsError> {
        if principal.is_admin()
            || self
                .store
                .is_requester(kind, mbid, principal.user_id())
                .await?
        {
            Ok(())
        } else {
            Err(RequestsError::NotFound)
        }
    }

    /// Take a single from its album: a failed track request whose download
    /// found only the album's version of the song is retried, and this
    /// time the album's track imports as the song when it is the right
    /// track. The person's click is the choice; the retry keeps the
    /// request's approval, like any retry.
    pub async fn take_album_version(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<Decided, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        let kind = RequestKind::Track;
        self.require_member(principal, kind, &mbid).await?;
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        let offered = match record.task_id.as_deref() {
            Some(task_id) if record.status == RequestStatus::Failed => self
                .dispatch
                .album_version_only(task_id)
                .await
                .map_err(dispatch_fault)?,
            _ => false,
        };
        if !offered {
            return Err(RequestsError::Conflict {
                message: "This request has no album version to take".to_owned(),
            });
        }
        // A song the server holds now needs no album version: it lands for
        // whoever waits on the row. Checked before approval so a plain user
        // reads why nothing will start.
        self.retry_door(kind, &mbid).await?;
        // Waiting for approval would drop the choice: the retry would be
        // dispatched later as a plain one.
        if !record.dispatch_authorized && !auto_approves(principal.role()) {
            return Err(RequestsError::Conflict {
                message: "This request needs approval first".to_owned(),
            });
        }
        self.retry_with(principal, &mbid, kind, true).await
    }

    /// The held door for a retry, run for the row's requesters: an album the
    /// server holds whole, or a song it holds, lands for everyone waiting
    /// on the row (each under their own approval, never over a removal made
    /// since their ask), and the answer says nothing will be fetched. An
    /// album row settles as imported; a song row keeps its status.
    pub(super) async fn retry_door(
        &self,
        kind: RequestKind,
        mbid: &str,
    ) -> Result<(), RequestsError> {
        let key = mbid.to_lowercase();
        let Some(held) = held_for(&self.library, kind, std::slice::from_ref(&key))
            .await?
            .into_values()
            .find(Held::complete)
        else {
            return Ok(());
        };
        match kind {
            RequestKind::Album => {
                self.store
                    .settle_in_library_quiet(&key, WatchOutcome::InLibrary, self.now_epoch())
                    .await?;
            }
            RequestKind::Track => {
                let row = row_key(kind, &key);
                let at = self.library.clock().now_ms();
                let notifications = self.library.notifications().clone();
                self.library
                    .write("requests.retry_held", move |tx| {
                        let asked = land_held(tx, &row, &held.album_id, at)?;
                        let mask = if notifications.accepts(
                            crate::notifications_port::NotificationEventKind::ApprovalWaiting,
                        ) {
                            crate::notifications_port::NotificationEventKind::ApprovalWaiting.bit()
                        } else {
                            0
                        };
                        let mut events = Vec::new();
                        push_asked_events(&mut events, asked, &row, at, mask);
                        for event in events {
                            notifications.record(tx, event)?;
                        }
                        Ok(())
                    })
                    .await
                    .map_err(|error| lane_error("requests.retry_held", error))?;
            }
        }
        Err(RequestsError::AlreadyInLibrary)
    }

    /// Retry one terminal ask; `album_version` takes a single from its
    /// album (see [`Self::take_album_version`]).
    async fn retry_with(
        &self,
        principal: &Principal,
        mbid: &str,
        kind: RequestKind,
        album_version: bool,
    ) -> Result<Decided, RequestsError> {
        let mbid = mbid.to_owned();
        let now = self.now_epoch();
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        if !record.status.is_retryable() {
            return Ok(Decided::CannotRetry {
                status: record.status,
            });
        }
        // What arrived another way after the request failed is not fetched
        // again. A read that fails stays an error, never "not held".
        self.retry_door(kind, &mbid).await?;
        let prior_status = record.status;
        let can_dispatch = record.dispatch_authorized || auto_approves(principal.role());
        let target = if can_dispatch {
            RequestStatus::Pending
        } else {
            RequestStatus::AwaitingApproval
        };
        let claim = self
            .store
            .claim_retry(
                kind,
                &mbid,
                principal.user_id(),
                target,
                can_dispatch,
                principal.is_admin(),
                now,
                record.generation,
            )
            .await?;
        let generation = match claim {
            crate::requests::ledger::RetryClaim::Claimed { generation, .. } => generation,
            crate::requests::ledger::RetryClaim::Lost => {
                // The row changed, or the caller left it, since the check.
                let Some(current) = self.store.get(kind, &mbid).await? else {
                    return Err(RequestsError::NotFound);
                };
                self.require_member(principal, kind, &mbid).await?;
                return Ok(Decided::CannotRetry {
                    status: current.status,
                });
            }
        };
        if target == RequestStatus::AwaitingApproval {
            self.events.approvals_changed();
            return Ok(Decided::RetryAwaitingApproval);
        }
        let owner = record
            .user_id
            .clone()
            .unwrap_or_else(|| principal.user_id().to_owned());
        let mut request = stored_dispatch(&record, DispatchOrigin::Retry, &owner);
        if let DispatchTarget::Track {
            album_version: from_album,
            ..
        } = &mut request.target
        {
            *from_album = album_version;
        }
        match self
            .dispatch_and_link(kind, &mbid, &request, generation)
            .await?
        {
            Dispatched::Failed(DispatchError::Busy { operation }) => {
                self.store
                    .update_status(kind, &mbid, prior_status, None, Some(generation))
                    .await?;
                Err(RequestsError::Busy { operation })
            }
            Dispatched::Failed(DispatchError::Failed(cause)) => {
                tracing::error!(%cause, "retry dispatch failed");
                self.store
                    .update_status(kind, &mbid, prior_status, None, Some(generation))
                    .await?;
                Ok(Decided::RetryNotStarted)
            }
            Dispatched::Stale => Ok(Decided::RetryStale),
            Dispatched::Linked(_) => Ok(Decided::Retried {
                title: record_title(&record),
            }),
        }
    }

    /// Clear one history row. Membership is checked first, so another
    /// user's request answers the same 404 as an unknown id; admins
    /// delete the row while users dismiss it from their own view.
    pub async fn clear_history_item(
        &self,
        principal: &Principal,
        mbid: &str,
        kind: RequestKind,
    ) -> Result<ClearHistoryResponse, RequestsError> {
        let mbid = validate_mbid(mbid)?;
        self.require_member(principal, kind, &mbid).await?;
        let Some(record) = self.store.get(kind, &mbid).await? else {
            return Err(RequestsError::NotFound);
        };
        if !record.status.is_clearable() {
            return Ok(ClearHistoryResponse { success: false });
        }
        let cleared = if principal.is_admin() {
            self.store.delete(kind, &mbid).await?
        } else {
            self.store
                .dismiss(kind, &mbid, principal.user_id(), self.now_epoch())
                .await?
        };
        Ok(ClearHistoryResponse { success: cleared })
    }

    /// Quiet admin cancel of one row for batch-cancel: only live rows
    /// cancel, and approval cancels revoke the persisted capability.
    async fn admin_cancel_one(
        &self,
        kind: RequestKind,
        mbid: &str,
        now: u64,
    ) -> Result<bool, RequestsError> {
        let Some(record) = self.store.get(kind, mbid).await? else {
            return Ok(false);
        };
        if !record.status.is_active() {
            return Ok(false);
        }
        if self.admin_stop(kind, mbid, &record, now, true).await? != AdminStop::Cancelled {
            return Ok(false);
        }
        if record.status == RequestStatus::AwaitingApproval {
            self.store
                .set_dispatch_authorized(kind, mbid, false)
                .await?;
            self.events.approvals_changed();
        }
        Ok(true)
    }

    /// Stop a row's linked download for an admin, then make the row read
    /// cancelled ([`Self::land_admin_cancel`]).
    async fn admin_stop(
        &self,
        kind: RequestKind,
        mbid: &str,
        record: &RequestRecord,
        now: u64,
        waiting: bool,
    ) -> Result<AdminStop, RequestsError> {
        if let Some(task_id) = record.task_id.as_deref()
            && !cancel_linked(&self.dispatch, task_id).await
        {
            return Ok(AdminStop::StopFailed);
        }
        if !self
            .land_admin_cancel(kind, mbid, record.task_id.as_deref(), now, waiting)
            .await?
        {
            return Ok(AdminStop::Changed);
        }
        Ok(AdminStop::Cancelled)
    }

    /// A requester's cancel of one row. The task cancels under the
    /// immutable primary owner, never the actor (a co-requester
    /// can never replace the attribution). A row whose download could not
    /// be stopped, or that changed meanwhile, is put back as it was.
    async fn requester_cancel(
        &self,
        kind: RequestKind,
        mbid: &str,
        user_id: &str,
        now: u64,
        withdraw: bool,
    ) -> Result<RequesterCancel, RequestsError> {
        let decision = self
            .store
            .prepare_requester_cancel(kind, mbid, user_id, now, withdraw)
            .await?;
        let Some(decision) = decision else {
            return Ok(RequesterCancel::NotFound);
        };
        let (prior_status, task_id, generation) = match decision {
            CancelDecision::Denied { prior_status } => {
                return Ok(RequesterCancel::Denied(prior_status));
            }
            CancelDecision::Detached => return Ok(RequesterCancel::Detached),
            CancelDecision::CancelledDirect => return Ok(RequesterCancel::CancelledDirect),
            CancelDecision::CancelTask {
                prior_status,
                task_id,
                generation,
                ..
            } => (prior_status, task_id, generation),
        };
        let outcome = if let Some(task_id) = task_id.as_deref()
            && !cancel_linked(&self.dispatch, task_id).await
        {
            RequesterCancel::StopFailed
        } else if !self.store.cancel(kind, mbid, now, Some(generation)).await? {
            RequesterCancel::Changed
        } else {
            return Ok(RequesterCancel::CancelledTask);
        };
        self.store
            .restore_status(
                kind,
                mbid,
                prior_status,
                RequestStatus::Cancelling,
                generation,
            )
            .await?;
        Ok(outcome)
    }
}
