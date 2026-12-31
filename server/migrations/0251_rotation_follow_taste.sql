-- Lists on rotation can follow a person's taste: Never played, Lossless,
-- Long ones and the decade list put the songs by the artists Discover
-- counts as theirs, and the artists close to them, first.
--
-- `follow_taste` is the person's switch, on until they turn it off. No row
-- is on, as `enabled` is.

ALTER TABLE catalog_rotation_prefs ADD COLUMN follow_taste INTEGER NOT NULL DEFAULT 1
    CHECK (follow_taste IN (0, 1));

PRAGMA user_version = 251;
