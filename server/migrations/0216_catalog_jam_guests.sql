-- A Jam's guests: people with no account, let in by the host's link and code.
-- The code is worked out with the data key from guest_door, a random number: none means the link is off.
ALTER TABLE catalog_jams ADD COLUMN guest_door TEXT;
-- Wrong codes given since guest_door was picked.
ALTER TABLE catalog_jams ADD COLUMN guest_misses INTEGER NOT NULL DEFAULT 0;
-- A person is an account or a guest, never both. A guest has the name they typed and the hash of their cookie.
ALTER TABLE catalog_jam_people ADD COLUMN guest_name TEXT CHECK ((guest_name IS NULL) = (user_id IS NOT NULL));
ALTER TABLE catalog_jam_people ADD COLUMN guest_token TEXT CHECK ((guest_token IS NULL) = (guest_name IS NULL));
CREATE UNIQUE INDEX idx_catalog_jam_people_guest_token ON catalog_jam_people (guest_token) WHERE guest_token IS NOT NULL;

PRAGMA user_version = 216;
