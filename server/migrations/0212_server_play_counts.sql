-- Keep one server-wide play total per local artist, album, or track so sorting
-- and bounded lookups never rescan library_play_history. Album totals roll up
-- direct album plays plus plays of tracks currently on the album.
CREATE TABLE media_server_play_counts (
    item_kind TEXT NOT NULL CHECK (item_kind IN ('artist', 'album', 'track')),
    item_id TEXT NOT NULL,
    plays INTEGER NOT NULL CHECK (plays > 0),
    PRIMARY KEY (item_kind, item_id)
) STRICT, WITHOUT ROWID;

INSERT INTO media_server_play_counts (item_kind, item_id, plays)
SELECT 'artist', local_artist_id, COUNT(*)
FROM library_play_history
WHERE local_artist_id IS NOT NULL
GROUP BY local_artist_id
UNION ALL
SELECT 'album', effective_album_id, COUNT(*)
FROM (
    SELECT CASE WHEN h.local_track_id IS NULL THEN h.local_album_id
        ELSE t.local_album_id
    END AS effective_album_id
    FROM library_play_history h
    LEFT JOIN local_tracks t ON t.id = h.local_track_id
)
WHERE effective_album_id IS NOT NULL
GROUP BY effective_album_id
UNION ALL
SELECT 'track', local_track_id, COUNT(*)
FROM library_play_history
WHERE local_track_id IS NOT NULL
GROUP BY local_track_id;

-- One delta view applies +1/-1 and grouped +N/-N count updates across history
-- writes, track album moves, and account deletions.
CREATE VIEW media_server_play_count_delta AS
SELECT item_kind, item_id, 0 AS delta FROM media_server_play_counts WHERE 0;

CREATE TRIGGER trg_media_server_play_count_delta
INSTEAD OF INSERT ON media_server_play_count_delta
WHEN NEW.item_id IS NOT NULL AND NEW.delta <> 0
BEGIN
    DELETE FROM media_server_play_counts
    WHERE item_kind = NEW.item_kind
      AND item_id = NEW.item_id
      AND NEW.delta < 0
      AND plays + NEW.delta <= 0;
    UPDATE media_server_play_counts
    SET plays = plays + NEW.delta
    WHERE item_kind = NEW.item_kind
      AND item_id = NEW.item_id
      AND NEW.delta < 0
      AND plays + NEW.delta > 0;
    INSERT INTO media_server_play_counts (item_kind, item_id, plays)
    SELECT NEW.item_kind, NEW.item_id, NEW.delta
    WHERE NEW.delta > 0
    ON CONFLICT (item_kind, item_id) DO UPDATE SET plays = plays + excluded.plays;
END;

CREATE TRIGGER trg_media_server_play_insert
AFTER INSERT ON library_play_history
WHEN NEW.local_artist_id IS NOT NULL
  OR NEW.local_album_id IS NOT NULL
  OR NEW.local_track_id IS NOT NULL
BEGIN
    INSERT INTO media_server_play_count_delta (item_kind, item_id, delta)
    SELECT 'artist', NEW.local_artist_id, 1
    WHERE NEW.local_artist_id IS NOT NULL
    UNION ALL
    SELECT 'album', effective_album_id, 1
    FROM (
        SELECT CASE WHEN NEW.local_track_id IS NULL THEN NEW.local_album_id
            ELSE (SELECT local_album_id FROM local_tracks WHERE id = NEW.local_track_id)
        END AS effective_album_id
    )
    WHERE effective_album_id IS NOT NULL
    UNION ALL
    SELECT 'track', NEW.local_track_id, 1
    WHERE NEW.local_track_id IS NOT NULL;
END;

CREATE TRIGGER trg_media_server_play_delete
AFTER DELETE ON library_play_history
WHEN (OLD.local_artist_id IS NOT NULL
   OR OLD.local_album_id IS NOT NULL
   OR OLD.local_track_id IS NOT NULL)
  AND EXISTS (SELECT 1 FROM auth_users WHERE id = OLD.user_id)
BEGIN
    INSERT INTO media_server_play_count_delta (item_kind, item_id, delta)
    SELECT 'artist', OLD.local_artist_id, -1
    WHERE OLD.local_artist_id IS NOT NULL
    UNION ALL
    SELECT 'album', effective_album_id, -1
    FROM (
        SELECT CASE WHEN OLD.local_track_id IS NULL THEN OLD.local_album_id
            ELSE (SELECT local_album_id FROM local_tracks WHERE id = OLD.local_track_id)
        END AS effective_album_id
    )
    WHERE effective_album_id IS NOT NULL
    UNION ALL
    SELECT 'track', OLD.local_track_id, -1
    WHERE OLD.local_track_id IS NOT NULL;
END;

CREATE TRIGGER trg_media_server_play_retarget
AFTER UPDATE OF local_artist_id, local_album_id, local_track_id ON library_play_history
WHEN OLD.local_artist_id IS NOT NEW.local_artist_id
  OR OLD.local_track_id IS NOT NEW.local_track_id
  OR (OLD.local_track_id IS NULL AND OLD.local_album_id IS NOT NEW.local_album_id)
BEGIN
    INSERT INTO media_server_play_count_delta (item_kind, item_id, delta)
    SELECT 'artist', OLD.local_artist_id, -1
    WHERE OLD.local_artist_id IS NOT NEW.local_artist_id
      AND OLD.local_artist_id IS NOT NULL
    UNION ALL
    SELECT 'artist', NEW.local_artist_id, 1
    WHERE OLD.local_artist_id IS NOT NEW.local_artist_id
      AND NEW.local_artist_id IS NOT NULL
    UNION ALL
    SELECT 'album', CASE WHEN d.delta < 0 THEN a.old_album ELSE a.new_album END, d.delta
    FROM (
        SELECT CASE WHEN OLD.local_track_id IS NULL THEN OLD.local_album_id
                   ELSE (SELECT local_album_id FROM local_tracks WHERE id = OLD.local_track_id)
               END AS old_album,
               CASE WHEN NEW.local_track_id IS NULL THEN NEW.local_album_id
                   ELSE (SELECT local_album_id FROM local_tracks WHERE id = NEW.local_track_id)
               END AS new_album
        WHERE OLD.local_track_id IS NOT NEW.local_track_id
           OR (OLD.local_track_id IS NULL AND OLD.local_album_id IS NOT NEW.local_album_id)
    ) a
    CROSS JOIN (SELECT -1 AS delta UNION ALL SELECT 1 AS delta) d
    WHERE a.old_album IS NOT a.new_album
      AND CASE WHEN d.delta < 0 THEN a.old_album ELSE a.new_album END IS NOT NULL
    UNION ALL
    SELECT 'track', OLD.local_track_id, -1
    WHERE OLD.local_track_id IS NOT NEW.local_track_id
      AND OLD.local_track_id IS NOT NULL
    UNION ALL
    SELECT 'track', NEW.local_track_id, 1
    WHERE OLD.local_track_id IS NOT NEW.local_track_id
      AND NEW.local_track_id IS NOT NULL;
END;

CREATE TRIGGER trg_media_server_play_track_move
AFTER UPDATE OF local_album_id ON local_tracks
WHEN OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO media_server_play_count_delta (item_kind, item_id, delta)
    SELECT 'album',
           CASE WHEN d.sign < 0 THEN OLD.local_album_id ELSE NEW.local_album_id END,
           d.sign * c.plays
    FROM media_server_play_counts c
    CROSS JOIN (SELECT -1 AS sign UNION ALL SELECT 1 AS sign) d
    WHERE c.item_kind = 'track' AND c.item_id = NEW.id;
END;

-- Subtract a removed account's plays in one grouped pass before its history
-- rows cascade-delete; trg_media_server_play_delete then skips each row once
-- the parent account is gone.
CREATE TRIGGER trg_media_server_play_account_delete
BEFORE DELETE ON auth_users
BEGIN
    INSERT INTO media_server_play_count_delta (item_kind, item_id, delta)
    SELECT 'artist', local_artist_id, -COUNT(*)
    FROM library_play_history
    WHERE user_id = OLD.id AND local_artist_id IS NOT NULL
    GROUP BY local_artist_id
    UNION ALL
    SELECT 'album', effective_album_id, -COUNT(*)
    FROM (
        SELECT CASE WHEN h.local_track_id IS NULL THEN h.local_album_id
            ELSE t.local_album_id
        END AS effective_album_id
        FROM library_play_history h
        LEFT JOIN local_tracks t ON t.id = h.local_track_id
        WHERE h.user_id = OLD.id
    )
    WHERE effective_album_id IS NOT NULL
    GROUP BY effective_album_id
    UNION ALL
    SELECT 'track', local_track_id, -COUNT(*)
    FROM library_play_history
    WHERE user_id = OLD.id AND local_track_id IS NOT NULL
    GROUP BY local_track_id;
END;

PRAGMA user_version = 212;
