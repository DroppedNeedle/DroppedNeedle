-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Widen acquire_discovery_batches.source to include 'import' so bulk import
-- requests (such as Spotify saved albums) file as one grouped approval card
-- and one admin notification for plain users. Rebuilds the table in place,
-- preserving all columns, rowids, child references, and indexes.

CREATE TEMP TABLE import_request_batches_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO import_request_batches_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE import_request_batches_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO import_request_batches_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 243;

CREATE TEMP TABLE import_request_batches_orphans (child TEXT, child_rowid INTEGER, parent TEXT);
INSERT INTO import_request_batches_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX import_request_batches_orphans_key
    ON import_request_batches_orphans (child, child_rowid, parent);

CREATE TABLE acquire_discovery_batches_new (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    source_section TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    made_from TEXT
        CHECK (made_from IN ('deck', 'top_picks', 'discover_shelf', 'home_shelf',
            'playlist_suggestions', 'album_page', 'artist_page', 'weekly_mix', 'search',
            'new_releases', 'weekly_set', 'dig_further', 'later', 'thread_page', 'radio',
            'mix', 'listen_first', 'passed_on')),
    source TEXT NOT NULL DEFAULT 'discover'
        CHECK (source IN ('discover', 'playlist', 'import')),
    request_kind TEXT NOT NULL DEFAULT 'album'
        CHECK (request_kind IN ('album', 'track'))
) STRICT;

INSERT INTO acquire_discovery_batches_new (
    rowid,
    id,
    user_id,
    name,
    source_section,
    created_at,
    made_from,
    source,
    request_kind
)
SELECT
    rowid,
    id,
    user_id,
    name,
    source_section,
    created_at,
    made_from,
    source,
    request_kind
FROM acquire_discovery_batches;

DROP TABLE acquire_discovery_batches;
ALTER TABLE acquire_discovery_batches_new RENAME TO acquire_discovery_batches;

CREATE INDEX idx_acquire_discovery_batches_user
    ON acquire_discovery_batches(user_id, created_at DESC);

CREATE TEMP TABLE import_request_batches_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO import_request_batches_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM import_request_batches_orphans saved
        WHERE saved.child = now.child AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent)
);

DROP TABLE import_request_batches_guard_keys;
DROP TABLE import_request_batches_guard_version;
DROP TABLE import_request_batches_orphans;
DROP TABLE import_request_batches_guard_orphans;

PRAGMA user_version = 243;

COMMIT;

PRAGMA foreign_keys=ON;
