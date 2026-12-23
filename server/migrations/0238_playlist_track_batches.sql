-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Extend request batches to group track requests alongside album requests.
-- Existing rows default to request_kind = 'album' with item_key = lower(release_group_mbid),
-- preserving rowids so album approval cards keep their press order.

CREATE TEMP TABLE playlist_track_batches_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO playlist_track_batches_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE playlist_track_batches_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO playlist_track_batches_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 238;

CREATE TEMP TABLE playlist_track_batches_orphans (child TEXT, child_rowid INTEGER, parent TEXT);
INSERT INTO playlist_track_batches_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX playlist_track_batches_orphans_key
    ON playlist_track_batches_orphans (child, child_rowid, parent);

ALTER TABLE acquire_discovery_batches
    ADD COLUMN request_kind TEXT NOT NULL DEFAULT 'album'
    CHECK (request_kind IN ('album', 'track'));

CREATE TABLE acquire_discovery_batch_items_new (
    batch_id TEXT NOT NULL REFERENCES acquire_discovery_batches(id) ON DELETE CASCADE,
    item_key TEXT NOT NULL CHECK (length(item_key) > 0 AND item_key = lower(item_key)),
    release_group_mbid TEXT NOT NULL,
    recording_mbid TEXT,
    artist_mbid TEXT NOT NULL DEFAULT '',
    album_name TEXT NOT NULL DEFAULT '',
    artist_name TEXT NOT NULL DEFAULT '',
    track_title TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN
        ('requested', 'skipped_in_library', 'skipped_duplicate', 'not_requested')),
    added_at INTEGER NOT NULL,
    song_count INTEGER CHECK (song_count IS NULL OR song_count >= 1),
    request_generation INTEGER CHECK (request_generation IS NULL OR request_generation >= 0),
    PRIMARY KEY (batch_id, item_key)
) STRICT;

INSERT INTO acquire_discovery_batch_items_new (
    rowid,
    batch_id,
    item_key,
    release_group_mbid,
    recording_mbid,
    artist_mbid,
    album_name,
    artist_name,
    track_title,
    outcome,
    added_at,
    song_count,
    request_generation
)
SELECT
    rowid,
    batch_id,
    lower(release_group_mbid),
    release_group_mbid,
    NULL,
    artist_mbid,
    album_name,
    artist_name,
    NULL,
    outcome,
    added_at,
    song_count,
    request_generation
FROM acquire_discovery_batch_items;

DROP TABLE acquire_discovery_batch_items;
ALTER TABLE acquire_discovery_batch_items_new RENAME TO acquire_discovery_batch_items;

CREATE INDEX idx_acquire_discovery_batch_items_key
    ON acquire_discovery_batch_items(item_key);

CREATE TEMP TABLE playlist_track_batches_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO playlist_track_batches_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM playlist_track_batches_orphans saved
        WHERE saved.child = now.child AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent)
);

DROP TABLE playlist_track_batches_guard_keys;
DROP TABLE playlist_track_batches_guard_version;
DROP TABLE playlist_track_batches_orphans;
DROP TABLE playlist_track_batches_guard_orphans;

PRAGMA user_version = 238;

COMMIT;

PRAGMA foreign_keys=ON;
