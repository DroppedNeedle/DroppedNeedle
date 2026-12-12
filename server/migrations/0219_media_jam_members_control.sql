-- Whether a Jam's members may skip its songs and move them, as its host
-- does. Off until the host turns it on.
ALTER TABLE media_jams ADD COLUMN members_control INTEGER NOT NULL DEFAULT 0
    CHECK (members_control IN (0, 1));

PRAGMA user_version = 219;
