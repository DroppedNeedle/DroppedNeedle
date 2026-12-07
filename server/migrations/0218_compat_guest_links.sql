-- Guest links: a share that opens a Jam to people without an account. It
-- holds no songs. It names its Jam, which takes it along when it ends, one
-- link a Jam, and the 6-digit code a guest gives to join, with how many
-- wrong codes were given.
ALTER TABLE compat_shares ADD COLUMN jam_id TEXT REFERENCES media_jams(id) ON DELETE CASCADE;
ALTER TABLE compat_shares ADD COLUMN passcode TEXT;
ALTER TABLE compat_shares ADD COLUMN missed_codes INTEGER NOT NULL DEFAULT 0;

CREATE UNIQUE INDEX idx_compat_shares_jam_id ON compat_shares (jam_id);

-- The guests who joined through a guest link. A guest is known by the
-- cookie their browser was given, of which only the hash is kept, and goes
-- with the link.
CREATE TABLE compat_share_guests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    share_id INTEGER NOT NULL REFERENCES compat_shares(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_compat_share_guests_share_id ON compat_share_guests (share_id);

PRAGMA user_version = 218;
