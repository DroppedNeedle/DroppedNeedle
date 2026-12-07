-- Keep one total per local item so ordering by plays never rereads the log.
-- Album rows count only direct plays. Track plays follow current membership.
CREATE TABLE media_server_play_counts (
    item_kind TEXT NOT NULL CHECK (item_kind IN ('artists', 'albums', 'tracks')),
    item_id TEXT NOT NULL,
    plays INTEGER NOT NULL CHECK (plays > 0),
    PRIMARY KEY (item_kind, item_id)
) STRICT, WITHOUT ROWID;

INSERT INTO media_server_play_counts
SELECT 'artists', local_artist_id, COUNT(*) FROM library_play_history
WHERE local_artist_id IS NOT NULL GROUP BY local_artist_id
UNION ALL
SELECT 'albums', local_album_id, COUNT(*) FROM library_play_history
WHERE local_album_id IS NOT NULL AND local_track_id IS NULL GROUP BY local_album_id
UNION ALL
SELECT 'tracks', local_track_id, COUNT(*) FROM library_play_history
WHERE local_track_id IS NOT NULL GROUP BY local_track_id;

-- The same delta handles recording, retargeting, detaching and deleting plays.
CREATE VIEW media_server_play_count_delta AS
SELECT item_kind, item_id, 0 AS change FROM media_server_play_counts WHERE 0;

CREATE TRIGGER trg_media_server_play_count_delta
INSTEAD OF INSERT ON media_server_play_count_delta
WHEN NEW.item_id IS NOT NULL
BEGIN
    DELETE FROM media_server_play_counts
    WHERE item_kind = NEW.item_kind AND item_id = NEW.item_id AND NEW.change = -1 AND plays = 1;
    UPDATE media_server_play_counts SET plays = plays - 1
    WHERE item_kind = NEW.item_kind AND item_id = NEW.item_id AND NEW.change = -1;
    INSERT INTO media_server_play_counts(item_kind, item_id, plays)
    SELECT NEW.item_kind, NEW.item_id, 1 WHERE NEW.change = 1
    ON CONFLICT(item_kind, item_id) DO UPDATE SET plays = plays + 1;
END;

CREATE TRIGGER trg_media_server_play_insert
AFTER INSERT ON library_play_history
BEGIN
    INSERT INTO media_server_play_count_delta VALUES
        ('artists', NEW.local_artist_id, 1),
        ('albums', CASE WHEN NEW.local_track_id IS NULL THEN NEW.local_album_id END, 1),
        ('tracks', NEW.local_track_id, 1);
END;

CREATE TRIGGER trg_media_server_play_delete
AFTER DELETE ON library_play_history
BEGIN
    INSERT INTO media_server_play_count_delta VALUES
        ('artists', OLD.local_artist_id, -1),
        ('albums', CASE WHEN OLD.local_track_id IS NULL THEN OLD.local_album_id END, -1),
        ('tracks', OLD.local_track_id, -1);
END;

CREATE TRIGGER trg_media_server_play_retarget
AFTER UPDATE OF local_artist_id, local_album_id, local_track_id ON library_play_history
WHEN OLD.local_artist_id IS NOT NEW.local_artist_id
    OR OLD.local_track_id IS NOT NEW.local_track_id
    OR (OLD.local_track_id IS NULL AND NEW.local_track_id IS NULL
        AND OLD.local_album_id IS NOT NEW.local_album_id)
BEGIN
    INSERT INTO media_server_play_count_delta VALUES
        ('artists', OLD.local_artist_id, -1),
        ('albums', CASE WHEN OLD.local_track_id IS NULL THEN OLD.local_album_id END, -1),
        ('tracks', OLD.local_track_id, -1),
        ('artists', NEW.local_artist_id, 1),
        ('albums', CASE WHEN NEW.local_track_id IS NULL THEN NEW.local_album_id END, 1),
        ('tracks', NEW.local_track_id, 1);
END;

PRAGMA user_version = 215;
