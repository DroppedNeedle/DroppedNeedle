-- Drop the per-track holdings follow trigger and widen the album index so
-- statement-level album moves and merges read only the index.
--
-- Moving a track between albums now carries each person's `added` rows once
-- per (old_album, new_album) pair in library code (`holdings::follow_moved_albums`
-- for splits, resets, scan moves and undos; `holdings::follow_album` for merges),
-- enforced by source and schema gates over every `local_tracks.local_album_id`
-- writer.
DROP TRIGGER trg_library_user_albums_follow_tracks;

DROP INDEX idx_library_user_albums_album;
CREATE INDEX idx_library_user_albums_album
    ON library_user_albums(local_album_id, state, user_id, changed_at);

PRAGMA user_version = 230;
