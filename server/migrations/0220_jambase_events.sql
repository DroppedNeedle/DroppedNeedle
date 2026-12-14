-- JamBase joins the live-events sources. Every table keyed by source is
-- rebuilt to let 'jambase' through its CHECK. The resolutions and their ids
-- are staged in temp tables and the child dropped first, so dropping the
-- parent never cascades.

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
SELECT source, artist_mbid_lower, last_checked_at, last_status, last_error
FROM catalog_artist_event_checks;

DROP TABLE catalog_artist_event_checks;
ALTER TABLE catalog_artist_event_checks_new RENAME TO catalog_artist_event_checks;

CREATE TEMP TABLE _m0220_resolutions AS SELECT * FROM catalog_artist_event_resolutions;
CREATE TEMP TABLE _m0220_source_ids AS SELECT * FROM catalog_artist_event_source_ids;

DROP TABLE catalog_artist_event_source_ids;
DROP TABLE catalog_artist_event_resolutions;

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
SELECT source, artist_mbid_lower, match_basis, resolved_at FROM _m0220_resolutions;

INSERT INTO catalog_artist_event_source_ids (source, artist_mbid_lower, source_artist_id)
SELECT source, artist_mbid_lower, source_artist_id FROM _m0220_source_ids;

DROP TABLE _m0220_source_ids;
DROP TABLE _m0220_resolutions;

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

INSERT INTO catalog_live_event_feed_new
SELECT source, source_event_id, artist_mbid_lower, artist_name, event_name, venue_name,
    city, region, country_code, latitude, longitude, start_text, local_date, status,
    ticket_url, match_confidence, discovered_at, updated_at
FROM catalog_live_event_feed;

DROP TABLE catalog_live_event_feed;
ALTER TABLE catalog_live_event_feed_new RENAME TO catalog_live_event_feed;

CREATE INDEX idx_catalog_live_event_feed_artist ON catalog_live_event_feed(artist_mbid_lower);

CREATE INDEX idx_catalog_live_event_feed_date ON catalog_live_event_feed(local_date);

PRAGMA user_version = 220;
