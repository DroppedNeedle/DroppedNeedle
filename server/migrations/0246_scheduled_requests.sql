-- Additive release-day hold date (YYYY-MM-DD, UTC) on request_history.
-- Rows with scheduled_for IS NOT NULL and status = 'queued' wait until
-- release day (00:00 UTC) without consuming quota or firing downloads.
ALTER TABLE request_history ADD COLUMN scheduled_for TEXT
    CHECK (scheduled_for IS NULL OR (length(scheduled_for) = 10
           AND substr(scheduled_for, 5, 1) = '-' AND substr(scheduled_for, 8, 1) = '-'));

CREATE INDEX idx_request_history_scheduled
    ON request_history(scheduled_for, requested_at, musicbrainz_id_lower)
    WHERE scheduled_for IS NOT NULL AND status = 'queued' AND download_task_id IS NULL;

PRAGMA user_version = 246;
