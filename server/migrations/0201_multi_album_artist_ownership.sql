-- Treat every credited album artist in local_album_artists (plus
-- local_albums.album_artist_id as fallback) as an owner of live owned albums
-- in the artist-count and artist-album-credit read models, and backfill
-- existing co-album-artists through the shared refresh views.

DROP VIEW library_artist_counts_rule;
CREATE VIEW library_artist_counts_rule
    (local_artist_id, folded_name, album_count, appearance_count) AS
SELECT r.id, r.folded_name,
       (SELECT COUNT(*) FROM local_albums lo INDEXED BY idx_local_albums_owned_leader
        WHERE lo.album_artist_id = r.id AND lo.retired_into_album_id IS NULL
          AND lo.has_indexed_track = 1)
       + (SELECT COUNT(DISTINCT laa.local_album_id)
          FROM local_album_artists laa INDEXED BY idx_local_album_artists_reverse
          JOIN local_albums lb ON lb.id = laa.local_album_id
          WHERE laa.local_artist_id = r.id
            AND lb.album_artist_id != r.id
            AND lb.retired_into_album_id IS NULL
            AND lb.has_indexed_track = 1),
       (SELECT COUNT(*) FROM library_artist_album_credits p
        WHERE p.local_artist_id = r.id AND p.appearance = 1)
FROM local_artists r
WHERE r.retired_into_artist_id IS NULL
  AND (EXISTS (SELECT 1 FROM local_albums la INDEXED BY idx_local_albums_owned_leader
               WHERE la.album_artist_id = r.id AND la.retired_into_album_id IS NULL
                 AND la.has_indexed_track = 1)
       OR EXISTS (SELECT 1 FROM library_artist_album_credits p
                  WHERE p.local_artist_id = r.id AND p.live = 1)
       OR EXISTS (SELECT 1 FROM local_album_artists laa INDEXED BY idx_local_album_artists_reverse
                  JOIN local_albums lb ON lb.id = laa.local_album_id
                  WHERE laa.local_artist_id = r.id AND lb.retired_into_album_id IS NULL
                    AND lb.has_indexed_track = 1));

DROP TRIGGER trg_artist_album_credits_refresh;
CREATE TRIGGER trg_artist_album_credits_refresh
INSTEAD OF INSERT ON library_artist_album_credits_refresh
WHEN NEW.local_artist_id IS NOT NULL AND NEW.local_album_id IS NOT NULL
BEGIN
    DELETE FROM library_artist_album_credits
    WHERE local_artist_id = NEW.local_artist_id AND local_album_id = NEW.local_album_id
      AND NOT EXISTS (
          SELECT 1 FROM local_tracks t INDEXED BY idx_local_tracks_album_availability
          WHERE t.local_album_id = NEW.local_album_id AND t.availability = 'indexed'
            AND EXISTS (SELECT 1 FROM local_track_artists c
                        WHERE c.local_track_id = t.id
                          AND c.local_artist_id = NEW.local_artist_id));
    INSERT INTO library_artist_album_credits
        (local_artist_id, local_album_id, indexed_tracks, live, appearance)
    SELECT NEW.local_artist_id, b.id, n.tracks, b.retired_into_album_id IS NULL,
           b.retired_into_album_id IS NULL
           AND b.album_artist_id != NEW.local_artist_id
           AND NOT EXISTS (
               SELECT 1 FROM local_album_artists laa
               WHERE laa.local_album_id = b.id
                 AND laa.local_artist_id = NEW.local_artist_id
           )
    FROM local_albums b,
         (SELECT COUNT(*) AS tracks
          FROM local_tracks t INDEXED BY idx_local_tracks_album_availability
          WHERE t.local_album_id = NEW.local_album_id AND t.availability = 'indexed'
            AND EXISTS (SELECT 1 FROM local_track_artists c
                        WHERE c.local_track_id = t.id
                          AND c.local_artist_id = NEW.local_artist_id)) n
    WHERE b.id = NEW.local_album_id AND n.tracks > 0
    ON CONFLICT (local_artist_id, local_album_id) DO UPDATE SET
        indexed_tracks = excluded.indexed_tracks,
        live = excluded.live,
        appearance = excluded.appearance
    WHERE indexed_tracks IS NOT excluded.indexed_tracks
       OR live IS NOT excluded.live
       OR appearance IS NOT excluded.appearance;
END;

DROP TRIGGER trg_artist_counts_album_credit_insert;
CREATE TRIGGER trg_artist_counts_album_credit_insert
AFTER INSERT ON local_album_artists
WHEN EXISTS (
    SELECT 1 FROM local_albums b
    WHERE b.id = NEW.local_album_id
      AND b.retired_into_album_id IS NULL
      AND b.has_indexed_track = 1
)
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = NEW.local_artist_id
      AND local_album_id = NEW.local_album_id
      AND appearance = 1;
    INSERT INTO library_artist_counts_refresh (local_artist_id) VALUES (NEW.local_artist_id);
END;

DROP TRIGGER trg_artist_counts_album_credit_delete;
CREATE TRIGGER trg_artist_counts_album_credit_delete
AFTER DELETE ON local_album_artists
WHEN EXISTS (
    SELECT 1 FROM local_albums b
    WHERE b.id = OLD.local_album_id
      AND b.retired_into_album_id IS NULL
      AND b.has_indexed_track = 1
)
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = OLD.local_artist_id
      AND local_album_id = OLD.local_album_id
      AND live = 1
      AND appearance = 0;
    INSERT INTO library_artist_counts_refresh (local_artist_id) VALUES (OLD.local_artist_id);
END;

DROP TRIGGER trg_artist_counts_album_credit_update;
CREATE TRIGGER trg_artist_counts_album_credit_update
AFTER UPDATE OF local_artist_id, local_album_id ON local_album_artists
WHEN OLD.local_artist_id IS NOT NEW.local_artist_id
  OR OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = OLD.local_artist_id AND local_album_id = OLD.local_album_id
    UNION
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = NEW.local_artist_id AND local_album_id = NEW.local_album_id;
    INSERT INTO library_artist_counts_refresh (local_artist_id)
    SELECT OLD.local_artist_id UNION SELECT NEW.local_artist_id;
END;

INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
SELECT p.local_artist_id, p.local_album_id
FROM library_artist_album_credits p
WHERE p.appearance = 1
  AND EXISTS (
      SELECT 1 FROM local_album_artists laa
      WHERE laa.local_artist_id = p.local_artist_id
        AND laa.local_album_id = p.local_album_id
  );

INSERT INTO library_artist_counts_refresh (local_artist_id)
SELECT DISTINCT laa.local_artist_id
FROM local_album_artists laa
JOIN local_albums b ON b.id = laa.local_album_id
WHERE b.album_artist_id != laa.local_artist_id;

PRAGMA user_version = 201;
