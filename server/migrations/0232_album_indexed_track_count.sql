-- Per-album indexed track count on `local_albums`, maintained inside the
-- existing `trg_user_album_plays_track_{insert,delete,update}` triggers.
--
-- Keeping `has_indexed_track` as a separate split UPDATE avoids rewriting
-- `idx_local_albums_owned_leader` or firing `local_albums` UPDATE triggers
-- on tracks 2..N, and replaces the baseline `EXISTS (local_tracks)` probe
-- on track deletes and updates with an O(1) `indexed_track_count = 0` check.
ALTER TABLE local_albums
    ADD COLUMN indexed_track_count INTEGER NOT NULL DEFAULT 0
    CHECK (indexed_track_count >= 0);

-- Set-based backfill from existing indexed tracks, then re-derive
-- `has_indexed_track` so incremental edge triggers start from exact parity.
UPDATE local_albums
SET indexed_track_count = COALESCE((
    SELECT COUNT(*)
    FROM local_tracks t
    WHERE t.local_album_id = local_albums.id
      AND t.availability = 'indexed'
), 0);

UPDATE local_albums
SET has_indexed_track = (indexed_track_count > 0)
WHERE has_indexed_track IS NOT (indexed_track_count > 0);

DROP TRIGGER trg_user_album_plays_track_insert;
CREATE TRIGGER trg_user_album_plays_track_insert
AFTER INSERT ON local_tracks
WHEN NEW.availability = 'indexed'
BEGIN
    UPDATE local_albums
    SET indexed_track_count = indexed_track_count + 1
    WHERE id = NEW.local_album_id;
    UPDATE local_albums
    SET has_indexed_track = 1
    WHERE id = NEW.local_album_id AND has_indexed_track = 0;
    INSERT INTO library_user_album_plays_refresh (user_id, local_album_id)
    SELECT user_id, local_album_id FROM library_user_album_plays
    WHERE local_album_id = NEW.local_album_id;
END;

DROP TRIGGER trg_user_album_plays_track_delete;
CREATE TRIGGER trg_user_album_plays_track_delete
AFTER DELETE ON local_tracks
BEGIN
    UPDATE local_albums
    SET indexed_track_count = indexed_track_count - 1
    WHERE id = OLD.local_album_id
      AND OLD.availability = 'indexed';
    UPDATE local_albums
    SET has_indexed_track = 0
    WHERE id = OLD.local_album_id
      AND OLD.availability = 'indexed'
      AND indexed_track_count = 0
      AND has_indexed_track = 1;
    INSERT INTO library_user_album_plays_refresh (user_id, local_album_id)
    SELECT user_id, local_album_id FROM library_user_album_plays
    WHERE local_album_id = OLD.local_album_id;
END;

DROP TRIGGER trg_user_album_plays_track_update;
CREATE TRIGGER trg_user_album_plays_track_update
AFTER UPDATE OF availability, local_album_id ON local_tracks
WHEN OLD.local_album_id IS NOT NEW.local_album_id
  OR (OLD.availability = 'indexed') IS NOT (NEW.availability = 'indexed')
BEGIN
    UPDATE local_albums
    SET indexed_track_count = indexed_track_count - 1
    WHERE id = OLD.local_album_id
      AND OLD.availability = 'indexed';
    UPDATE local_albums
    SET has_indexed_track = 0
    WHERE id = OLD.local_album_id
      AND OLD.availability = 'indexed'
      AND indexed_track_count = 0
      AND has_indexed_track = 1;
    UPDATE local_albums
    SET indexed_track_count = indexed_track_count + 1
    WHERE id = NEW.local_album_id
      AND NEW.availability = 'indexed';
    UPDATE local_albums
    SET has_indexed_track = 1
    WHERE id = NEW.local_album_id
      AND NEW.availability = 'indexed'
      AND has_indexed_track = 0;
    INSERT INTO library_user_album_plays_refresh (user_id, local_album_id)
    SELECT u.user_id, x.id
    FROM (SELECT DISTINCT user_id FROM library_user_album_plays
          WHERE local_album_id IN (OLD.local_album_id, NEW.local_album_id)) u
    CROSS JOIN (SELECT OLD.local_album_id AS id UNION SELECT NEW.local_album_id) x;
END;

PRAGMA user_version = 232;
