-- Efficiency indexes: add 10 missing lookup/partial indexes for hot and
-- growing tables, and drop 9 strictly redundant indexes covered by a
-- primary key, UNIQUE constraint, or wider composite index.

CREATE INDEX IF NOT EXISTS idx_catalog_playlist_tracks_album_id
    ON catalog_playlist_tracks(album_id)
    WHERE album_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_library_publish_journal_open
    ON library_publish_journal(state, source_rel)
    WHERE state NOT IN ('cleaned', 'compensated', 'needs_attention');

CREATE INDEX IF NOT EXISTS idx_management_plan_bundle
    ON library_management_plan_items(job_id, bundle_ordinal, ordinal);

CREATE INDEX IF NOT EXISTS idx_durable_jobs_prune
    ON durable_jobs(kind, state, finished_at)
    WHERE finished_at IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_durable_jobs_active
    ON durable_jobs(state, kind)
    WHERE state <> 'done';

CREATE INDEX IF NOT EXISTS idx_download_tasks_search_job_id
    ON download_tasks(search_job_id)
    WHERE search_job_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_download_attempts_warnings
    ON download_attempts(task_id)
    WHERE state = 'needs_attention'
       OR (state IN ('cleanup_pending', 'workspace_removed') AND cleanup_failures >= 3);

CREATE INDEX IF NOT EXISTS idx_local_artists_converged_mbid
    ON local_artists(converged_mbid)
    WHERE converged_mbid IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_library_operation_jobs_recent
    ON library_operation_jobs(created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_auth_tokens_revoked
    ON auth_tokens(id)
    WHERE revoked = 1;

DROP INDEX IF EXISTS idx_local_albums_search;
DROP INDEX IF EXISTS idx_management_plan_cursor;
DROP INDEX IF EXISTS idx_management_baseline_track;
DROP INDEX IF EXISTS idx_management_metadata_lookup;
DROP INDEX IF EXISTS idx_download_tasks_user;
DROP INDEX IF EXISTS idx_quarantine_lookup;
DROP INDEX IF EXISTS idx_acquire_followed_artists_user;
DROP INDEX IF EXISTS idx_scan_failures_run;
DROP INDEX IF EXISTS idx_plugin_tick_state_plugin;

PRAGMA user_version = 186;
