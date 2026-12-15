-- Smart playlist optimistic revision tracking and time-bounded create-retry receipts.
ALTER TABLE catalog_smart_playlists
    ADD COLUMN revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1);

CREATE TABLE catalog_smart_playlist_creates (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    idempotency_key TEXT NOT NULL CHECK (length(trim(idempotency_key)) BETWEEN 1 AND 128),
    request_hash TEXT NOT NULL,
    playlist_id TEXT REFERENCES catalog_smart_playlists(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, idempotency_key)
) STRICT;

CREATE INDEX idx_smart_playlist_creates_playlist
    ON catalog_smart_playlist_creates(playlist_id)
    WHERE playlist_id IS NOT NULL;

CREATE INDEX idx_smart_playlist_creates_deleted_expiry
    ON catalog_smart_playlist_creates(user_id, created_at)
    WHERE playlist_id IS NULL;

PRAGMA user_version = 219;
