-- Libraries by the song: a person may have only some songs of an album, and
-- take single songs out of one they have whole.
--
-- `library_user_albums` keeps saying which albums a person's library shows.
-- What they do not see of such an album is one row per song in
-- `library_user_track_marks`; no row means they see it. So a person with no
-- marks reads exactly what they read before.

-- Albums a person has only in part. No row: the whole album, so songs that
-- reach it later are theirs too. A whole library ignores these rows and the
-- `absent` marks; both stay for a later switch to an own library.
CREATE TABLE library_user_partial_albums (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    local_album_id TEXT NOT NULL REFERENCES local_albums(id) ON DELETE CASCADE,
    -- When they last took the whole album out before they got part of it
    -- back (ms, 0 never): an album ask older than that brings nothing.
    removed_at INTEGER NOT NULL DEFAULT 0 CHECK (removed_at >= 0),
    -- The album whose songs are still moving here, when that made the row.
    moved_from TEXT,
    -- They also asked for the whole album, and wait for an admin.
    whole_asked INTEGER NOT NULL DEFAULT 0 CHECK (whole_asked IN (0, 1)),
    PRIMARY KEY (user_id, local_album_id)
) STRICT, WITHOUT ROWID;

-- The foreign key, and the people a new song is not for.
CREATE INDEX idx_library_user_partial_albums_album
    ON library_user_partial_albums(local_album_id, user_id, whole_asked);
-- Waiting whole-album asks on partly held albums (approvals read).
CREATE INDEX idx_library_user_partial_albums_whole_asked
    ON library_user_partial_albums(user_id, local_album_id)
    WHERE whole_asked = 1;

-- Songs a person does not see on an album their library shows:
-- `absent`   they never had it (their part of the album does not hold it);
-- `asked`    it waits for an admin, and reads as theirs while asks are open;
-- `removed`  they took it out.
CREATE TABLE library_user_track_marks (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    local_track_id TEXT NOT NULL REFERENCES local_tracks(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('absent', 'asked', 'removed')),
    changed_at INTEGER NOT NULL,
    -- Taking the whole album out wrote it, so asking for the album again
    -- brings the song back.
    by_album INTEGER NOT NULL DEFAULT 0 CHECK (by_album IN (0, 1)),
    -- The other copy of the song they kept when they took this one out.
    kept_copy TEXT,
    -- The row this one was continued into, which carries the mark now.
    moved_to TEXT,
    PRIMARY KEY (user_id, local_track_id)
) STRICT, WITHOUT ROWID;

-- The foreign key, and everyone's marks on one song.
CREATE INDEX idx_library_user_track_marks_track
    ON library_user_track_marks(local_track_id, user_id, state);
-- Whether a person takes out or lacks single songs at all, read by every
-- list: an album taken out covers its own songs.
CREATE INDEX idx_library_user_track_marks_single
    ON library_user_track_marks(user_id, state) WHERE by_album = 0;
-- Waiting single-song asks beside songs already theirs (approvals read).
CREATE INDEX idx_library_user_track_marks_asked
    ON library_user_track_marks(user_id, local_track_id, changed_at)
    WHERE state = 'asked' AND by_album = 0;
CREATE INDEX idx_library_user_track_marks_kept
    ON library_user_track_marks(kept_copy) WHERE kept_copy IS NOT NULL;

-- Songs that changed album since the libraries last followed, each with the
-- album it left. `holdings` empties it in the transaction that moved them.
CREATE TABLE library_track_moves (
    local_track_id TEXT PRIMARY KEY REFERENCES local_tracks(id) ON DELETE CASCADE,
    from_album_id TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- Albums taken out before now cover the songs they held then.
INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at, by_album)
SELECT m.user_id, t.id, 'removed', m.changed_at, 1
FROM library_user_albums m JOIN local_tracks t ON t.local_album_id = m.local_album_id
WHERE m.state = 'removed' AND t.imported_at <= m.changed_at;

-- A song new on an album is not yet in the library of someone who has only
-- part of it. Costs one index probe where nobody does.
CREATE TRIGGER trg_library_track_arrives
AFTER INSERT ON local_tracks
WHEN EXISTS (SELECT 1 FROM library_user_partial_albums p
             WHERE p.local_album_id = NEW.local_album_id)
BEGIN
    INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at)
    SELECT p.user_id, NEW.id, CASE p.whole_asked WHEN 1 THEN 'asked' ELSE 'absent' END, 0
    FROM library_user_partial_albums p WHERE p.local_album_id = NEW.local_album_id
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER trg_library_track_moves
AFTER UPDATE OF local_album_id ON local_tracks
WHEN OLD.local_album_id IS NOT NEW.local_album_id AND OLD.local_album_id IS NOT NULL
BEGIN
    INSERT INTO library_track_moves (local_track_id, from_album_id)
    VALUES (NEW.id, OLD.local_album_id) ON CONFLICT DO NOTHING;
END;

-- The change revision of a person's library (0231) moves with their marks.
CREATE TRIGGER trg_library_user_track_marks_insert
AFTER INSERT ON library_user_track_marks
BEGIN
    INSERT INTO library_user_stats (user_id, revision) VALUES (NEW.user_id, 1)
    ON CONFLICT (user_id) DO UPDATE SET revision = library_user_stats.revision + 1;
END;

CREATE TRIGGER trg_library_user_track_marks_update
AFTER UPDATE OF state, by_album ON library_user_track_marks
WHEN OLD.state IS NOT NEW.state OR OLD.by_album IS NOT NEW.by_album
BEGIN
    UPDATE library_user_stats SET revision = revision + 1 WHERE user_id = NEW.user_id;
END;

CREATE TRIGGER trg_library_user_track_marks_delete
AFTER DELETE ON library_user_track_marks
BEGIN
    UPDATE library_user_stats SET revision = revision + 1 WHERE user_id = OLD.user_id;
END;

-- What a person's wait (`acquire_album_waits`) knows beyond when they last
-- asked: `pressed_at` is their last Request, which a Retry does not move, so
-- songs they took out one by one since stay out; `carried_from` the album
-- they held in part that is being replaced. The row follows its wait's key
-- and goes with it.
CREATE TABLE acquire_wait_origins (
    request_key TEXT NOT NULL,
    user_id TEXT NOT NULL,
    pressed_at INTEGER,
    carried_from TEXT,
    PRIMARY KEY (request_key, user_id),
    FOREIGN KEY (request_key, user_id) REFERENCES acquire_album_waits(request_key, user_id)
        ON UPDATE CASCADE ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

PRAGMA user_version = 249;
