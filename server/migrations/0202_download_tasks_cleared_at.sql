-- Clear on Downloads > History hides a task instead of deleting it: the row
-- stays for what reads it as memory (copies a landing turned down, the
-- storage quota, the upgrade sweep's spacing, the retry pass's newest task
-- per ask). cleared_at is when it was hidden, in milliseconds; NULL is
-- shown.
ALTER TABLE download_tasks ADD COLUMN cleared_at INTEGER;

-- The Downloads list reads shown tasks newest first, without walking the
-- hidden ones.
CREATE INDEX idx_download_tasks_shown ON download_tasks(created_at DESC)
    WHERE cleared_at IS NULL;

-- Hiding or showing a task changes what the Downloads page lists, as a
-- delete did, so open pages refetch.
CREATE TRIGGER download_activity_task_cleared
AFTER UPDATE OF cleared_at ON download_tasks
WHEN OLD.cleared_at IS NOT NEW.cleared_at
BEGIN
    UPDATE download_activity_global_revision SET revision = revision + 1 WHERE singleton = 1;
    INSERT INTO download_activity_user_revisions (user_id, revision) VALUES (NEW.user_id, 1)
    ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1;
END;

PRAGMA user_version = 202;
