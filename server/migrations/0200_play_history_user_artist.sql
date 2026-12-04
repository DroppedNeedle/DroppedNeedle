-- Index one listener's plays filed under an artist, for the artist list's
-- order by the caller's plays and its play figures.
CREATE INDEX idx_play_history_user_artist
    ON library_play_history(user_id, local_artist_id, played_at)
    WHERE local_artist_id IS NOT NULL;

PRAGMA user_version = 200;
