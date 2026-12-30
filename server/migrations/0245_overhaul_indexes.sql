-- Overhaul index batch: add 11 narrow/partial indexes and drop 6 dead or
-- shadowed indexes (+5 net).

-- Download tasks: lowered release group, recent landed, unsettled shown,
-- shown settled (covering id), and upgrade history.
CREATE INDEX idx_download_tasks_rgmbid_lower
    ON download_tasks(lower(release_group_mbid))
    WHERE release_group_mbid != '';
DROP INDEX idx_download_activity_landed;
CREATE INDEX idx_download_tasks_landed_recent
    ON download_tasks(COALESCE(completed_at, updated_at) DESC, release_group_mbid, user_id)
    WHERE status IN ('completed', 'partial') AND release_group_mbid != '';
CREATE INDEX idx_download_tasks_unsettled_shown
    ON download_tasks(completed_at ASC, created_at ASC, user_id, status)
    WHERE cleared_at IS NULL AND status IN ('failed', 'partial');
CREATE INDEX idx_download_tasks_shown_settled
    ON download_tasks(user_id, status, id)
    WHERE cleared_at IS NULL AND status IN ('completed', 'cancelled', 'partial', 'failed');
CREATE INDEX idx_download_tasks_upgrade_created
    ON download_tasks(created_at DESC)
    WHERE origin = 'upgrade';

-- Radio and Daily Mix embedded artist MBID lookups.
CREATE INDEX idx_local_tracks_embedded_artist_lower
    ON local_tracks(lower(embedded_artist_mbid))
    WHERE embedded_artist_mbid IS NOT NULL;
CREATE INDEX idx_local_tracks_embedded_album_artist_lower
    ON local_tracks(lower(embedded_album_artist_mbid))
    WHERE embedded_album_artist_mbid IS NOT NULL;

-- Finished identification jobs cursor.
CREATE INDEX idx_identify_jobs_finished_updated
    ON library_identify_jobs(updated_at, id)
    WHERE state IN ('succeeded', 'failed', 'attention');

-- Publish import-source range, publish-operations retention, and playlist local cover clear.
CREATE INDEX idx_library_publish_journal_import_source
    ON library_publish_journal(source_rel, source_sha256)
    WHERE source_sha256 IS NOT NULL
      AND state IN ('committed', 'cleanup_pending', 'cleaned');
CREATE INDEX idx_library_publish_operations_created
    ON library_publish_operations(created_at);
CREATE INDEX idx_catalog_playlist_tracks_local_cover
    ON catalog_playlist_tracks(cover_url)
    WHERE cover_url IS NOT NULL
      AND substr(cover_url, 1, 23) = '/api/v3/library/albums/';

-- Drop 5 dead or shadowed raw-MBID indexes covered by active _lower twins.
DROP INDEX idx_local_track_identity_release_track;
DROP INDEX idx_local_track_identity_recording;
DROP INDEX idx_local_tracks_recording;
DROP INDEX idx_local_album_identity_release;
DROP INDEX idx_local_album_identity_rg;

PRAGMA user_version = 245;
