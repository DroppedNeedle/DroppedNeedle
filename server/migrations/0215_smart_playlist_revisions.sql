ALTER TABLE catalog_smart_playlists
    ADD COLUMN revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1);

PRAGMA user_version = 215;
