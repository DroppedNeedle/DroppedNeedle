-- Whether a person's music apps list their saved smart playlists, read-only. On unless they turn it off.
ALTER TABLE compat_user_settings ADD COLUMN include_smart_playlists INTEGER NOT NULL DEFAULT 1 CHECK (include_smart_playlists IN (0, 1));

PRAGMA user_version = 235;
