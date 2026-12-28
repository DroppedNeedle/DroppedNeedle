//! SQLite batch-filing and approval-card writes shared by album and track
//! request batches.

use std::collections::{HashMap, HashSet};

use rusqlite::params;

use super::requests::{attach_tx, begin_tx, gate_refusal, load_record_tx, row_key};
use super::{RequestStore, lane_error, ms_from_secs};
use crate::db::to_i64;
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
};
use crate::requests::batches::models::BatchOutcome;
use crate::requests::batches::store::{BatchWrite, NewBatch};
use crate::requests::error::RequestsError;
use crate::requests::ledger::{BeginOutcome, QuotaGate, RequestRecord, RequestStatus};
use crate::requests::models::RequestKind;
use crate::requests::sql;
use crate::requests::waits;

/// Card metadata passed into [`RequestStore::decide_card`] so the summary
/// `request_decided` alert writes inside the same SQLite transaction.
pub(crate) struct CardNotifyMeta {
    pub batch_id: String,
    pub name: String,
    pub user_id: String,
}

impl RequestStore {
    /// File an album or track request batch in one write. A batch id already
    /// taken claims nothing and answers its owner. Otherwise the quota gate
    /// counts `asker`'s window once, each record is claimed, live rows and
    /// `joins` are joined, every item marked `Requested` records what happened
    /// to it, and the batch is written with its items. When `allow_empty` is
    /// false, a batch that filed nothing writes nothing; when true, the batch
    /// head and skipped items are persisted so idempotency replay works even
    /// when zero items needed a new request.
    pub(crate) async fn file_batch(
        &self,
        records: Vec<RequestRecord>,
        joins: Vec<String>,
        asker: (String, String),
        gate: Option<QuotaGate>,
        mut batch: NewBatch,
        allow_empty: bool,
    ) -> Result<BatchWrite, RequestsError> {
        let now = self.db.now_epoch();
        let notifications = self.db.notifications().clone();
        self.db
            .write("requests.batches.file", move |tx| {
                if let Some(owner) = batch.owner_tx(tx)? {
                    return Ok(BatchWrite::Taken { owner });
                }
                let (user_id, name) = asker;
                if let Some(refusal) = gate_refusal(tx, &user_id, gate, now)? {
                    return Ok(BatchWrite::Refused(refusal));
                }
                let kind = batch.head.request_kind;
                let made_from = batch.made_from;
                let mut filed = HashSet::new();
                let mut won = Vec::new();
                for record in records {
                    match begin_tx(tx, record, made_from)? {
                        BeginOutcome::Won(record) => {
                            filed.insert(row_key(kind, &record.key));
                            won.push(record);
                        }
                        BeginOutcome::Existing(winner) => {
                            let stored = row_key(kind, &winner.key);
                            if attach_tx(tx, &stored, &user_id, Some(&name), now, made_from, false)?
                            {
                                if kind == RequestKind::Album {
                                    tx.execute(
                                        sql::OWN_FOLLOW_ROW.text(),
                                        params![stored, user_id],
                                    )?;
                                }
                                filed.insert(stored);
                            }
                        }
                    }
                }
                for key in joins {
                    let stored = row_key(kind, &key);
                    if attach_tx(tx, &stored, &user_id, Some(&name), now, made_from, false)? {
                        if kind == RequestKind::Album {
                            tx.execute(sql::OWN_FOLLOW_ROW.text(), params![stored, user_id])?;
                        }
                        filed.insert(stored);
                    }
                }
                if filed.is_empty() && !allow_empty {
                    return Ok(BatchWrite::NothingFiled);
                }
                let generations: HashMap<String, u64> = won
                    .iter()
                    .map(|record| (row_key(kind, &record.key), record.generation))
                    .collect();
                for item in &mut batch.items {
                    if item.outcome == BatchOutcome::Requested && !filed.contains(&item.item_key) {
                        item.outcome = BatchOutcome::NotRequested;
                    }
                    item.request_generation = generations.get(&item.item_key).copied();
                }
                batch.insert_tx(tx)?;
                let waiting_count = won
                    .iter()
                    .filter(|record| record.status == RequestStatus::AwaitingApproval)
                    .count();
                if waiting_count > 0
                    && notifications.accepts(NotificationEventKind::ApprovalWaiting)
                {
                    notifications.record(
                        tx,
                        NotificationEvent {
                            kind: NotificationEventKind::ApprovalWaiting,
                            audience: NotificationAudience::Admins,
                            dedupe_key: format!("approval_waiting:card:{}", batch.head.id),
                            payload: NotificationPayload {
                                batch_id: Some(batch.head.id.clone()),
                                batch_name: Some(batch.head.name.clone()),
                                request_kind: Some(kind.as_str().to_owned()),
                                requester_name: Some(name),
                                count: Some(u32::try_from(waiting_count).unwrap_or(u32::MAX)),
                                ..Default::default()
                            },
                        },
                    )?;
                }
                Ok(BatchWrite::Filed { won })
            })
            .await
            .map_err(|error| lane_error("requests.batches.file", error))
    }

    /// Decide an approval card's albums or songs in one write: each `(key,
    /// generation, approve)` still waiting at that generation is approved as
    /// [`Self::claim_approval`] approves (holding future-dated rows in `queued`
    /// until `today_utc` arrives), or rejected as [`Self::claim_rejection`]
    /// rejects. Answers the approved rows as the claim left them and how many
    /// were rejected; a row that moved on is neither.
    pub(crate) async fn decide_card(
        &self,
        kind: RequestKind,
        claims: Vec<(String, u64, bool)>,
        reviewer_name: Option<String>,
        now: u64,
        today_utc: &str,
        card: Option<CardNotifyMeta>,
    ) -> Result<(Vec<RequestRecord>, u32), RequestsError> {
        let notifications = self.db.notifications().clone();
        let today = today_utc.to_owned();
        self.db
            .write("requests.decide_card", move |tx| {
                let mut approved = Vec::new();
                let mut rejected = 0_u32;
                for (key, generation, approve) in claims {
                    let stored = row_key(kind, &key);
                    let (statement, status) = if approve {
                        let hold_until_release = load_record_tx(tx, &stored)?
                            .and_then(|row| row.scheduled_for)
                            .is_some_and(|date| date.as_str() > today.as_str());
                        if hold_until_release {
                            (sql::CLAIM_APPROVAL_SCHEDULED.text(), RequestStatus::Queued)
                        } else {
                            (sql::CLAIM_APPROVAL.text(), RequestStatus::Pending)
                        }
                    } else {
                        (sql::CLAIM_REJECTION.text(), RequestStatus::Rejected)
                    };
                    let changed = tx.execute(
                        statement,
                        params![
                            stored,
                            status,
                            reviewer_name,
                            ms_from_secs(now),
                            RequestStatus::AwaitingApproval,
                            to_i64(generation)
                        ],
                    )?;
                    if changed == 0 {
                        continue;
                    }
                    if approve {
                        waits::approve(tx, &stored)?;
                        approved.extend(load_record_tx(tx, &stored)?);
                    } else {
                        waits::end_request(tx, &stored)?;
                        rejected += 1;
                    }
                }
                if let Some(card) = card
                    && (!approved.is_empty() || rejected > 0)
                    && notifications.accepts(NotificationEventKind::RequestDecided)
                {
                    notifications.record(
                        tx,
                        NotificationEvent {
                            kind: NotificationEventKind::RequestDecided,
                            audience: NotificationAudience::Users(vec![card.user_id]),
                            dedupe_key: format!("request_decided:card:{}:{now}", card.batch_id),
                            payload: NotificationPayload {
                                batch_id: Some(card.batch_id),
                                batch_name: Some(card.name),
                                request_kind: Some(kind.as_str().to_owned()),
                                approved: Some(u32::try_from(approved.len()).unwrap_or(u32::MAX)),
                                rejected: Some(rejected),
                                ..Default::default()
                            },
                        },
                    )?;
                }
                Ok((approved, rejected))
            })
            .await
            .map_err(|error| lane_error("requests.decide_card", error))
    }
}
