-- Share links: a person's songs, opened by anyone with the link until it
-- expires or is deleted. The link is signed with the data key, so no token
-- is stored. A share's songs are fixed when it is made. Its id is never
-- reused, so a deleted share's link can never open a later share.
CREATE TABLE compat_shares (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    description TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    last_visited_at INTEGER,
    visit_count INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX idx_compat_shares_user_id ON compat_shares (user_id);

-- The songs of a share, in order. Like a bookmark, a row names a track by
-- id with no foreign key; a track that left the library is skipped.
CREATE TABLE compat_share_tracks (
    share_id INTEGER NOT NULL REFERENCES compat_shares(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    file_id TEXT NOT NULL,
    PRIMARY KEY (share_id, position)
) STRICT;

PRAGMA user_version = 194;
