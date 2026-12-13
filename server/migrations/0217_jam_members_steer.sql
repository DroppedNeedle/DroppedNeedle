-- Whether everyone with an account in the Jam may skip, seek and move songs. Guests never may.
ALTER TABLE catalog_jams ADD COLUMN members_steer INTEGER NOT NULL DEFAULT 0 CHECK (members_steer IN (0, 1));

PRAGMA user_version = 217;
