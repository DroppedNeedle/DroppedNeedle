ALTER TABLE catalog_smart_playlists ADD COLUMN definition TEXT
    CHECK (definition IS NULL OR json_valid(definition));

PRAGMA user_version = 217;
