-- Each person's library: the albums they added, asked for or removed, out
-- of the one set of albums the server holds. Every account keeps the whole
-- library with no rows, so nothing changes for anyone.
--
-- The account's library setting: the whole library, or only its own
-- albums; and whether its adds wait for an admin.
ALTER TABLE auth_users ADD COLUMN library_mode TEXT NOT NULL DEFAULT 'whole'
    CHECK (library_mode IN ('whole', 'own'));
ALTER TABLE auth_users ADD COLUMN adds_need_approval INTEGER NOT NULL DEFAULT 0
    CHECK (adds_need_approval IN (0, 1));

-- Who waits for what they asked for: one row per person and request key,
-- however they asked. Whatever lands that key lands it for them. The key is
-- the request's: an album's id, `track:<recording>` for a song, or
-- `task:<download id>` for a search pick that names no album. `approved` is
-- set when the ask needs no admin: their role or a grant covered it, or an
-- admin said yes. `asked_at` is when they last asked (ms).
CREATE TABLE acquire_album_waits (
    request_key TEXT NOT NULL CHECK (request_key <> ''),
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    approved INTEGER NOT NULL CHECK (approved IN (0, 1)),
    asked_at INTEGER NOT NULL,
    PRIMARY KEY (request_key, user_id)
) STRICT, WITHOUT ROWID;

-- The foreign key.
CREATE INDEX idx_acquire_album_waits_user ON acquire_album_waits(user_id);

-- Everyone on a request still to be met, and the owner of each album still
-- watched for, waits as of their own ask.
INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at)
SELECT r.musicbrainz_id_lower, r.user_id, 0, r.requested_at
FROM request_history h
JOIN request_history_requesters r ON r.musicbrainz_id_lower = h.musicbrainz_id_lower
WHERE h.status IN ('pending', 'queued', 'downloading', 'awaiting_approval', 'failed',
                   'incomplete', 'cancelling');
INSERT INTO acquire_album_waits (request_key, user_id, approved, asked_at)
SELECT release_group_mbid_lower, user_id, 0, created_at
FROM wanted_watches WHERE state = 'watching'
ON CONFLICT DO NOTHING;

-- One row per person and album they changed: `added` (theirs), `asked`
-- (waiting for an admin) or `removed` (taken out of a whole library).
CREATE TABLE library_user_albums (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    local_album_id TEXT NOT NULL REFERENCES local_albums(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('added', 'asked', 'removed')),
    changed_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, local_album_id)
) STRICT, WITHOUT ROWID;

-- The foreign key, songs moving, and the people holding one album.
CREATE INDEX idx_library_user_albums_album
    ON library_user_albums(local_album_id, state, user_id);
-- A person's latest change, and the albums they added most recently.
CREATE INDEX idx_library_user_albums_changed
    ON library_user_albums(user_id, changed_at);
-- The asks waiting for an admin.
CREATE INDEX idx_library_user_albums_asked
    ON library_user_albums(user_id, changed_at) WHERE state = 'asked';

-- A song moving to another album row gives that album to everyone who
-- added the album it left. Only `added` travels: an ask stays on its album,
-- and a removal never hides another album.
CREATE TRIGGER trg_library_user_albums_follow_tracks
AFTER UPDATE OF local_album_id ON local_tracks
WHEN OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
    SELECT m.user_id, NEW.local_album_id, 'added', m.changed_at
    FROM library_user_albums m
    WHERE m.local_album_id = OLD.local_album_id AND m.state = 'added'
    ON CONFLICT DO NOTHING;
END;

PRAGMA user_version = 229;
