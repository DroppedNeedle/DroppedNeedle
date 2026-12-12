-- Jams: a person's queue shared with the people they invite. The host's
-- device plays it; members add songs. A Jam and its rows go when it ends,
-- and with the host's account. One Jam per host.
CREATE TABLE media_jams (
    id TEXT PRIMARY KEY,
    host_user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    approval TEXT NOT NULL DEFAULT 'host_approves' CHECK (approval IN ('direct', 'host_approves')),
    playing_item_id INTEGER,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX idx_media_jams_host_user_id ON media_jams (host_user_id);

-- Who is in a Jam, or invited to it. Leaving or removal deletes the row.
CREATE TABLE media_jam_members (
    jam_id TEXT NOT NULL REFERENCES media_jams(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('invited', 'joined')),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (jam_id, user_id)
) STRICT;

CREATE INDEX idx_media_jam_members_user_id ON media_jam_members (user_id);

-- A Jam's songs in play order. Like a share's songs, a row names a library
-- track with no foreign key; a track that left the library is skipped.
CREATE TABLE media_jam_items (
    item_id INTEGER PRIMARY KEY AUTOINCREMENT,
    jam_id TEXT NOT NULL REFERENCES media_jams(id) ON DELETE CASCADE,
    track_id TEXT NOT NULL,
    position REAL NOT NULL,
    added_by TEXT REFERENCES auth_users(id) ON DELETE SET NULL,
    state TEXT NOT NULL CHECK (state IN ('suggested', 'queued')),
    added_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_media_jam_items_jam_id ON media_jam_items (jam_id, position);
CREATE INDEX idx_media_jam_items_added_by ON media_jam_items (added_by);

PRAGMA user_version = 215;
