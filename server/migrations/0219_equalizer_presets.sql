-- One bounded preset list per account. A revision check covers reordering,
-- adding and removing presets in the same save.
CREATE TABLE media_equalizer_presets (
    user_id TEXT PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    revision TEXT NOT NULL,
    presets TEXT NOT NULL CHECK (json_type(presets) = 'array' AND json_array_length(presets) <= 32)
) STRICT;

PRAGMA user_version = 219;
