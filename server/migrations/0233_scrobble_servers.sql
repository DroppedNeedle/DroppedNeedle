-- ListenBrainz-compatible scrobble servers an admin lists (Koito, Maloja,
-- and the like), each person's link to them, and counted plays waiting to
-- reach each link. Written only by media/src/scrobblers/; never read by
-- catalog, Discover or history.
CREATE TABLE media_scrobblers (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 64),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 48),
    base_url TEXT NOT NULL CHECK (octet_length(base_url) BETWEEN 8 AND 2048
        AND (base_url LIKE 'http://%' OR base_url LIKE 'https://%')),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX media_scrobblers_name ON media_scrobblers (name COLLATE NOCASE);

CREATE TABLE media_scrobbler_links (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    scrobbler_id TEXT NOT NULL REFERENCES media_scrobblers(id) ON DELETE CASCADE,
    token_sealed TEXT CHECK (token_sealed IS NULL OR octet_length(token_sealed) BETWEEN 1 AND 4096),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    confirmed INTEGER NOT NULL DEFAULT 0 CHECK (confirmed IN (0, 1)),
    last_sent_at INTEGER,
    problem TEXT CHECK (problem IN ('token_refused', 'token_unreadable', 'address_changed',
        'address_wrong', 'unreachable', 'rate_limited', 'page_answer', 'listen_refused')),
    problem_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, scrobbler_id),
    CHECK ((problem IS NULL) = (problem_at IS NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX media_scrobbler_links_scrobbler ON media_scrobbler_links (scrobbler_id);

CREATE TABLE media_scrobbler_sends (
    user_id TEXT NOT NULL,
    scrobbler_id TEXT NOT NULL,
    played_at INTEGER NOT NULL,
    play_id TEXT NOT NULL CHECK (length(play_id) BETWEEN 1 AND 64),
    PRIMARY KEY (user_id, scrobbler_id, played_at, play_id),
    FOREIGN KEY (user_id, scrobbler_id)
        REFERENCES media_scrobbler_links (user_id, scrobbler_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

PRAGMA user_version = 233;
