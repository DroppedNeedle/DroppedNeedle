-- Each person's own folders for playlists, and where they placed each
-- playlist. A folder sits at the top or in another of that person's
-- folders. A placement files one playlist in one folder, or at the top
-- when `folder_id` is NULL: one per person, playlist and folder, as
-- OpenSubsonic's draft has it; the web UI keeps one. A playlist placed
-- nowhere shows at the top. `sort_order` is the person's order among a
-- parent's items, as given. Folders and placements go with the person,
-- placements with the playlist and the folder.

CREATE TABLE catalog_playlist_folders (
    id         TEXT    NOT NULL PRIMARY KEY,
    user_id    TEXT    NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    parent_id  TEXT    REFERENCES catalog_playlist_folders(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    sort_order INTEGER,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_catalog_playlist_folders_user ON catalog_playlist_folders(user_id);
CREATE INDEX idx_catalog_playlist_folders_parent ON catalog_playlist_folders(parent_id);

CREATE TABLE catalog_playlist_placements (
    user_id     TEXT    NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    playlist_id TEXT    NOT NULL REFERENCES catalog_playlists(id) ON DELETE CASCADE,
    folder_id   TEXT    REFERENCES catalog_playlist_folders(id) ON DELETE CASCADE,
    sort_order  INTEGER,
    placed_at   INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX idx_catalog_playlist_placements_unique
    ON catalog_playlist_placements(user_id, playlist_id, COALESCE(folder_id, ''));
CREATE INDEX idx_catalog_playlist_placements_playlist
    ON catalog_playlist_placements(playlist_id);
CREATE INDEX idx_catalog_playlist_placements_folder
    ON catalog_playlist_placements(folder_id);

PRAGMA user_version = 197;
