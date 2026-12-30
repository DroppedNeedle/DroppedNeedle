-- Songs people took out of their libraries until nobody had them, each with
-- when the store prune first found it so (unix seconds). A song someone has
-- again, that anything else keeps, or whose file leaves/returns to the
-- catalog leaves the table; one that stays past the retention goes to the
-- recycle bin.
CREATE TABLE acquire_unheld_songs (
    local_track_id TEXT PRIMARY KEY REFERENCES local_tracks(id) ON DELETE CASCADE,
    unheld_since INTEGER NOT NULL CHECK (unheld_since >= 0)
) STRICT, WITHOUT ROWID;

-- Indexed due-song selection (`WHERE unheld_since <= ?1 ORDER BY unheld_since, local_track_id`)
-- with zero TEMP B-TREE.
CREATE INDEX idx_acquire_unheld_songs_since
    ON acquire_unheld_songs(unheld_since, local_track_id);

-- Covering lookup of active share links referencing a track (`KEPT_SONGS`).
CREATE INDEX idx_compat_share_tracks_file
    ON compat_share_tracks(file_id, share_id);

-- Covering lookup of live Jam queues referencing a track (`KEPT_SONGS`).
CREATE INDEX idx_catalog_jam_songs_track
    ON catalog_jam_songs(track_id, jam_id);

-- Sparse covering index over explicitly removed track marks only (includes
-- changed_at so discovery groups by local_track_id with zero TEMP B-TREE
-- and detects between-tick re-add/re-remove clock resets).
CREATE INDEX idx_library_user_track_marks_removed
    ON library_user_track_marks(local_track_id, changed_at)
    WHERE state = 'removed';

-- Sparse covering index for v2-imported local playlist entries whose
-- library_file_id is NULL (`KEPT_SONGS`).
CREATE INDEX idx_catalog_playlist_tracks_local_source
    ON catalog_playlist_tracks(track_source_id, playlist_id)
    WHERE source_type = 'local' AND library_file_id IS NULL;

-- Reset a track's unheld clock atomically whenever its availability changes
-- (recycled to bin, removed, vanished, or restored via Put Back), so Put Back
-- never inherits a stale clock and gets a full grace period afresh.
CREATE TRIGGER trg_acquire_unheld_songs_availability
AFTER UPDATE OF availability ON local_tracks
WHEN OLD.availability IS NOT NEW.availability
BEGIN
    DELETE FROM acquire_unheld_songs WHERE local_track_id = NEW.id;
END;

PRAGMA user_version = 250;
