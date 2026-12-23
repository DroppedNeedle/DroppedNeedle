-- Outbound notification targets (per-user ntfy/Discord and admin ntfy/Discord/webhook)
-- and their transactional coalescing outbox. Owned by [app] (server/src/notifications/).
CREATE TABLE app_notification_targets (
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
        (scope = 'user'  AND events_mask <= 31) OR
        (scope = 'admin' AND (events_mask & 31) = 0 AND events_mask <= 255)
    ))
) STRICT;

CREATE UNIQUE INDEX idx_app_notification_targets_user_kind
    ON app_notification_targets(user_id, kind) WHERE scope = 'user';
CREATE INDEX idx_app_notification_targets_user_enabled
    ON app_notification_targets(user_id, enabled) WHERE user_id IS NOT NULL;
CREATE INDEX idx_app_notification_targets_scope_enabled
    ON app_notification_targets(scope, enabled);

CREATE TABLE app_notification_outbox (
    id           INTEGER PRIMARY KEY,
    target_id    TEXT    NOT NULL REFERENCES app_notification_targets(id) ON DELETE CASCADE,
    event_kind   TEXT    NOT NULL CHECK (event_kind IN (
                     'request_ready', 'request_failed', 'request_decided',
                     'wanted_arrived', 'follow_release_queued',
                     'approval_waiting', 'import_held', 'album_upgraded'
                 )),
    dedupe_key   TEXT    NOT NULL,
    payload_json TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX idx_app_notification_outbox_dedupe
    ON app_notification_outbox(target_id, dedupe_key);
CREATE INDEX idx_app_notification_outbox_fifo
    ON app_notification_outbox(target_id, id);

PRAGMA user_version = 240;
