-- A saved queue is a private snapshot. Keeping its original track ids preserves
-- the cursor and shuffle order when a file later leaves the library.
CREATE TABLE catalog_saved_queues (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    track_count INTEGER NOT NULL CHECK (track_count BETWEEN 1 AND 10000),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    position TEXT NOT NULL CHECK (json_valid(position)),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    PRIMARY KEY (user_id, id)
) STRICT, WITHOUT ROWID;

-- A page reads the one or two stored chunks it intersects, regardless of queue size.
CREATE TABLE catalog_saved_queue_chunks (
    user_id TEXT NOT NULL,
    queue_id TEXT NOT NULL,
    chunk INTEGER NOT NULL CHECK (chunk BETWEEN 0 AND 99),
    entries TEXT NOT NULL CHECK (json_valid(entries)),
    PRIMARY KEY (user_id, queue_id, chunk),
    FOREIGN KEY (user_id, queue_id) REFERENCES catalog_saved_queues(user_id, id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- The counter survives removal of the final queue so a delayed save cannot restore it.
CREATE TABLE catalog_saved_queue_revisions (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 1)
) STRICT, WITHOUT ROWID;

PRAGMA user_version = 220;
