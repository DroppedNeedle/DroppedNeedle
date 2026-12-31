-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- "A followed artist released something" (`follow_release_out`, user bit 8):
-- each release a person's artists put out is announced once, on its day.
-- The feed keeps when each release was announced; user targets may hold
-- bit 8 and the outbox takes the new kind. Rebuilds both notification
-- tables in place, keeping every column, row and index.

CREATE TEMP TABLE follow_release_out_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO follow_release_out_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE follow_release_out_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO follow_release_out_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 251;

CREATE TEMP TABLE follow_release_out_orphans (child TEXT, child_rowid INTEGER, parent TEXT);
INSERT INTO follow_release_out_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX follow_release_out_orphans_key ON follow_release_out_orphans (child, child_rowid, parent);

ALTER TABLE acquire_new_release_feed ADD COLUMN announced_at INTEGER;

CREATE INDEX idx_acquire_new_release_feed_unannounced
    ON acquire_new_release_feed(first_release_date) WHERE announced_at IS NULL;

CREATE TABLE app_notification_targets_new (
    id                   TEXT    PRIMARY KEY,
    scope                TEXT    NOT NULL CHECK (scope IN ('user', 'admin')),
    user_id              TEXT    REFERENCES auth_users(id) ON DELETE CASCADE,
    name                 TEXT    NOT NULL DEFAULT '',
    kind                 TEXT    NOT NULL CHECK (kind IN ('ntfy', 'discord', 'webhook')),
    ntfy_topic           TEXT    NOT NULL DEFAULT '',
    url_sealed           TEXT    NOT NULL DEFAULT '',
    url_display          TEXT    NOT NULL DEFAULT '',
    secret_sealed        TEXT    NOT NULL DEFAULT '',
    allow_lan            INTEGER NOT NULL DEFAULT 0 CHECK (allow_lan IN (0, 1)),
    events_mask          INTEGER NOT NULL DEFAULT 0,
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    last_sent_at         INTEGER,
    last_error_code      TEXT    CHECK (last_error_code IS NULL OR last_error_code IN (
                             'auth_refused', 'endpoint_gone', 'address_wrong',
                             'blocked_address', 'page_answer', 'payload_refused',
                             'rate_limited', 'unreachable', 'secret_unreadable',
                             'server_changed', 'auto_disabled'
                         )),
    last_error_at        INTEGER,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    CHECK ((scope = 'admin') = (user_id IS NULL)),
    CHECK (scope = 'admin' OR kind != 'webhook'),
    CHECK (scope = 'admin' OR allow_lan = 0),
    CHECK (kind = 'webhook' OR (allow_lan = 0 AND secret_sealed = '')),
    CHECK (kind != 'ntfy' OR (
        length(ntfy_topic) BETWEEN 1 AND 64
        AND ntfy_topic NOT GLOB '*[^A-Za-z0-9_-]*'
        AND url_sealed = ''
    )),
    CHECK (kind = 'ntfy' OR (ntfy_topic = '' AND length(url_sealed) > 0)),
    CHECK ((last_error_code IS NULL) = (last_error_at IS NULL)),
    CHECK (events_mask >= 0 AND (
        (scope = 'user'  AND (events_mask & ~287) = 0) OR
        (scope = 'admin' AND (events_mask & 287) = 0 AND events_mask <= 255)
    ))
) STRICT;

INSERT INTO app_notification_targets_new (rowid, id, scope, user_id, name, kind, ntfy_topic, url_sealed, url_display, secret_sealed, allow_lan, events_mask, enabled, last_sent_at, last_error_code, last_error_at, consecutive_failures, created_at, updated_at)
SELECT rowid, id, scope, user_id, name, kind, ntfy_topic, url_sealed, url_display, secret_sealed, allow_lan, events_mask, enabled, last_sent_at, last_error_code, last_error_at, consecutive_failures, created_at, updated_at
FROM app_notification_targets;

DROP TABLE app_notification_targets;
ALTER TABLE app_notification_targets_new RENAME TO app_notification_targets;

CREATE UNIQUE INDEX idx_app_notification_targets_user_kind
    ON app_notification_targets(user_id, kind) WHERE scope = 'user';
CREATE INDEX idx_app_notification_targets_user_enabled
    ON app_notification_targets(user_id, enabled) WHERE user_id IS NOT NULL;
CREATE INDEX idx_app_notification_targets_scope_enabled
    ON app_notification_targets(scope, enabled);

CREATE TABLE app_notification_outbox_new (
    id           INTEGER PRIMARY KEY,
    target_id    TEXT    NOT NULL REFERENCES app_notification_targets(id) ON DELETE CASCADE,
    event_kind   TEXT    NOT NULL CHECK (event_kind IN (
                     'request_ready', 'request_failed', 'request_decided',
                     'wanted_arrived', 'follow_release_queued', 'follow_release_out',
                     'approval_waiting', 'import_held', 'album_upgraded'
                 )),
    dedupe_key   TEXT    NOT NULL,
    payload_json TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT;

INSERT INTO app_notification_outbox_new (id, target_id, event_kind, dedupe_key, payload_json, created_at)
SELECT id, target_id, event_kind, dedupe_key, payload_json, created_at
FROM app_notification_outbox;

DROP TABLE app_notification_outbox;
ALTER TABLE app_notification_outbox_new RENAME TO app_notification_outbox;

CREATE UNIQUE INDEX idx_app_notification_outbox_dedupe
    ON app_notification_outbox(target_id, dedupe_key);
CREATE INDEX idx_app_notification_outbox_fifo
    ON app_notification_outbox(target_id, id);

CREATE TEMP TABLE follow_release_out_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO follow_release_out_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM follow_release_out_orphans saved
        WHERE saved.child = now.child AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent)
);

DROP TABLE follow_release_out_guard_keys;
DROP TABLE follow_release_out_guard_version;
DROP TABLE follow_release_out_orphans;
DROP TABLE follow_release_out_guard_orphans;

PRAGMA user_version = 251;

COMMIT;

PRAGMA foreign_keys=ON;
