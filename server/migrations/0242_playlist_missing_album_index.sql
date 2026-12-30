-- Partial index on unlinked playlist entries that already carry an album id,
-- ordered by position, so Spotify sync's album-covered follow-up pass reads
-- zero rows on caught-up playlists without sorting.
CREATE INDEX idx_catalog_playlist_tracks_missing_album
    ON catalog_playlist_tracks(playlist_id, position)
    WHERE library_file_id IS NULL AND source_type = '' AND album_id IS NOT NULL;

PRAGMA user_version = 242;
