-- Two lookups made inside scan window writes, kept to an index so they
-- never outlast a write's time budget on a large library:
-- the day's backlog looks, counted by creation time instead of reading
-- every identification job (a window with a stuck album and the
-- look-again write count them);
-- a root's tracks at most one folder deep, read for a window with a file
-- at a root's top level. The WHERE term must stay the exact text
-- DIRECTORY_TRACKS_ROOT uses, or the planner cannot use the index.
CREATE INDEX idx_identify_jobs_historical_created
    ON library_identify_jobs(created_at) WHERE kind = 'historical';

CREATE INDEX idx_local_tracks_root_top
    ON local_tracks(root_id, relative_path)
    WHERE instr(substr(relative_path, instr(relative_path, '/') + 1), '/') = 0;

PRAGMA user_version = 225;
