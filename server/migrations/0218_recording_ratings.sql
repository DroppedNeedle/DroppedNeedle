CREATE TABLE catalog_recording_rating_modes (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE catalog_recording_ratings (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    recording_mbid TEXT NOT NULL,
    rating INTEGER NOT NULL CHECK (rating BETWEEN 0 AND 5),
    rated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, recording_mbid)
) STRICT, WITHOUT ROWID;

CREATE INDEX idx_catalog_recording_ratings_recording
    ON catalog_recording_ratings(recording_mbid);

PRAGMA user_version = 218;
