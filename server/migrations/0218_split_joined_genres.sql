-- Split semicolon-joined local genre rows into separate rows in order,
-- trimming ASCII, no-break, and ideographic spaces and dropping empties and
-- duplicates. Tracks holding any non-local row are left untouched; on affected
-- tracks, rows whose name and folded_name disagree on semicolon count stay
-- whole. Also drops the legacy scalar sync trigger and unused artwork index.

CREATE TEMP TABLE _m0218_affected (
    local_track_id TEXT PRIMARY KEY
);

INSERT INTO _m0218_affected (local_track_id)
SELECT DISTINCT g.local_track_id
FROM local_track_genres g
WHERE g.source = 'local'
  AND instr(g.name, ';') > 0
  AND length(g.name) - length(replace(g.name, ';', ''))
      = length(g.folded_name) - length(replace(g.folded_name, ';', ''))
  AND NOT EXISTS (
      SELECT 1 FROM local_track_genres o
      WHERE o.local_track_id = g.local_track_id
        AND o.source != 'local'
  );

CREATE TEMP TABLE _m0218_rebuilt (
    local_track_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    folded_name TEXT NOT NULL,
    source TEXT NOT NULL,
    genre_mbid TEXT,
    weight INTEGER,
    source_document_revision TEXT
);

WITH RECURSIVE
source_rows AS (
    SELECT g.local_track_id, g.position AS orig_pos, g.name, g.folded_name,
           g.source, g.genre_mbid, g.weight, g.source_document_revision,
           instr(g.name, ';') > 0
               AND length(g.name) - length(replace(g.name, ';', ''))
                   = length(g.folded_name) - length(replace(g.folded_name, ';', '')) AS can_split
    FROM _m0218_affected a
    JOIN local_track_genres g ON g.local_track_id = a.local_track_id
),
split(
    local_track_id, orig_pos, part_idx,
    part_name, rest_name, part_folded, rest_folded,
    source, genre_mbid, weight, source_document_revision
) AS (
    SELECT local_track_id, orig_pos, 0,
           CASE WHEN can_split THEN substr(name, 1, instr(name, ';') - 1) ELSE name END,
           CASE WHEN can_split THEN substr(name, instr(name, ';') + 1) ELSE NULL END,
           CASE WHEN can_split THEN substr(folded_name, 1, instr(folded_name, ';') - 1) ELSE folded_name END,
           CASE WHEN can_split THEN substr(folded_name, instr(folded_name, ';') + 1) ELSE NULL END,
           source, genre_mbid, weight, source_document_revision
    FROM source_rows
    UNION ALL
    SELECT local_track_id, orig_pos, part_idx + 1,
           CASE WHEN instr(rest_name, ';') > 0 THEN substr(rest_name, 1, instr(rest_name, ';') - 1) ELSE rest_name END,
           CASE WHEN instr(rest_name, ';') > 0 THEN substr(rest_name, instr(rest_name, ';') + 1) ELSE NULL END,
           CASE WHEN instr(rest_folded, ';') > 0 THEN substr(rest_folded, 1, instr(rest_folded, ';') - 1) ELSE rest_folded END,
           CASE WHEN instr(rest_folded, ';') > 0 THEN substr(rest_folded, instr(rest_folded, ';') + 1) ELSE NULL END,
           source, genre_mbid, weight, source_document_revision
    FROM split
    WHERE rest_name IS NOT NULL
),
cleaned AS (
    SELECT local_track_id, orig_pos, part_idx,
           trim(part_name, ' ' || char(9) || char(10) || char(13) || char(160) || char(12288)) AS name,
           trim(part_folded, ' ' || char(9) || char(10) || char(13) || char(160) || char(12288)) AS folded_name,
           source, genre_mbid, weight, source_document_revision
    FROM split
),
deduped AS (
    SELECT local_track_id, orig_pos, part_idx, name, folded_name,
           source, genre_mbid, weight, source_document_revision,
           row_number() OVER (
               PARTITION BY local_track_id, folded_name
               ORDER BY orig_pos, part_idx
           ) AS dup_rn
    FROM cleaned
    WHERE length(name) > 0 AND length(folded_name) > 0
)
INSERT INTO _m0218_rebuilt (
    local_track_id, position, name, folded_name, source,
    genre_mbid, weight, source_document_revision
)
SELECT local_track_id,
       row_number() OVER (PARTITION BY local_track_id ORDER BY orig_pos, part_idx) - 1,
       name, folded_name, source, genre_mbid, weight, source_document_revision
FROM deduped
WHERE dup_rn = 1;

DELETE FROM local_track_genres
WHERE local_track_id IN (SELECT local_track_id FROM _m0218_affected);

INSERT INTO local_track_genres (
    local_track_id, position, name, folded_name, source,
    genre_mbid, weight, source_document_revision
)
SELECT local_track_id, position, name, folded_name, source,
       genre_mbid, weight, source_document_revision
FROM _m0218_rebuilt;

DROP TABLE temp._m0218_rebuilt;
DROP TABLE temp._m0218_affected;

DROP TRIGGER IF EXISTS trg_normalized_genres_legacy_scalar_update;
DROP INDEX IF EXISTS idx_local_tracks_genre_artwork;

PRAGMA user_version = 218;
