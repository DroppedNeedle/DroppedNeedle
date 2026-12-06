-- Remember the scanned folder cover content hash each managed track was last
-- organized against, so a new or replaced folder cover asks Library
-- Management to re-check the album without invalidating already-managed
-- albums on upgrade.

ALTER TABLE library_track_management_state
    ADD COLUMN applied_folder_artwork_hash TEXT;

UPDATE library_track_management_state
SET applied_folder_artwork_hash = (
    SELECT w.content_hash
    FROM local_tracks t
    JOIN local_album_artwork w
      ON w.local_album_id = t.local_album_id
     AND w.source = 'folder'
    WHERE t.id = library_track_management_state.local_track_id
)
WHERE last_outcome IN ('succeeded', 'managed');

PRAGMA user_version = 206;
