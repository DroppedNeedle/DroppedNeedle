-- A root's tracks by folder depth, then path. The scan's compilation
-- pre-pass reads the files directly in one folder (and the paths one folder
-- below it) by depth, so a root whose albums sit one folder deep, or a root
-- holding one wrapper folder, no longer reads every track of the root.
-- Statements reach the index only when they repeat its expression word for
-- word, as `(length(t.relative_path) - length(replace(t.relative_path, '/', '')))`
-- (see DEPTH_T in the scan's sql.rs). It replaces 0225's root-top index,
-- which only the old pre-pass read.
CREATE INDEX idx_local_tracks_root_depth
    ON local_tracks(root_id,
        (length(relative_path) - length(replace(relative_path, '/', ''))),
        relative_path);
DROP INDEX idx_local_tracks_root_top;

PRAGMA user_version = 227;
