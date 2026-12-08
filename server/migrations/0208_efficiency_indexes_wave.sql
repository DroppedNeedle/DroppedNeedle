-- Efficiency index wave: add 12 missing lookup/partial/covering indexes,
-- drop 8 unused or redundant indexes, and narrow idx_local_tracks_recording_lower
-- to a partial index on non-NULL embedded_recording_mbid values.

CREATE INDEX idx_local_albums_latest_release
    ON local_albums(year DESC, created_at DESC, id)
    WHERE retired_into_album_id IS NULL AND has_indexed_track = 1 AND year IS NOT NULL;

CREATE INDEX idx_download_tasks_activity
    ON download_tasks(user_id, status, cleared_at)
    WHERE status IN ('queued', 'downloading', 'processing')
       OR (status = 'failed' AND cleared_at IS NULL);

CREATE INDEX idx_download_tasks_ask
    ON download_tasks(
        user_id,
        download_type,
        COALESCE(recording_mbid, ''),
        release_group_mbid,
        created_at,
        origin
    );

CREATE INDEX idx_media_playback_events_ended_at
    ON media_playback_events(ended_at);

CREATE INDEX idx_play_history_rg_lower
    ON library_play_history(lower(release_group_mbid))
    WHERE release_group_mbid IS NOT NULL;

CREATE INDEX idx_library_publish_blob_refs_owner
    ON library_publish_blob_refs(owner_kind, owner_id);

CREATE INDEX idx_catalog_playlist_tracks_source_local
    ON catalog_playlist_tracks(track_source_id)
    WHERE source_type = 'local' AND track_source_id IS NOT NULL;

CREATE INDEX idx_acquire_new_release_feed_discovered
    ON acquire_new_release_feed(discovered_at);

CREATE INDEX idx_library_identification_attempts_completed
    ON library_identification_attempts(completed_at);

CREATE INDEX idx_download_quarantine_rg_lower
    ON download_quarantine(lower(release_group_mbid));

CREATE INDEX idx_compat_bookmarks_file
    ON compat_bookmarks(file_id);

CREATE INDEX idx_compat_play_queue_items_file
    ON compat_play_queue_items(file_id);

DROP INDEX IF EXISTS idx_local_tracks_path_hash;
DROP INDEX IF EXISTS idx_local_tracks_stat;
DROP INDEX IF EXISTS idx_local_tracks_tag;
DROP INDEX IF EXISTS idx_local_tracks_policy;
DROP INDEX IF EXISTS idx_local_artists_normalized;
DROP INDEX IF EXISTS idx_download_tasks_username;
DROP INDEX IF EXISTS idx_download_tasks_type;
DROP INDEX IF EXISTS idx_custom_edition_album;

DROP INDEX IF EXISTS idx_local_tracks_recording_lower;
CREATE INDEX idx_local_tracks_recording_lower
    ON local_tracks(lower(embedded_recording_mbid))
    WHERE embedded_recording_mbid IS NOT NULL;

PRAGMA user_version = 208;
