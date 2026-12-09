-- A promotion belongs to one generation of an exact-track request. The
-- writer allocates its FIFO position once, even when several listeners join.
ALTER TABLE request_history ADD COLUMN direct_order INTEGER;
CREATE UNIQUE INDEX idx_request_history_direct_order ON request_history(direct_order)
    WHERE direct_order IS NOT NULL;

PRAGMA user_version = 213;
