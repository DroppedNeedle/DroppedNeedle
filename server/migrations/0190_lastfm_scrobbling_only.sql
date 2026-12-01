-- Last.fm is scrobbling, Now Playing, and account linking only.
--
-- Remove Last.fm read/discovery schema surface while preserving every user's
-- scrobbling connection (`user_connections`), scrobbling preferences,
-- historical `local_track_genres`, and past Weekly Set evidence:
--
-- 1. `user_listening_prefs`: drop `primary_music_source`.
-- 2. `catalog_artist_neighbours`: drop `'lastfm'` rows and narrow `source` CHECK.
-- 3. `catalog_fact_fetches`: drop `'lastfm'` rows, narrow `source` CHECK, and
--    recreate both indexes.
-- 4. `catalog_discover_candidate_paths`: drop `named_by_lastfm`, drop `'lastfm'`
--    rows, narrow `source` CHECK, and prune orphaned `catalog_discover_candidates`.
-- 5. `catalog_cached_pages`: drop `lastfm` (keeping `source` and `listenbrainz`)
--    and leave empty so saved Discover/Home payloads rebuild cleanly.
-- 6. `catalog_discover_tunings`: remove `'not_this_source'` tunings for `'lastfm'`.
--
-- Nothing references any rebuilt table, so one transaction does.

CREATE TABLE user_listening_prefs_new (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    scrobble_to_lastfm INTEGER NOT NULL DEFAULT 0 CHECK (scrobble_to_lastfm IN (0, 1)),
    scrobble_to_listenbrainz INTEGER NOT NULL DEFAULT 0
        CHECK (scrobble_to_listenbrainz IN (0, 1)),
    navidrome_handles_external_scrobbles INTEGER NOT NULL DEFAULT 1
        CHECK (navidrome_handles_external_scrobbles IN (0, 1)),
    now_playing_visibility TEXT NOT NULL DEFAULT 'full'
        CHECK (now_playing_visibility IN ('full', 'track_hidden', 'offline')),
    updated_at INTEGER NOT NULL,
    auto_request_personal_mix INTEGER NOT NULL DEFAULT 0
        CHECK (auto_request_personal_mix IN (0, 1))
) STRICT;

INSERT INTO user_listening_prefs_new
    (rowid, user_id, scrobble_to_lastfm, scrobble_to_listenbrainz,
     navidrome_handles_external_scrobbles, now_playing_visibility,
     updated_at, auto_request_personal_mix)
SELECT rowid, user_id, scrobble_to_lastfm, scrobble_to_listenbrainz,
    navidrome_handles_external_scrobbles, now_playing_visibility,
    updated_at, auto_request_personal_mix
FROM user_listening_prefs;

DROP TABLE user_listening_prefs;

ALTER TABLE user_listening_prefs_new RENAME TO user_listening_prefs;

CREATE TABLE catalog_artist_neighbours_new (
    artist_mbid TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('listenbrainz_labs')),
    rank INTEGER NOT NULL CHECK (rank >= 0),
    neighbour_mbid TEXT NOT NULL,
    neighbour_name TEXT,
    score REAL NOT NULL,
    PRIMARY KEY (artist_mbid, source, rank)
) STRICT;

INSERT INTO catalog_artist_neighbours_new
    (rowid, artist_mbid, source, rank, neighbour_mbid, neighbour_name, score)
SELECT rowid, artist_mbid, source, rank, neighbour_mbid, neighbour_name, score
FROM catalog_artist_neighbours
WHERE source != 'lastfm';

DROP TABLE catalog_artist_neighbours;

ALTER TABLE catalog_artist_neighbours_new RENAME TO catalog_artist_neighbours;

CREATE TABLE catalog_fact_fetches_new (
    artist_mbid TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('neighbours', 'listeners', 'albums', 'album_counts', 'band_links')),
    source TEXT NOT NULL
        CHECK (source IN ('listenbrainz_labs', 'listenbrainz', 'musicbrainz')),
    outcome TEXT CHECK (outcome IN ('found', 'none', 'failed')),
    fetched_at INTEGER,
    failing_since_at INTEGER,
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    due_at INTEGER NOT NULL,
    wanted_at INTEGER,
    want_order INTEGER CHECK (want_order BETWEEN 0 AND 2),
    read_at INTEGER NOT NULL,
    PRIMARY KEY (artist_mbid, kind, source)
) STRICT;

INSERT INTO catalog_fact_fetches_new
    (rowid, artist_mbid, kind, source, outcome, fetched_at, failing_since_at, failures,
     due_at, wanted_at, want_order, read_at)
SELECT rowid, artist_mbid, kind, source, outcome, fetched_at, failing_since_at, failures,
    due_at, wanted_at, want_order, read_at
FROM catalog_fact_fetches
WHERE source != 'lastfm';

DROP TABLE catalog_fact_fetches;

ALTER TABLE catalog_fact_fetches_new RENAME TO catalog_fact_fetches;

CREATE INDEX catalog_fact_fetches_due ON catalog_fact_fetches (due_at);
CREATE INDEX catalog_fact_fetches_read ON catalog_fact_fetches (read_at);

CREATE TABLE catalog_discover_candidate_paths_new (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    release_group_mbid_lower TEXT NOT NULL,
    path_no INTEGER NOT NULL CHECK (path_no >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('seed', 'source', 'library', 'fresh', 'fact')),
    source TEXT NOT NULL
        CHECK (source IN ('listenbrainz_labs', 'listenbrainz', 'musicbrainz', 'library')),
    fetched_at INTEGER,
    artist_mbid TEXT,
    artist_name TEXT,
    artist_plays INTEGER CHECK (artist_plays >= 0),
    artist_weight REAL,
    artist_albums_owned INTEGER CHECK (artist_albums_owned >= 0),
    link_strength REAL,
    link_rank INTEGER CHECK (link_rank >= 1),
    link_of INTEGER CHECK (link_of >= 1),
    named_by_labs INTEGER NOT NULL CHECK (named_by_labs IN (0, 1)),
    known_credit_mbid TEXT,
    link_closest_new INTEGER NOT NULL DEFAULT 0 CHECK (link_closest_new IN (0, 1)),
    fact_role TEXT CHECK (fact_role IN ('member', 'band', 'other_name', 'shared_member')),
    via_mbid TEXT,
    via_name TEXT,
    fact_artist_name TEXT,
    CHECK ((via_mbid IS NULL) = (via_name IS NULL)),
    PRIMARY KEY (user_id, release_group_mbid_lower, path_no),
    FOREIGN KEY (user_id, release_group_mbid_lower)
        REFERENCES catalog_discover_candidates (user_id, release_group_mbid_lower)
        ON DELETE CASCADE
) STRICT;

INSERT INTO catalog_discover_candidate_paths_new
    (rowid, user_id, release_group_mbid_lower, path_no, kind, source, fetched_at,
     artist_mbid, artist_name, artist_plays, artist_weight, artist_albums_owned,
     link_strength, link_rank, link_of, named_by_labs, known_credit_mbid,
     link_closest_new, fact_role, via_mbid, via_name, fact_artist_name)
SELECT rowid, user_id, release_group_mbid_lower, path_no, kind, source, fetched_at,
    artist_mbid, artist_name, artist_plays, artist_weight, artist_albums_owned,
    link_strength, link_rank, link_of, named_by_labs, known_credit_mbid,
    link_closest_new, fact_role, via_mbid, via_name, fact_artist_name
FROM catalog_discover_candidate_paths
WHERE source != 'lastfm';

DROP TABLE catalog_discover_candidate_paths;

ALTER TABLE catalog_discover_candidate_paths_new RENAME TO catalog_discover_candidate_paths;

DELETE FROM catalog_discover_candidates
WHERE NOT EXISTS (
    SELECT 1 FROM catalog_discover_candidate_paths p
    WHERE p.user_id = catalog_discover_candidates.user_id
      AND p.release_group_mbid_lower = catalog_discover_candidates.release_group_mbid_lower
);

CREATE TABLE catalog_cached_pages_new (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    page TEXT NOT NULL CHECK (page IN ('discover', 'home')),
    source TEXT NOT NULL,
    listenbrainz INTEGER NOT NULL CHECK (listenbrainz IN (0, 1)),
    payload BLOB NOT NULL,
    built_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, page)
) STRICT;

DROP TABLE catalog_cached_pages;

ALTER TABLE catalog_cached_pages_new RENAME TO catalog_cached_pages;

DELETE FROM catalog_discover_tunings
WHERE kind = 'not_this_source' AND target = 'lastfm';

PRAGMA user_version = 190;
