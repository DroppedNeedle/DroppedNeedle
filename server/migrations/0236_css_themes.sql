-- Each person's named snapshots of their custom CSS. A theme is their own:
-- it goes with their account, and two of theirs cannot share a folded name.

CREATE TABLE app_css_themes (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    name_folded TEXT NOT NULL,
    css TEXT NOT NULL CHECK (css <> ''),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    content_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX app_css_themes_by_user_name_folded
    ON app_css_themes (user_id, name_folded);

PRAGMA user_version = 236;
