-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Replace rating-only catalog_smart_playlists with canonical rule groups,
-- deterministic sort/order, and optional item limit, preserving 0219's
-- revision column and catalog_smart_playlist_creates foreign keys.
-- Also add two covering indexes for rating-tier and recent-play rule seeding.

CREATE TEMP TABLE smart_playlist_rules_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO smart_playlist_rules_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE smart_playlist_rules_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO smart_playlist_rules_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 220;

CREATE TEMP TABLE smart_playlist_rules_orphans (
    child TEXT,
    child_rowid INTEGER,
    parent TEXT
);
INSERT INTO smart_playlist_rules_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX smart_playlist_rules_orphans_key
    ON smart_playlist_rules_orphans (child, child_rowid, parent);

CREATE TABLE catalog_smart_playlists_new (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    rules_json TEXT NOT NULL CHECK (json_valid(rules_json)),
    sort TEXT NOT NULL DEFAULT 'title'
        CHECK (sort IN ('title', 'date_added', 'artist', 'album')),
    sort_order TEXT NOT NULL DEFAULT 'asc'
        CHECK (sort_order IN ('asc', 'desc')),
    item_limit INTEGER
        CHECK (item_limit IS NULL OR item_limit BETWEEN 1 AND 10000)
) STRICT;

INSERT INTO catalog_smart_playlists_new (
    rowid, id, user_id, name, revision, rules_json, sort, sort_order, item_limit
)
SELECT
    rowid,
    id,
    user_id,
    COALESCE(NULLIF(trim(name), ''), 'Smart playlist'),
    revision,
    json_object(
        'match', 'all',
        'rules', json_array(
            json_object('field', 'rating', 'op', 'at_least', 'value', min_rating)
        )
    ),
    'title',
    'asc',
    NULL
FROM catalog_smart_playlists;

DROP TABLE catalog_smart_playlists;
ALTER TABLE catalog_smart_playlists_new RENAME TO catalog_smart_playlists;

CREATE INDEX idx_catalog_smart_playlists_owner
    ON catalog_smart_playlists(user_id, name COLLATE NOCASE, id);

-- Covering rating-tier index for tracks, albums, and artists.
CREATE INDEX idx_catalog_user_ratings_user_kind_rating
    ON catalog_user_ratings(user_id, item_kind, rating, item_id);

-- Covering recent-play index for last_played in_last seeding.
CREATE INDEX idx_play_history_user_played_track
    ON library_play_history(user_id, played_at DESC, local_track_id)
    WHERE local_track_id IS NOT NULL;

CREATE TEMP TABLE smart_playlist_rules_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO smart_playlist_rules_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check
        GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM smart_playlist_rules_orphans saved
        WHERE saved.child = now.child
          AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent
    )
);

DROP TABLE smart_playlist_rules_guard_keys;
DROP TABLE smart_playlist_rules_guard_version;
DROP TABLE smart_playlist_rules_orphans;
DROP TABLE smart_playlist_rules_guard_orphans;

PRAGMA user_version = 220;

COMMIT;

PRAGMA foreign_keys=ON;
