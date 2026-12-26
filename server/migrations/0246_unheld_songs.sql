-- Songs people took out of their libraries until nobody had them, each with
-- when the store prune first found it so (unix seconds). A song someone has
-- again, or that anything else keeps, leaves the table; one that stays past
-- the retention goes to the recycle bin.
CREATE TABLE acquire_unheld_songs (
    local_track_id TEXT PRIMARY KEY REFERENCES local_tracks(id) ON DELETE CASCADE,
    unheld_since INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

PRAGMA user_version = 246;
