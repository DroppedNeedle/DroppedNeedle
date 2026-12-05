-- Key catalog_track_format_stats by codec (telling ALAC apart from lossy m4a
-- via bit_depth, matching track_codec! and 0174_album_primary_format.sql) and
-- backfill existing indexed tracks.

DROP TRIGGER trg_track_stats_add;
DROP TRIGGER trg_track_stats_delete;
DROP TRIGGER trg_track_stats_insert;
DROP TRIGGER trg_track_stats_remove;

CREATE TRIGGER trg_track_stats_insert
AFTER INSERT ON local_tracks
WHEN NEW.availability = 'indexed'
BEGIN
    INSERT INTO catalog_track_format_stats(file_format, indexed_tracks, indexed_bytes)
    VALUES (
        CASE WHEN LOWER(NEW.file_format) = 'm4a' AND NEW.bit_depth IS NOT NULL
             THEN 'alac' ELSE LOWER(NEW.file_format) END,
        1,
        NEW.file_size_bytes
    )
    ON CONFLICT(file_format) DO UPDATE SET
        indexed_tracks = indexed_tracks + 1,
        indexed_bytes = indexed_bytes + excluded.indexed_bytes;
END;

CREATE TRIGGER trg_track_stats_delete
AFTER DELETE ON local_tracks
WHEN OLD.availability = 'indexed'
BEGIN
    UPDATE catalog_track_format_stats
    SET indexed_tracks = indexed_tracks - 1,
        indexed_bytes = indexed_bytes - OLD.file_size_bytes
    WHERE file_format = CASE WHEN LOWER(OLD.file_format) = 'm4a' AND OLD.bit_depth IS NOT NULL
                             THEN 'alac' ELSE LOWER(OLD.file_format) END;
END;

CREATE TRIGGER trg_track_stats_add
AFTER UPDATE OF availability, file_format, bit_depth, file_size_bytes ON local_tracks
WHEN NEW.availability = 'indexed'
 AND (OLD.availability IS NOT 'indexed'
      OR LOWER(NEW.file_format) IS NOT LOWER(OLD.file_format)
      OR (OLD.bit_depth IS NULL) IS NOT (NEW.bit_depth IS NULL)
      OR NEW.file_size_bytes IS NOT OLD.file_size_bytes)
BEGIN
    INSERT INTO catalog_track_format_stats(file_format, indexed_tracks, indexed_bytes)
    VALUES (
        CASE WHEN LOWER(NEW.file_format) = 'm4a' AND NEW.bit_depth IS NOT NULL
             THEN 'alac' ELSE LOWER(NEW.file_format) END,
        1,
        NEW.file_size_bytes
    )
    ON CONFLICT(file_format) DO UPDATE SET
        indexed_tracks = indexed_tracks + 1,
        indexed_bytes = indexed_bytes + excluded.indexed_bytes;
END;

CREATE TRIGGER trg_track_stats_remove
AFTER UPDATE OF availability, file_format, bit_depth, file_size_bytes ON local_tracks
WHEN OLD.availability = 'indexed'
 AND (NEW.availability IS NOT 'indexed'
      OR LOWER(NEW.file_format) IS NOT LOWER(OLD.file_format)
      OR (OLD.bit_depth IS NULL) IS NOT (NEW.bit_depth IS NULL)
      OR NEW.file_size_bytes IS NOT OLD.file_size_bytes)
BEGIN
    UPDATE catalog_track_format_stats
    SET indexed_tracks = indexed_tracks - 1,
        indexed_bytes = indexed_bytes - OLD.file_size_bytes
    WHERE file_format = CASE WHEN LOWER(OLD.file_format) = 'm4a' AND OLD.bit_depth IS NOT NULL
                             THEN 'alac' ELSE LOWER(OLD.file_format) END;
END;

DELETE FROM catalog_track_format_stats;

INSERT INTO catalog_track_format_stats (file_format, indexed_tracks, indexed_bytes)
SELECT
    CASE WHEN LOWER(file_format) = 'm4a' AND bit_depth IS NOT NULL
         THEN 'alac' ELSE LOWER(file_format) END AS codec,
    COUNT(*),
    COALESCE(SUM(file_size_bytes), 0)
FROM local_tracks
WHERE availability = 'indexed'
GROUP BY codec;

PRAGMA user_version = 205;
