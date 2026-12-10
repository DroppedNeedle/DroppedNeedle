-- When a person first asked for a song (ms from the server clock). Its
-- downloads go ahead of everything else waiting to start. Later asks,
-- retries and relinks keep the first mark; it resets only when the
-- request is asked anew.
ALTER TABLE request_history ADD COLUMN direct_at INTEGER;

PRAGMA user_version = 213;
