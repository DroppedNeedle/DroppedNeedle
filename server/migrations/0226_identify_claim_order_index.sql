-- The identification claim takes the first due job of each live state in
-- priority, then age order. This index holds that order, so a claim stops
-- at the first due job instead of sorting the whole backlog.
DROP INDEX idx_identify_jobs_claim;
CREATE INDEX idx_identify_jobs_claim
    ON library_identify_jobs(state, priority, created_at, not_before_at);

PRAGMA user_version = 226;
