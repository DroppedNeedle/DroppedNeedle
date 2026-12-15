-- Live events keep a sweep cursor and an artist resolution per source, and
-- JamBase joins Ticketmaster and Skiddle as a third source. Every source-keyed
-- table is created or rebuilt once with all three sources in its CHECK.
-- Existing artist cursors copy only to sources that already hold resolution or
-- feed data for that artist, so untouched sources are not polluted with stale
-- errors.

CREATE TABLE catalog_artist_event_checks_new (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle', 'jambase')),
    artist_mbid_lower TEXT NOT NULL,
    last_checked_at INTEGER,
    last_status TEXT CHECK (last_status IN ('ok', 'error')),
    last_error TEXT,
    PRIMARY KEY (source, artist_mbid_lower)
) STRICT;

INSERT INTO catalog_artist_event_checks_new
    (source, artist_mbid_lower, last_checked_at, last_status, last_error)
SELECT 'ticketmaster', c.artist_mbid_lower, c.last_checked_at, c.last_status, c.last_error
FROM catalog_artist_event_checks c
WHERE EXISTS (
    SELECT 1 FROM catalog_artist_tm_attractions t
    WHERE t.artist_mbid_lower = c.artist_mbid_lower
) OR EXISTS (
    SELECT 1 FROM catalog_live_event_feed f
    WHERE f.source = 'ticketmaster' AND f.artist_mbid_lower = c.artist_mbid_lower
)
UNION ALL
SELECT 'skiddle', c.artist_mbid_lower, c.last_checked_at, c.last_status, c.last_error
FROM catalog_artist_event_checks c
WHERE EXISTS (
    SELECT 1 FROM catalog_artist_skiddle_resolutions r
    WHERE r.artist_mbid_lower = c.artist_mbid_lower
) OR EXISTS (
    SELECT 1 FROM catalog_live_event_feed f
    WHERE f.source = 'skiddle' AND f.artist_mbid_lower = c.artist_mbid_lower
);

DROP TABLE catalog_artist_event_checks;
ALTER TABLE catalog_artist_event_checks_new RENAME TO catalog_artist_event_checks;

CREATE TABLE catalog_artist_event_resolutions (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle', 'jambase')),
    artist_mbid_lower TEXT NOT NULL,
    match_basis TEXT NOT NULL CHECK (match_basis IN ('mbid', 'exact_name', 'none')),
    resolved_at INTEGER NOT NULL,
    PRIMARY KEY (source, artist_mbid_lower)
) STRICT;

CREATE TABLE catalog_artist_event_source_ids (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle', 'jambase')),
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
        SELECT 1 FROM catalog_artist_skiddle_ids i
        WHERE i.artist_mbid_lower = r.artist_mbid_lower AND i.skiddle_artistid != ''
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

CREATE TABLE catalog_live_event_feed_new (
    source TEXT NOT NULL CHECK (source IN ('ticketmaster', 'skiddle', 'jambase')),
    source_event_id TEXT NOT NULL,
    artist_mbid_lower TEXT NOT NULL,
    artist_name TEXT NOT NULL,
    event_name TEXT NOT NULL,
    venue_name TEXT,
    city TEXT,
    region TEXT,
    country_code TEXT,
    latitude REAL,
    longitude REAL,
    start_text TEXT,
    local_date TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'scheduled'
        CHECK (status IN ('scheduled', 'cancelled', 'rescheduled')),
    ticket_url TEXT,
    match_confidence TEXT NOT NULL CHECK (match_confidence IN ('mbid', 'name')),
    discovered_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (source, source_event_id, artist_mbid_lower)
) STRICT;

INSERT INTO catalog_live_event_feed_new (
    source, source_event_id, artist_mbid_lower, artist_name, event_name, venue_name,
    city, region, country_code, latitude, longitude, start_text, local_date, status,
    ticket_url, match_confidence, discovered_at, updated_at
)
SELECT source, source_event_id, artist_mbid_lower, artist_name, event_name, venue_name,
    city, region, country_code, latitude, longitude, start_text, local_date, status,
    ticket_url, match_confidence, discovered_at, updated_at
FROM catalog_live_event_feed;

DROP TABLE catalog_live_event_feed;
ALTER TABLE catalog_live_event_feed_new RENAME TO catalog_live_event_feed;

CREATE INDEX idx_catalog_live_event_feed_artist ON catalog_live_event_feed(artist_mbid_lower);
CREATE INDEX idx_catalog_live_event_feed_date ON catalog_live_event_feed(local_date);

PRAGMA user_version = 221;
