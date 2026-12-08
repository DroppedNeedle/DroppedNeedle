-- Guard all four genre-artwork update triggers so unchanged rescan upserts
-- do zero work, eliminate cascading double-refreshes in artist-counts
-- triggers, and collapse trg_user_album_plays_refresh into a single
-- range-seekable grouped join on idx_play_history_user_track.

DROP TRIGGER trg_genre_artwork_album_update;
CREATE TRIGGER trg_genre_artwork_album_update
AFTER UPDATE OF title, album_artist_id, album_artist_name, retired_into_album_id
ON local_albums
WHEN OLD.title IS NOT NEW.title
  OR OLD.album_artist_id IS NOT NEW.album_artist_id
  OR OLD.album_artist_name IS NOT NEW.album_artist_name
  OR OLD.retired_into_album_id IS NOT NEW.retired_into_album_id
BEGIN
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    SELECT DISTINCT genre.folded_name, 1
    FROM local_tracks t INDEXED BY idx_local_tracks_album_availability
    JOIN local_track_genres genre ON genre.local_track_id = t.id
    WHERE t.local_album_id = NEW.id
      AND t.availability = 'indexed'
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
END;

DROP TRIGGER trg_genre_artwork_normalized_update;
CREATE TRIGGER trg_genre_artwork_normalized_update
AFTER UPDATE OF name, folded_name ON local_track_genres
WHEN OLD.name IS NOT NEW.name
  OR OLD.folded_name IS NOT NEW.folded_name
BEGIN
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    VALUES (OLD.folded_name, 1)
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    SELECT NEW.folded_name, 1 WHERE NEW.folded_name != OLD.folded_name
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
END;

DROP TRIGGER trg_genre_artwork_track_update;
CREATE TRIGGER trg_genre_artwork_track_update
AFTER UPDATE OF genre, genre_folded, availability, local_album_id ON local_tracks
WHEN OLD.genre IS NOT NEW.genre
  OR OLD.genre_folded IS NOT NEW.genre_folded
  OR OLD.availability IS NOT NEW.availability
  OR OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    SELECT COALESCE(OLD.genre_folded, lower(trim(OLD.genre))), 1
    WHERE OLD.genre IS NOT NULL AND trim(OLD.genre) != ''
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    SELECT COALESCE(NEW.genre_folded, lower(trim(NEW.genre))), 1
    WHERE NEW.genre IS NOT NULL AND trim(NEW.genre) != ''
      AND COALESCE(NEW.genre_folded, lower(trim(NEW.genre)))
          != COALESCE(OLD.genre_folded, lower(trim(OLD.genre)), '')
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
END;

DROP TRIGGER trg_genre_artwork_artwork_update;
CREATE TRIGGER trg_genre_artwork_artwork_update
AFTER UPDATE OF cover_url, source, source_locator, content_hash, version
ON local_album_artwork
WHEN OLD.cover_url IS NOT NEW.cover_url
  OR OLD.source IS NOT NEW.source
  OR OLD.source_locator IS NOT NEW.source_locator
  OR OLD.content_hash IS NOT NEW.content_hash
  OR OLD.version IS NOT NEW.version
BEGIN
    INSERT INTO catalog_genre_artwork_revisions(genre_folded, value)
    SELECT DISTINCT genre.folded_name, 1
    FROM local_tracks t INDEXED BY idx_local_tracks_album_availability
    JOIN local_track_genres genre ON genre.local_track_id = t.id
    WHERE t.local_album_id = NEW.local_album_id
      AND t.availability = 'indexed'
    ON CONFLICT(genre_folded) DO UPDATE SET value = value + 1;
END;

-- When a co-album-artist credit already has a track-credit pair on this album,
-- refreshing library_artist_album_credits flips appearance 1 -> 0 and fires
-- trg_artist_counts_pair_update, which already refreshes library_artist_counts.
-- Skip the unconditional second refresh when that pair exists.
DROP TRIGGER trg_artist_counts_album_credit_insert;
CREATE TRIGGER trg_artist_counts_album_credit_insert
AFTER INSERT ON local_album_artists
WHEN EXISTS (
    SELECT 1 FROM local_albums b
    WHERE b.id = NEW.local_album_id
      AND b.retired_into_album_id IS NULL
      AND b.has_indexed_track = 1
      AND b.album_artist_id != NEW.local_artist_id
)
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = NEW.local_artist_id
      AND local_album_id = NEW.local_album_id
      AND appearance = 1;
    INSERT INTO library_artist_counts_refresh (local_artist_id)
    SELECT NEW.local_artist_id
    WHERE NOT EXISTS (
        SELECT 1 FROM library_artist_album_credits
        WHERE local_artist_id = NEW.local_artist_id
          AND local_album_id = NEW.local_album_id
    );
END;

DROP TRIGGER trg_artist_counts_album_credit_delete;
CREATE TRIGGER trg_artist_counts_album_credit_delete
AFTER DELETE ON local_album_artists
WHEN EXISTS (
    SELECT 1 FROM local_albums b
    WHERE b.id = OLD.local_album_id
      AND b.retired_into_album_id IS NULL
      AND b.has_indexed_track = 1
      AND b.album_artist_id != OLD.local_artist_id
)
 AND NOT EXISTS (
    SELECT 1 FROM local_album_artists laa
    WHERE laa.local_album_id = OLD.local_album_id
      AND laa.local_artist_id = OLD.local_artist_id
)
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_artist_id = OLD.local_artist_id
      AND local_album_id = OLD.local_album_id
      AND live = 1
      AND appearance = 0;
    INSERT INTO library_artist_counts_refresh (local_artist_id)
    SELECT OLD.local_artist_id
    WHERE NOT EXISTS (
        SELECT 1 FROM library_artist_album_credits
        WHERE local_artist_id = OLD.local_artist_id
          AND local_album_id = OLD.local_album_id
    );
END;

DROP TRIGGER trg_artist_counts_album_credit_update;
CREATE TRIGGER trg_artist_counts_album_credit_update
AFTER UPDATE OF local_artist_id, local_album_id ON local_album_artists
WHEN OLD.local_artist_id IS NOT NEW.local_artist_id
  OR OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE (local_artist_id = OLD.local_artist_id
           AND local_album_id = OLD.local_album_id
           AND live = 1 AND appearance = 0)
       OR (local_artist_id = NEW.local_artist_id
           AND local_album_id = NEW.local_album_id
           AND appearance = 1);
    INSERT INTO library_artist_counts_refresh (local_artist_id)
    SELECT artist_id FROM (
        SELECT OLD.local_artist_id AS artist_id
        WHERE EXISTS (
            SELECT 1 FROM local_albums b
            WHERE b.id = OLD.local_album_id
              AND b.retired_into_album_id IS NULL
              AND b.has_indexed_track = 1
              AND b.album_artist_id != OLD.local_artist_id
        )
          AND NOT EXISTS (
              SELECT 1 FROM library_artist_album_credits
              WHERE local_artist_id = OLD.local_artist_id
                AND local_album_id = OLD.local_album_id
          )
        UNION
        SELECT NEW.local_artist_id AS artist_id
        WHERE EXISTS (
            SELECT 1 FROM local_albums b
            WHERE b.id = NEW.local_album_id
              AND b.retired_into_album_id IS NULL
              AND b.has_indexed_track = 1
              AND b.album_artist_id != NEW.local_artist_id
        )
          AND NOT EXISTS (
              SELECT 1 FROM library_artist_album_credits
              WHERE local_artist_id = NEW.local_artist_id
                AND local_album_id = NEW.local_album_id
          )
    )
    WHERE NOT (
        artist_id = OLD.local_artist_id
        AND EXISTS (
            SELECT 1 FROM library_artist_album_credits
            WHERE local_artist_id = OLD.local_artist_id
              AND local_album_id = OLD.local_album_id
              AND appearance = 1
        )
    );
END;

DROP TRIGGER trg_artist_counts_album_update;
CREATE TRIGGER trg_artist_counts_album_update
AFTER UPDATE OF album_artist_id, retired_into_album_id, has_indexed_track ON local_albums
WHEN (OLD.retired_into_album_id IS NULL) IS NOT (NEW.retired_into_album_id IS NULL)
  OR (NEW.retired_into_album_id IS NULL
      AND (OLD.has_indexed_track IS NOT NEW.has_indexed_track
           OR (OLD.album_artist_id IS NOT NEW.album_artist_id
               AND NEW.has_indexed_track = 1)))
BEGIN
    INSERT INTO library_artist_album_credits_refresh (local_artist_id, local_album_id)
    SELECT local_artist_id, local_album_id FROM library_artist_album_credits
    WHERE local_album_id = NEW.id
      AND ((OLD.retired_into_album_id IS NULL) IS NOT (NEW.retired_into_album_id IS NULL)
           OR (OLD.album_artist_id IS NOT NEW.album_artist_id
               AND local_artist_id IN (OLD.album_artist_id, NEW.album_artist_id)));
    INSERT INTO library_artist_counts_refresh (local_artist_id)
    SELECT artist_id FROM (
        SELECT OLD.album_artist_id AS artist_id
        UNION
        SELECT NEW.album_artist_id AS artist_id
        UNION
        SELECT local_artist_id AS artist_id
        FROM local_album_artists
        WHERE local_album_id = NEW.id
          AND ((OLD.retired_into_album_id IS NULL) IS NOT (NEW.retired_into_album_id IS NULL)
               OR OLD.has_indexed_track IS NOT NEW.has_indexed_track)
    )
    WHERE NOT (
        (OLD.retired_into_album_id IS NULL) IS NOT (NEW.retired_into_album_id IS NULL)
        AND EXISTS (
            SELECT 1 FROM library_artist_album_credits p
            WHERE p.local_artist_id = artist_id AND p.local_album_id = NEW.id
        )
    )
      AND NOT (
        OLD.retired_into_album_id IS NULL
        AND NEW.retired_into_album_id IS NULL
        AND OLD.has_indexed_track IS NEW.has_indexed_track
        AND EXISTS (
            SELECT 1 FROM library_artist_album_credits p
            WHERE p.local_artist_id = artist_id AND p.local_album_id = NEW.id
        )
    );
END;

DROP TRIGGER trg_user_album_plays_refresh;
CREATE TRIGGER trg_user_album_plays_refresh
INSTEAD OF INSERT ON library_user_album_plays_refresh
WHEN NEW.local_album_id IS NOT NULL
 AND EXISTS (SELECT 1 FROM local_albums WHERE id = NEW.local_album_id)
BEGIN
    DELETE FROM library_user_album_plays
    WHERE user_id = NEW.user_id AND local_album_id = NEW.local_album_id;
    INSERT INTO library_user_album_plays (user_id, local_album_id, plays, last_played_at, played)
    SELECT NEW.user_id, NEW.local_album_id, SUM(plays), MAX(last) * 1000,
           SUM(indexed) > 0 AND SUM(indexed AND plays = 0) = 0
    FROM (
        SELECT indexed,
               CASE WHEN counted > 0 THEN counted
                    WHEN marked IS NOT NULL THEN 1 ELSE 0 END AS plays,
               CASE WHEN counted > 0 THEN COALESCE(latest, marked) ELSE marked END AS last
        FROM (
            SELECT t.availability = 'indexed' AS indexed,
                   m.marked_played_at / 1000 AS marked,
                   COUNT(h.played_at) AS counted,
                   MAX(h.played_at) / 1000 AS latest
            FROM local_tracks t
            LEFT JOIN catalog_user_play_marks m
                ON m.user_id = NEW.user_id AND m.local_track_id = t.id
            LEFT JOIN library_play_history h INDEXED BY idx_play_history_user_track
                ON h.user_id = NEW.user_id
               AND h.local_track_id = t.id
               AND h.played_at >= COALESCE(
                   (m.marked_unplayed_at / 1000 + 1) * 1000,
                   -9223372036854775807
               )
            WHERE t.local_album_id = NEW.local_album_id
            GROUP BY t.search_key
        )
        UNION ALL
        SELECT 0, COUNT(*), MAX(h.played_at) / 1000
        FROM library_play_history h INDEXED BY idx_play_history_user_album_no_track
        WHERE h.user_id = NEW.user_id AND h.local_track_id IS NULL
          AND h.local_album_id = NEW.local_album_id AND h.local_album_id IS NOT NULL
    )
    HAVING SUM(plays) > 0;
END;

PRAGMA user_version = 209;
