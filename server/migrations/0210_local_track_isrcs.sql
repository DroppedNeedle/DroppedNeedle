-- Normalized per-track ISRC index maintained by triggers from
-- local_track_edition_tags.isrcs so owned_isrcs_in seeks
-- idx_local_track_isrcs_isrc directly in O(M log N) instead of scanning
-- every local_track_edition_tags row.

CREATE TABLE local_track_isrcs (
    local_track_id TEXT NOT NULL REFERENCES local_tracks(id) ON DELETE CASCADE,
    isrc TEXT NOT NULL,
    PRIMARY KEY (local_track_id, isrc)
) STRICT;

CREATE INDEX idx_local_track_isrcs_isrc
    ON local_track_isrcs(isrc, local_track_id);

-- Shared refresh rule used by both the triggers below and the backfill:
-- split comma-separated ISRCs safely via json_quote + replace + json_each,
-- trim spaces, uppercase, drop empty tokens, and deduplicate per track.
CREATE VIEW local_track_isrcs_refresh (local_track_id, isrcs) AS
SELECT NULL, NULL WHERE 0;

CREATE TRIGGER trg_local_track_isrcs_refresh
INSTEAD OF INSERT ON local_track_isrcs_refresh
WHEN NEW.local_track_id IS NOT NULL
 AND NEW.isrcs IS NOT NULL
 AND NEW.isrcs != ''
BEGIN
    INSERT OR IGNORE INTO local_track_isrcs (local_track_id, isrc)
    SELECT NEW.local_track_id, upper(trim(j.value))
    FROM json_each('[' || replace(json_quote(NEW.isrcs), ',', '","') || ']') j
    WHERE trim(j.value) != '';
END;

CREATE TRIGGER trg_local_track_isrcs_insert
AFTER INSERT ON local_track_edition_tags
WHEN NEW.isrcs IS NOT NULL AND NEW.isrcs != ''
BEGIN
    INSERT INTO local_track_isrcs_refresh (local_track_id, isrcs)
    VALUES (NEW.local_track_id, NEW.isrcs);
END;

CREATE TRIGGER trg_local_track_isrcs_update
AFTER UPDATE OF local_track_id, isrcs ON local_track_edition_tags
WHEN OLD.local_track_id IS NOT NEW.local_track_id
  OR OLD.isrcs IS NOT NEW.isrcs
BEGIN
    DELETE FROM local_track_isrcs WHERE local_track_id = OLD.local_track_id;
    DELETE FROM local_track_isrcs
    WHERE OLD.local_track_id IS NOT NEW.local_track_id
      AND local_track_id = NEW.local_track_id;
    INSERT INTO local_track_isrcs_refresh (local_track_id, isrcs)
    SELECT NEW.local_track_id, NEW.isrcs
    WHERE NEW.isrcs IS NOT NULL AND NEW.isrcs != '';
END;

CREATE TRIGGER trg_local_track_isrcs_delete
AFTER DELETE ON local_track_edition_tags
WHEN OLD.isrcs IS NOT NULL AND OLD.isrcs != ''
 AND EXISTS (SELECT 1 FROM local_tracks WHERE id = OLD.local_track_id)
BEGIN
    DELETE FROM local_track_isrcs WHERE local_track_id = OLD.local_track_id;
END;

INSERT INTO local_track_isrcs_refresh (local_track_id, isrcs)
SELECT local_track_id, isrcs
FROM local_track_edition_tags
WHERE isrcs IS NOT NULL AND isrcs != '';

PRAGMA user_version = 210;
