-- Identification no longer has a pause switch: nothing could set or clear it
-- any more, so an install paused before then never identified again. Its
-- one-row table goes with its index, and every queued job becomes
-- claimable.
DROP TABLE library_work_control;

PRAGMA user_version = 228;
