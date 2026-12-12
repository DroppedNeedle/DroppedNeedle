-- Where each person's notices go and which ones they want: a topic on the
-- admin's ntfy server, a Discord webhook (encrypted: its token is a
-- credential), and one switch per notice.

CREATE TABLE acquire_notification_targets (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    ntfy_topic TEXT,
    discord_webhook_encrypted TEXT,
    on_request_ready INTEGER NOT NULL DEFAULT 1 CHECK (on_request_ready IN (0, 1)),
    on_request_failed INTEGER NOT NULL DEFAULT 1 CHECK (on_request_failed IN (0, 1)),
    updated_at INTEGER NOT NULL
) STRICT;

PRAGMA user_version = 216;
