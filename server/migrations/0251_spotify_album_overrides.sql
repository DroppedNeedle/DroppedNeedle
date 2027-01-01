-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Per-user manual Spotify album matches: non-compilation albums an owner
-- matched by hand, reused across their playlists, imports and sync passes.
-- Rebuilds catalog_playlist_source_songs to allow album_pick = 'manual' and
-- adds partial indexes for sibling propagation by source album and filed-key
-- lookups, preserving every row, rowid, and existing index.

CREATE TEMP TABLE spotify_album_overrides_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO spotify_album_overrides_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE spotify_album_overrides_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO spotify_album_overrides_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 251;

CREATE TEMP TABLE spotify_album_overrides_orphans (child TEXT, child_rowid INTEGER, parent TEXT);
INSERT INTO spotify_album_overrides_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX spotify_album_overrides_orphans_key
    ON spotify_album_overrides_orphans (child, child_rowid, parent);

CREATE TABLE acquire_spotify_album_overrides (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    spotify_album_id TEXT NOT NULL CHECK (length(spotify_album_id) BETWEEN 1 AND 64),
    release_group_mbid TEXT NOT NULL CHECK (length(release_group_mbid) = 36),
    album_title TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, spotify_album_id)
) STRICT;

CREATE TABLE catalog_playlist_source_songs_new (
    playlist_id     TEXT    NOT NULL REFERENCES catalog_playlists(id) ON DELETE CASCADE,
    source_song_id  TEXT    NOT NULL CHECK (length(source_song_id) BETWEEN 1 AND 64),
    entry_id        TEXT    REFERENCES catalog_playlist_tracks(id) ON DELETE SET NULL,
    seen_at         INTEGER NOT NULL,
    album_source_id TEXT    CHECK (album_source_id IS NULL OR length(album_source_id) BETWEEN 1 AND 64),
    album_title     TEXT    NOT NULL DEFAULT '',
    album_artist    TEXT    NOT NULL DEFAULT '',
    album_kind      TEXT    CHECK (album_kind IN ('album', 'single', 'compilation')),
    album_tracks    INTEGER CHECK (album_tracks IS NULL OR album_tracks >= 1),
    album_pick      TEXT    CHECK (album_pick IN ('own_album', 'kept_spotify', 'manual')),
    followed_up_at  INTEGER,
    filed_kind      TEXT    CHECK (filed_kind IN ('album', 'track')),
    filed_key       TEXT    CHECK (filed_key IS NULL OR length(filed_key) = 36),
    look_again_at   INTEGER,
    looks           INTEGER NOT NULL DEFAULT 0 CHECK (looks >= 0),
    CHECK ((filed_kind IS NULL) = (filed_key IS NULL)),
    PRIMARY KEY (playlist_id, source_song_id)
) STRICT;

INSERT INTO catalog_playlist_source_songs_new (
    rowid,
    playlist_id,
    source_song_id,
    entry_id,
    seen_at,
    album_source_id,
    album_title,
    album_artist,
    album_kind,
    album_tracks,
    album_pick,
    followed_up_at,
    filed_kind,
    filed_key,
    look_again_at,
    looks
)
SELECT
    rowid,
    playlist_id,
    source_song_id,
    entry_id,
    seen_at,
    album_source_id,
    album_title,
    album_artist,
    album_kind,
    album_tracks,
    album_pick,
    followed_up_at,
    filed_kind,
    filed_key,
    look_again_at,
    looks
FROM catalog_playlist_source_songs;

DROP TABLE catalog_playlist_source_songs;
ALTER TABLE catalog_playlist_source_songs_new RENAME TO catalog_playlist_source_songs;

CREATE INDEX idx_catalog_playlist_source_songs_entry
    ON catalog_playlist_source_songs(entry_id) WHERE entry_id IS NOT NULL;

CREATE INDEX idx_catalog_playlist_source_songs_open
    ON catalog_playlist_source_songs(playlist_id, look_again_at)
    WHERE followed_up_at IS NULL AND entry_id IS NOT NULL;

CREATE INDEX idx_catalog_playlist_source_songs_album_source
    ON catalog_playlist_source_songs(album_source_id, playlist_id)
    WHERE album_source_id IS NOT NULL AND entry_id IS NOT NULL;

CREATE INDEX idx_catalog_playlist_source_songs_filed
    ON catalog_playlist_source_songs(filed_kind, filed_key, playlist_id)
    WHERE filed_kind IS NOT NULL;

CREATE TEMP TABLE spotify_album_overrides_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO spotify_album_overrides_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM spotify_album_overrides_orphans saved
        WHERE saved.child = now.child AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent)
);

DROP TABLE spotify_album_overrides_guard_keys;
DROP TABLE spotify_album_overrides_guard_version;
DROP TABLE spotify_album_overrides_orphans;
DROP TABLE spotify_album_overrides_guard_orphans;

PRAGMA user_version = 251;

COMMIT;

PRAGMA foreign_keys=ON;
