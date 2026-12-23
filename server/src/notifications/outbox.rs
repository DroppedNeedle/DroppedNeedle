//! Transactional outbox writes (`AppNotificationSink`), `notify.deliver` batch
//! loading, exact-id delivery commits, poison-pill drops, and failure tracking.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::jobs::queue::{JobCtx, JobError, JobKind, JobQueue};
use rusqlite::{OptionalExtension, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};

use super::sql;
use super::store::NotificationStore;
use super::{
    BURST_COOLDOWN_MS, CIRCUIT_BREAKER_LIMIT, DeliveryErrorCode, NotificationAudience,
    NotificationEvent, NotificationEventKind, NotificationSink, OUTBOX_EXPIRY_MS,
    QUIET_COALESCE_MS,
};

/// Durable job kind for coalesced outbound notification delivery.
pub const NOTIFY_DELIVER_KIND: JobKind = JobKind::new("notify.deliver");

/// Payload stored on one `notify.deliver` durable job row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyJobPayload {
    pub target_id: String,
}

/// Snapshot loaded at the start of a `notify.deliver` run.
pub(crate) struct DeliveryBatch {
    pub(crate) target: sql::TargetRow,
    pub(crate) rows: Vec<sql::OutboxRow>,
}

impl NotificationStore {
    /// Start-of-run load for `notify.deliver`: prune `> 24h` rows and fetch target + up to 50 rows.
    pub(crate) async fn load_delivery_batch(
        &self,
        target_id: &str,
        now_ms: i64,
    ) -> Result<Option<DeliveryBatch>, DbError> {
        let tid = target_id.to_owned();
        let cutoff = now_ms.saturating_sub(OUTBOX_EXPIRY_MS);
        self.db
            .write(Lane::Background, "notifications.deliver.load", move |tx| {
                let Some(target) = tx
                    .prepare_cached(sql::GET_TARGET.text())?
                    .query_row([&tid], sql::TargetRow::read)
                    .optional()?
                else {
                    return Ok(None);
                };
                tx.prepare_cached(sql::PRUNE_OUTBOX_EXPIRED.text())?
                    .execute(params![&tid, cutoff])?;
                let rows = tx
                    .prepare_cached(sql::LOAD_OUTBOX_BATCH.text())?
                    .query_map([&tid], sql::OutboxRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(Some(DeliveryBatch { target, rows }))
            })
            .await
    }

    /// Re-enqueue `notify.deliver` for `target_id` at `due_at` and complete the
    /// current running job inside one transaction, spending 0 retry attempts.
    pub async fn continue_job_at(
        &self,
        job: JobCtx,
        target_id: &str,
        due_at: i64,
    ) -> Result<(), JobError> {
        let tid = target_id.to_owned();
        let jobs = self.jobs.clone();
        self.db
            .write(
                Lane::Background,
                "notifications.deliver.continue",
                move |tx| {
                    jobs.enqueue_at(
                        tx,
                        NOTIFY_DELIVER_KIND,
                        &tid,
                        &NotifyJobPayload {
                            target_id: tid.clone(),
                        },
                        due_at,
                    )?;
                    job.complete(tx)?;
                    Ok::<_, JobError>(())
                },
            )
            .await
    }

    /// Commit a successful delivery: delete exact delivered outbox row ids, stamp
    /// `last_sent_at`, clear errors, and enqueue continuation at `+15s` if more rows remain.
    pub async fn commit_delivered(
        &self,
        job: JobCtx,
        target_id: &str,
        delivered_ids: Vec<i64>,
        now_ms: i64,
    ) -> Result<(), JobError> {
        let tid = target_id.to_owned();
        let jobs = self.jobs.clone();
        self.db
            .write(Lane::Background, "notifications.deliver.done", move |tx| {
                delete_exact_ids(tx, &tid, &delivered_ids)?;
                tx.prepare_cached(sql::MARK_DELIVERED.text())?
                    .execute(params![&tid, now_ms])?;
                let remaining: i64 = tx
                    .prepare_cached(sql::COUNT_OUTBOX.text())?
                    .query_row([&tid], |r| r.get(0))?;
                if remaining > 0 {
                    jobs.enqueue_at(
                        tx,
                        NOTIFY_DELIVER_KIND,
                        &tid,
                        &NotifyJobPayload {
                            target_id: tid.clone(),
                        },
                        now_ms.saturating_add(BURST_COOLDOWN_MS),
                    )?;
                }
                job.complete(tx)?;
                Ok::<_, JobError>(())
            })
            .await
    }

    /// Drop a poison-pill batch (`400`/`413`/`422`), record `payload_refused`,
    /// and continue at `+15s` if more rows remain.
    pub async fn drop_refused_batch(
        &self,
        job: JobCtx,
        target_id: &str,
        refused_ids: Vec<i64>,
        now_ms: i64,
    ) -> Result<(), JobError> {
        let tid = target_id.to_owned();
        let jobs = self.jobs.clone();
        self.db
            .write(
                Lane::Background,
                "notifications.deliver.drop_refused",
                move |tx| {
                    delete_exact_ids(tx, &tid, &refused_ids)?;
                    tx.prepare_cached(sql::MARK_FAILED.text())?
                        .execute(params![&tid, DeliveryErrorCode::PayloadRefused, now_ms, 1])?;
                    let remaining: i64 = tx
                        .prepare_cached(sql::COUNT_OUTBOX.text())?
                        .query_row([&tid], |r| r.get(0))?;
                    if remaining > 0 {
                        jobs.enqueue_at(
                            tx,
                            NOTIFY_DELIVER_KIND,
                            &tid,
                            &NotifyJobPayload {
                                target_id: tid.clone(),
                            },
                            now_ms.saturating_add(BURST_COOLDOWN_MS),
                        )?;
                    }
                    job.complete(tx)?;
                    Ok::<_, JobError>(())
                },
            )
            .await
    }

    /// Record a delivery failure on `target_id`. Returns `true` if the target was paused.
    pub async fn record_failure(
        &self,
        target_id: &str,
        code: DeliveryErrorCode,
        now_ms: i64,
        clear_outbox: bool,
        force_pause: bool,
    ) -> Result<bool, DbError> {
        let tid = target_id.to_owned();
        let paused = self
            .db
            .write(Lane::Background, "notifications.deliver.fail", move |tx| {
                let prior = tx
                    .prepare_cached(sql::GET_TARGET.text())?
                    .query_row([&tid], sql::TargetRow::read)
                    .optional()?;
                let Some(prior) = prior else {
                    return Ok(false);
                };
                let next_failures = u32::try_from(prior.consecutive_failures)
                    .unwrap_or(u32::MAX)
                    .saturating_add(1);
                let hit_breaker = next_failures >= CIRCUIT_BREAKER_LIMIT;
                let should_pause = force_pause || hit_breaker;
                let stored_code = if !force_pause && hit_breaker {
                    DeliveryErrorCode::AutoDisabled
                } else {
                    code
                };
                tx.prepare_cached(sql::MARK_FAILED.text())?
                    .execute(params![
                        &tid,
                        stored_code,
                        now_ms,
                        if should_pause { 0 } else { 1 }
                    ])?;
                if clear_outbox || should_pause {
                    tx.prepare_cached(sql::DELETE_TARGET_OUTBOX.text())?
                        .execute([&tid])?;
                }
                Ok::<_, DbError>(should_pause)
            })
            .await?;
        if paused {
            self.refresh_mask().await;
        }
        Ok(paused)
    }
}

/// Transactional [`NotificationSink`] injected into `AcquireStores::open`.
pub struct AppNotificationSink {
    pub(super) clock: Arc<dyn Clock>,
    pub(super) jobs: JobQueue,
    pub(super) active_mask: Arc<AtomicU32>,
}

impl NotificationSink for AppNotificationSink {
    fn accepts(&self, kind: NotificationEventKind) -> bool {
        (self.active_mask.load(Ordering::Acquire) & kind.bit()) != 0
    }

    fn record(&self, tx: &Transaction<'_>, event: NotificationEvent) -> Result<(), DbError> {
        if !self.accepts(event.kind) {
            return Ok(());
        }
        let bit = i64::from(event.kind.bit());
        let targets: Vec<sql::TargetDispatch> = match &event.audience {
            NotificationAudience::Admins => {
                let mut stmt = tx.prepare_cached(sql::ADMIN_ENABLED_FOR_BIT.text())?;
                stmt.query_map([bit], sql::TargetDispatch::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            NotificationAudience::Users(user_ids) => {
                let mut seen = HashSet::with_capacity(user_ids.len());
                let mut found = Vec::new();
                let mut stmt = tx.prepare_cached(sql::USER_ENABLED_FOR_BIT.text())?;
                for uid in user_ids {
                    if !seen.insert(uid.as_str()) {
                        continue;
                    }
                    let rows = stmt
                        .query_map(params![uid, bit], sql::TargetDispatch::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    found.extend(rows);
                }
                found
            }
        };
        if targets.is_empty() {
            return Ok(());
        }
        let payload_json = serde_json::to_string(&event.payload)?;
        let now_ms = self.clock.now_ms();
        let mut insert = tx.prepare_cached(sql::INSERT_OUTBOX.text())?;
        let mut prune = tx.prepare_cached(sql::PRUNE_OUTBOX_CAP.text())?;
        for target in targets {
            let changed = insert.execute(params![
                &target.id,
                event.kind,
                &event.dedupe_key,
                &payload_json,
                now_ms
            ])?;
            if changed == 0 {
                continue;
            }
            prune.execute([&target.id])?;
            let due_at = match target.last_sent_at {
                Some(last) if now_ms.saturating_sub(last.0) < BURST_COOLDOWN_MS => (now_ms
                    .saturating_add(QUIET_COALESCE_MS))
                .max(last.0.saturating_add(BURST_COOLDOWN_MS)),
                _ => now_ms.saturating_add(QUIET_COALESCE_MS),
            };
            self.jobs
                .enqueue_at(
                    tx,
                    NOTIFY_DELIVER_KIND,
                    &target.id,
                    &NotifyJobPayload {
                        target_id: target.id.clone(),
                    },
                    due_at,
                )
                .map_err(|e| match e {
                    JobError::Db(db) => db,
                    other => DbError::WriteFailed {
                        operation: "notifications.enqueue".to_owned(),
                        cause: other.to_string(),
                    },
                })?;
        }
        Ok(())
    }
}

fn delete_exact_ids(tx: &Transaction<'_>, target_id: &str, ids: &[i64]) -> Result<(), DbError> {
    if ids.is_empty() {
        return Ok(());
    }
    let query = sql::delete_outbox_ids(ListLen::new(ids.len()));
    let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(ids.len() + 1);
    values.push(rusqlite::types::Value::Text(target_id.to_owned()));
    for id in ids {
        values.push(rusqlite::types::Value::Integer(*id));
    }
    tx.prepare(&query)?.execute(params_from_iter(values))?;
    Ok(())
}
