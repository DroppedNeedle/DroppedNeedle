//! SQLite statements for `app_notification_targets` and `app_notification_outbox`.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::sql;

use super::{DeliveryErrorCode, NotificationEventKind, NotificationKind, NotificationScope};

sql! {
    /// Distinct enabled event masks across all enabled targets (for the `AtomicU32` gate).
    pub(crate) ENABLED_MASKS = "SELECT events_mask FROM app_notification_targets WHERE enabled = 1";

    /// Enabled targets for one user subscribed to event bit `?2`.
    pub(crate) USER_ENABLED_FOR_BIT = "SELECT id, last_sent_at FROM app_notification_targets \
         WHERE scope = 'user' AND user_id = ?1 AND enabled = 1 AND (events_mask & ?2) != 0";
    pub(crate) row TargetDispatch for [USER_ENABLED_FOR_BIT, ADMIN_ENABLED_FOR_BIT] {
        id: String,
        last_sent_at: Option<Millis>,
    }

    /// Enabled admin targets subscribed to event bit `?1`.
    pub(crate) ADMIN_ENABLED_FOR_BIT = "SELECT id, last_sent_at FROM app_notification_targets \
         WHERE scope = 'admin' AND enabled = 1 AND (events_mask & ?1) != 0";

    /// Queue one outbox item, deduplicating on `(target_id, dedupe_key)`.
    pub(crate) INSERT_OUTBOX = "INSERT OR IGNORE INTO app_notification_outbox \
         (target_id, event_kind, dedupe_key, payload_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)";

    /// Enforce the per-target 200-row cap after a new outbox insert (uses `idx_app_notification_outbox_fifo`).
    pub(crate) PRUNE_OUTBOX_CAP = "DELETE FROM app_notification_outbox \
         WHERE target_id = ?1 AND id <= ( \
             SELECT id FROM app_notification_outbox \
             WHERE target_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET 200 \
         )";

    /// Drop stale outbox rows older than `?2` ms for target `?1`.
    pub(crate) PRUNE_OUTBOX_EXPIRED = "DELETE FROM app_notification_outbox \
         WHERE target_id = ?1 AND created_at < ?2";

    /// Load up to 50 oldest outbox rows for target `?1`.
    pub(crate) LOAD_OUTBOX_BATCH = "SELECT id, event_kind, payload_json, created_at \
         FROM app_notification_outbox WHERE target_id = ?1 ORDER BY id ASC LIMIT 50";
    pub(crate) row OutboxRow for [LOAD_OUTBOX_BATCH] {
        id: i64,
        event_kind: NotificationEventKind,
        payload_json: String,
        created_at: Millis,
    }

    /// Count remaining queued rows for target `?1`.
    pub(crate) COUNT_OUTBOX = "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = ?1";

    /// Delete every queued outbox row for target `?1`.
    pub(crate) DELETE_TARGET_OUTBOX = "DELETE FROM app_notification_outbox WHERE target_id = ?1";

    /// Delete specific delivered/refused outbox rows by exact id list for target `?1`.
    family DELETE_OUTBOX_IDS = delete_outbox_ids;

    /// Columns read for one full target row.
    fragment TARGET_COLS = "id, scope, user_id, name, kind, ntfy_topic, url_sealed, \
         url_display, secret_sealed, allow_lan, events_mask, enabled, last_sent_at, \
         last_error_code, last_error_at, consecutive_failures, created_at, updated_at";

    /// Load one target by primary key.
    pub(crate) GET_TARGET = "SELECT " + TARGET_COLS + " FROM app_notification_targets WHERE id = ?1";
    pub(crate) row TargetRow for [GET_TARGET, LIST_USER_TARGETS, LIST_ADMIN_TARGETS, GET_USER_TARGET_KIND] {
        id: String,
        scope: NotificationScope,
        user_id: Option<String>,
        name: String,
        kind: NotificationKind,
        ntfy_topic: String,
        url_sealed: String,
        url_display: String,
        secret_sealed: String,
        allow_lan: bool,
        events_mask: i64,
        enabled: bool,
        last_sent_at: Option<Millis>,
        last_error_code: Option<DeliveryErrorCode>,
        last_error_at: Option<Millis>,
        consecutive_failures: i64,
        created_at: Millis,
        updated_at: Millis,
    }

    /// List one user's personal targets (at most 2: ntfy + discord).
    pub(crate) LIST_USER_TARGETS = "SELECT " + TARGET_COLS + " FROM app_notification_targets \
         WHERE scope = 'user' AND user_id = ?1 ORDER BY kind ASC";

    /// Load one user's target for one channel kind (`ntfy` or `discord`).
    pub(crate) GET_USER_TARGET_KIND = "SELECT " + TARGET_COLS + " FROM app_notification_targets \
         WHERE scope = 'user' AND user_id = ?1 AND kind = ?2";

    /// List all admin targets in creation order.
    pub(crate) LIST_ADMIN_TARGETS = "SELECT " + TARGET_COLS + " FROM app_notification_targets \
         WHERE scope = 'admin' ORDER BY created_at ASC, id ASC";

    /// Count admin targets (for the 10-target cap).
    pub(crate) COUNT_ADMIN_TARGETS = "SELECT COUNT(*) FROM app_notification_targets WHERE scope = 'admin'";

    /// Insert a new target row.
    pub(crate) INSERT_TARGET = "INSERT INTO app_notification_targets \
         (id, scope, user_id, name, kind, ntfy_topic, url_sealed, url_display, \
          secret_sealed, allow_lan, events_mask, enabled, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)";

    /// Update a user target's destination and reset its delivery health.
    pub(crate) UPDATE_USER_TARGET = "UPDATE app_notification_targets \
         SET ntfy_topic = ?2, url_sealed = ?3, url_display = ?4, enabled = 1, \
             last_error_code = NULL, last_error_at = NULL, consecutive_failures = 0, \
             updated_at = ?5 \
         WHERE id = ?1";

    /// Update all of one user's targets to share the same `events_mask`.
    pub(crate) UPDATE_USER_EVENTS = "UPDATE app_notification_targets \
         SET events_mask = ?2, updated_at = ?3 \
         WHERE scope = 'user' AND user_id = ?1";

    /// Re-enable a paused user target and clear its error state.
    pub(crate) REENABLE_USER_TARGET = "UPDATE app_notification_targets \
         SET enabled = 1, last_error_code = NULL, last_error_at = NULL, \
             consecutive_failures = 0, updated_at = ?3 \
         WHERE scope = 'user' AND user_id = ?1 AND kind = ?2";

    /// Update an admin target's fields (resets error state when destination/enabled changes).
    pub(crate) UPDATE_ADMIN_TARGET = "UPDATE app_notification_targets \
         SET name = ?2, kind = ?3, ntfy_topic = ?4, url_sealed = ?5, url_display = ?6, \
             secret_sealed = ?7, allow_lan = ?8, events_mask = ?9, enabled = ?10, \
             last_error_code = NULL, last_error_at = NULL, consecutive_failures = 0, \
             updated_at = ?11 \
         WHERE id = ?1 AND scope = 'admin'";

    /// Delete one target by id (cascades its outbox).
    pub(crate) DELETE_TARGET = "DELETE FROM app_notification_targets WHERE id = ?1";

    /// Delete one admin target by id (cascades its outbox).
    pub(crate) DELETE_ADMIN_TARGET = "DELETE FROM app_notification_targets \
         WHERE id = ?1 AND scope = 'admin'";

    /// Stamp a successful delivery on target `?1`.
    pub(crate) MARK_DELIVERED = "UPDATE app_notification_targets \
         SET last_sent_at = ?2, last_error_code = NULL, last_error_at = NULL, \
             consecutive_failures = 0, updated_at = ?2 \
         WHERE id = ?1";

    /// Stamp a delivery failure on target `?1`, optionally disabling it (`?4 = 0`).
    pub(crate) MARK_FAILED = "UPDATE app_notification_targets \
         SET last_error_code = ?2, last_error_at = ?3, \
             consecutive_failures = consecutive_failures + 1, \
             enabled = CASE WHEN ?4 = 0 THEN 0 ELSE enabled END, \
             updated_at = ?3 \
         WHERE id = ?1";

    /// All ntfy target ids (for cancelling queued `notify.deliver` jobs on `ntfy_server` change).
    pub(crate) NTFY_TARGET_IDS = "SELECT id FROM app_notification_targets WHERE kind = 'ntfy'";

    /// Pause every enabled user ntfy target when `ntfy_server` changes hosts.
    pub(crate) PAUSE_USER_NTFY_TARGETS = "UPDATE app_notification_targets \
         SET enabled = 0, last_error_code = 'server_changed', last_error_at = ?1, updated_at = ?1 \
         WHERE scope = 'user' AND kind = 'ntfy' AND enabled = 1";

    /// Delete all pending outbox rows for ntfy targets (before committing an `ntfy_server` change).
    pub(crate) DELETE_NTFY_OUTBOX = "DELETE FROM app_notification_outbox \
         WHERE target_id IN (SELECT id FROM app_notification_targets WHERE kind = 'ntfy')";

    /// Post-save sweep: delete any ntfy outbox rows written at or before `saved_at_ms`.
    pub(crate) DELETE_NTFY_OUTBOX_AT_OR_BEFORE = "DELETE FROM app_notification_outbox \
         WHERE created_at <= ?1 \
           AND target_id IN (SELECT id FROM app_notification_targets WHERE kind = 'ntfy')";
}

/// Delete specific outbox rows by exact id list for one target.
pub(crate) fn delete_outbox_ids(n: ListLen) -> String {
    let marks = vec!["?"; n.get()].join(", ");
    format!("DELETE FROM app_notification_outbox WHERE target_id = ? AND id IN ({marks})")
}
