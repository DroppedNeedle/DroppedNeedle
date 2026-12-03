-- Lists on rotation gain the Needle Drop idea: the person's most played
-- songs of the year. SQLite cannot change a CHECK in place, so the table is
-- made again with the new list of ideas and its rows copied across. No
-- other table refers to it.

CREATE TABLE catalog_rotation_lists_next (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    idea TEXT NOT NULL CHECK (idea IN ('added_recently', 'on_repeat',
        'forgotten_favourites', 'deep_cuts', 'five_stars', 'never_played',
        'followed_artists', 'lossless', 'a_year_ago', 'decade', 'long_ones',
        'needle_drop')),
    decade INTEGER CHECK (decade IS NULL OR (decade >= 0 AND decade % 10 = 0)),
    playlist_id TEXT REFERENCES catalog_playlists(id) ON DELETE SET NULL,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    match_count INTEGER NOT NULL DEFAULT 0 CHECK (match_count >= 0),
    last_live_at INTEGER,
    checked_at INTEGER,
    PRIMARY KEY (user_id, idea)
) STRICT;

INSERT INTO catalog_rotation_lists_next (rowid, user_id, idea, decade, playlist_id, pinned,
    match_count, last_live_at, checked_at)
SELECT rowid, user_id, idea, decade, playlist_id, pinned, match_count, last_live_at, checked_at
FROM catalog_rotation_lists;

DROP TABLE catalog_rotation_lists;
ALTER TABLE catalog_rotation_lists_next RENAME TO catalog_rotation_lists;

CREATE UNIQUE INDEX idx_catalog_rotation_lists_playlist
    ON catalog_rotation_lists(playlist_id);

PRAGMA user_version = 195;
