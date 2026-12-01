-- Per-user, per-service scrobble delivery health for Last.fm and ListenBrainz.
-- Written by media's scrobble worker; read by GET /api/v3/me/scrobble-status.
CREATE TABLE media_scrobble_status (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    service TEXT NOT NULL CHECK (service IN ('lastfm', 'listenbrainz')),
    last_scrobbled_at INTEGER,
    last_error_code TEXT,
    last_error_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, service)
) STRICT;

PRAGMA user_version = 191;
