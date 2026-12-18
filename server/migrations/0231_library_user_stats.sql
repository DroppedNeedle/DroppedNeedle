-- Per-person counts and monotonic change revision over `library_user_albums`,
-- kept in step by triggers so reading a person's library head is a single
-- primary-key lookup instead of scanning all of their holdings.
--
-- Upkeep notes:
-- - `trg_library_user_stats_update` watches only `state` and `changed_at`;
--   a change of `user_id` is not counted because no writer ever moves a row
--   to another person.
-- - Zero-count rows stay in `library_user_stats` until account deletion
--   cascades them away, avoiding a second `DELETE` statement and an
--   `auth_users` probe on every holding delete. Because `library_user_stats`
--   is created after `library_user_albums`, SQLite runs its `ON DELETE CASCADE`
--   first during an account delete, so the delete trigger's `UPDATE` matches
--   zero rows cleanly.
-- - `revision` advances on every non-no-op insert, update, or delete, avoiding
--   `MAX(changed_at)` index probes on deletes and shrinking updates.
-- - Any future table rebuild of `library_user_albums` must recreate these
--   three triggers and re-backfill `library_user_stats`.
-- - `idx_library_user_albums_removed` covers a whole-library person's removed
--   albums without scanning their `added` history.
CREATE INDEX idx_library_user_albums_removed
    ON library_user_albums(user_id, local_album_id)
    WHERE state = 'removed';

CREATE TABLE library_user_stats (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    added_rows INTEGER NOT NULL DEFAULT 0 CHECK (added_rows >= 0),
    asked_rows INTEGER NOT NULL DEFAULT 0 CHECK (asked_rows >= 0),
    removed_rows INTEGER NOT NULL DEFAULT 0 CHECK (removed_rows >= 0),
    revision INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;

-- Set-based backfill from existing holdings; people with no rows keep no
-- stats row until their first holding lands.
INSERT INTO library_user_stats (user_id, added_rows, asked_rows, removed_rows, revision)
SELECT user_id,
       COALESCE(SUM(state = 'added'), 0),
       COALESCE(SUM(state = 'asked'), 0),
       COALESCE(SUM(state = 'removed'), 0),
       1
FROM library_user_albums
GROUP BY user_id;

CREATE TRIGGER trg_library_user_stats_insert
AFTER INSERT ON library_user_albums
BEGIN
    INSERT INTO library_user_stats (user_id, added_rows, asked_rows, removed_rows, revision)
    VALUES (
        NEW.user_id,
        NEW.state = 'added',
        NEW.state = 'asked',
        NEW.state = 'removed',
        1
    )
    ON CONFLICT (user_id) DO UPDATE SET
        added_rows = library_user_stats.added_rows + excluded.added_rows,
        asked_rows = library_user_stats.asked_rows + excluded.asked_rows,
        removed_rows = library_user_stats.removed_rows + excluded.removed_rows,
        revision = library_user_stats.revision + 1;
END;

CREATE TRIGGER trg_library_user_stats_update
AFTER UPDATE OF state, changed_at ON library_user_albums
WHEN OLD.state IS NOT NEW.state OR OLD.changed_at IS NOT NEW.changed_at
BEGIN
    UPDATE library_user_stats
    SET added_rows = added_rows + (NEW.state = 'added') - (OLD.state = 'added'),
        asked_rows = asked_rows + (NEW.state = 'asked') - (OLD.state = 'asked'),
        removed_rows = removed_rows + (NEW.state = 'removed') - (OLD.state = 'removed'),
        revision = revision + 1
    WHERE user_id = NEW.user_id;
END;

CREATE TRIGGER trg_library_user_stats_delete
AFTER DELETE ON library_user_albums
BEGIN
    UPDATE library_user_stats
    SET added_rows = added_rows - (OLD.state = 'added'),
        asked_rows = asked_rows - (OLD.state = 'asked'),
        removed_rows = removed_rows - (OLD.state = 'removed'),
        revision = revision + 1
    WHERE user_id = OLD.user_id;
END;

PRAGMA user_version = 231;
