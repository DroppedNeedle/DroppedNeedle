-- Live events keep a sweep cursor and an artist resolution per source, so each
-- source walks the followed artists on its own budget. The Ticketmaster and
-- Skiddle resolution tables fold into one pair keyed by source.

CREATE TABLE catalog_artist_event_checks_by_source (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle')),
    artist_mbid_lower TEXT NOT NULL,
    last_checked_at INTEGER,
    last_status TEXT CHECK (last_status IN ('ok', 'error')),
    last_error TEXT,
    PRIMARY KEY (source, artist_mbid_lower)
) STRICT;

INSERT INTO catalog_artist_event_checks_by_source
    (source, artist_mbid_lower, last_checked_at, last_status, last_error)
SELECT s.source, c.artist_mbid_lower, c.last_checked_at, c.last_status, c.last_error
FROM catalog_artist_event_checks c
CROSS JOIN (SELECT 'ticketmaster' AS source UNION ALL SELECT 'skiddle') s;

DROP TABLE catalog_artist_event_checks;
ALTER TABLE catalog_artist_event_checks_by_source RENAME TO catalog_artist_event_checks;

CREATE TABLE catalog_artist_event_resolutions (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle')),
    artist_mbid_lower TEXT NOT NULL,
    match_basis TEXT NOT NULL CHECK (match_basis IN ('mbid', 'exact_name', 'none')),
    resolved_at INTEGER NOT NULL,
    PRIMARY KEY (source, artist_mbid_lower)
) STRICT;

CREATE TABLE catalog_artist_event_source_ids (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle')),
    artist_mbid_lower TEXT NOT NULL,
    source_artist_id TEXT NOT NULL CHECK (length(source_artist_id) > 0),
    PRIMARY KEY (source, artist_mbid_lower, source_artist_id),
    FOREIGN KEY (source, artist_mbid_lower)
        REFERENCES catalog_artist_event_resolutions (source, artist_mbid_lower) ON DELETE CASCADE
) STRICT;

INSERT INTO catalog_artist_event_resolutions (source, artist_mbid_lower, match_basis, resolved_at)
SELECT 'ticketmaster', artist_mbid_lower, match_basis, resolved_at
FROM catalog_artist_tm_attractions;

INSERT INTO catalog_artist_event_source_ids (source, artist_mbid_lower, source_artist_id)
SELECT 'ticketmaster', artist_mbid_lower, attraction_id
FROM catalog_artist_tm_attractions
WHERE attraction_id IS NOT NULL AND attraction_id != '';

INSERT INTO catalog_artist_event_resolutions (source, artist_mbid_lower, match_basis, resolved_at)
SELECT 'skiddle', r.artist_mbid_lower,
    CASE WHEN EXISTS (
        SELECT 1 FROM catalog_artist_skiddle_ids i WHERE i.artist_mbid_lower = r.artist_mbid_lower
    ) THEN 'exact_name' ELSE 'none' END,
    r.resolved_at
FROM catalog_artist_skiddle_resolutions r;

INSERT INTO catalog_artist_event_source_ids (source, artist_mbid_lower, source_artist_id)
SELECT 'skiddle', i.artist_mbid_lower, i.skiddle_artistid
FROM catalog_artist_skiddle_ids i
JOIN catalog_artist_skiddle_resolutions r ON r.artist_mbid_lower = i.artist_mbid_lower
WHERE i.skiddle_artistid != '';

DROP TABLE catalog_artist_tm_attractions;
DROP TABLE catalog_artist_skiddle_ids;
DROP TABLE catalog_artist_skiddle_resolutions;

PRAGMA user_version = 219;
