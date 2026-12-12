ALTER TABLE catalog_smart_playlists ADD COLUMN create_hash BLOB CHECK (length(create_hash) = 32);
CREATE TABLE catalog_smart_playlist_creates (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    idempotency_key TEXT NOT NULL,
    playlist_id TEXT REFERENCES catalog_smart_playlists(id) ON DELETE SET NULL,
    PRIMARY KEY (user_id, idempotency_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_smart_playlist_creates_playlist ON catalog_smart_playlist_creates(playlist_id)
    WHERE playlist_id IS NOT NULL;

PRAGMA user_version = 216;
