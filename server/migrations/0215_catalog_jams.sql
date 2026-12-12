-- Jams: a queue one person shares with the people they invite. The host's
-- page plays it; the others look and ask for songs. A Jam's rows go when it
-- ends, and with its host's account.
CREATE TABLE catalog_jams (
    id TEXT PRIMARY KEY,
    host_user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    songs_wait INTEGER NOT NULL DEFAULT 1 CHECK (songs_wait IN (0, 1)),
    -- The line, exactly as it is sent: player, song_id, position_ms, at_ms, is_playing.
    playing_json TEXT NOT NULL CHECK (json_valid(playing_json)),
    revision INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX idx_catalog_jams_host_user_id ON catalog_jams (host_user_id);

-- Everyone in a Jam or asked to it, the host too. No account means a guest. Leaving deletes the row.
CREATE TABLE catalog_jam_people (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    jam_id TEXT NOT NULL REFERENCES catalog_jams(id) ON DELETE CASCADE,
    user_id TEXT REFERENCES auth_users(id) ON DELETE CASCADE,
    -- 'waiting' is a guest with a right code after too many wrong ones. It is here from the start because
    -- SQLite cannot change a CHECK without rebuilding the table.
    state TEXT NOT NULL CHECK (state IN ('invited', 'waiting', 'joined'))
) STRICT;
CREATE UNIQUE INDEX idx_catalog_jam_people_jam_id ON catalog_jam_people (jam_id, user_id);
CREATE INDEX idx_catalog_jam_people_user_id ON catalog_jam_people (user_id);
CREATE UNIQUE INDEX idx_catalog_jam_people_one_jam ON catalog_jam_people (user_id) WHERE state = 'joined';

CREATE TABLE catalog_jam_songs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,       -- never used twice: pages hold these
    jam_id TEXT NOT NULL REFERENCES catalog_jams(id) ON DELETE CASCADE,
    track_id TEXT NOT NULL,
    added_by INTEGER REFERENCES catalog_jam_people(id) ON DELETE SET NULL,
    place INTEGER,                              -- NULL while it waits for the host
    played INTEGER NOT NULL DEFAULT 0 CHECK (played IN (0, 1))  -- set by the word that names it
) STRICT;
CREATE INDEX idx_catalog_jam_songs_jam_id ON catalog_jam_songs (jam_id, place);
CREATE INDEX idx_catalog_jam_songs_added_by ON catalog_jam_songs (added_by);

PRAGMA user_version = 215;
