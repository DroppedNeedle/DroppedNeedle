-- Rating sharing: a person may share their track ratings across every
-- verified copy of a recording. Ratings stay materialized in
-- catalog_user_ratings, so every reader sees shared stars unchanged.
--
-- Invariant: shared = 1 only on a track row with a library_track_recordings
-- row, of a person with a catalog_rating_sharing row.

-- shared: written by rating sharing, not by an action on this file.
-- own_*: the direct rating sharing displaced, put back if the file stops
-- being that recording.
ALTER TABLE catalog_user_ratings ADD COLUMN shared INTEGER NOT NULL DEFAULT 0
    CHECK (shared IN (0, 1) AND (shared = 0 OR item_kind = 'track'));
ALTER TABLE catalog_user_ratings ADD COLUMN own_rating INTEGER
    CHECK (own_rating IS NULL OR (shared = 1 AND own_rating BETWEEN 1 AND 5));
ALTER TABLE catalog_user_ratings ADD COLUMN own_rated_at INTEGER
    CHECK ((own_rated_at IS NULL) = (own_rating IS NULL));

-- A row = this person shares ratings across copies. enabled_at keys the
-- backfill job, so a job from an earlier switch-on does nothing.
CREATE TABLE catalog_rating_sharing (
    user_id TEXT NOT NULL PRIMARY KEY REFERENCES auth_users(id) ON DELETE CASCADE,
    enabled_at INTEGER NOT NULL
) STRICT;

-- A sharing person's rating of a recording. Lives only under a sharing row
-- (turning sharing off drops these by FK) and outlives every copy, so a
-- later verified copy gets it back.
CREATE TABLE catalog_recording_ratings (
    user_id TEXT NOT NULL REFERENCES catalog_rating_sharing(user_id) ON DELETE CASCADE,
    recording_mbid TEXT NOT NULL
        CHECK (length(recording_mbid) = 36 AND recording_mbid = lower(recording_mbid)),
    rating INTEGER NOT NULL CHECK (rating BETWEEN 1 AND 5),
    rated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, recording_mbid)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_catalog_recording_ratings_recording
    ON catalog_recording_ratings(recording_mbid);

-- Share rule, once: put a recording rating on one copy, keeping a
-- displaced direct rating. Unchanged rows are not written.
CREATE VIEW catalog_user_ratings_share (user_id, local_track_id, rating, rated_at) AS
    SELECT NULL, NULL, NULL, NULL WHERE 0;
CREATE TRIGGER trg_user_ratings_share INSTEAD OF INSERT ON catalog_user_ratings_share
BEGIN
    INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at, shared)
    VALUES (NEW.user_id, 'track', NEW.local_track_id, NEW.rating, NEW.rated_at, 1)
    ON CONFLICT (user_id, item_kind, item_id) DO UPDATE SET
        own_rating   = CASE WHEN shared = 0 THEN rating   ELSE own_rating   END,
        own_rated_at = CASE WHEN shared = 0 THEN rated_at ELSE own_rated_at END,
        shared = 1, rating = excluded.rating, rated_at = excluded.rated_at
    WHERE rating IS NOT excluded.rating OR rated_at IS NOT excluded.rated_at;
END;

-- Unshare rule, once: a copy left its recording. Put back the direct
-- rating it displaced, else drop the shared-only row.
CREATE VIEW catalog_user_ratings_unshare (local_track_id) AS SELECT NULL WHERE 0;
CREATE TRIGGER trg_user_ratings_unshare INSTEAD OF INSERT ON catalog_user_ratings_unshare
BEGIN
    UPDATE catalog_user_ratings
       SET rating = own_rating, rated_at = own_rated_at, shared = 0,
           own_rating = NULL, own_rated_at = NULL
     WHERE item_kind = 'track' AND item_id = NEW.local_track_id
       AND shared = 1 AND own_rating IS NOT NULL;
    DELETE FROM catalog_user_ratings
     WHERE item_kind = 'track' AND item_id = NEW.local_track_id AND shared = 1;
END;

-- Converge rule, once: the most recently rated copy wins, a tie goes to
-- the higher rating. CROSS JOIN keeps the walk on the recording's copies
-- (a plain JOIN lets the planner walk every rating the person has).
CREATE VIEW catalog_recording_ratings_converge (user_id, recording_mbid) AS
    SELECT NULL, NULL WHERE 0;
CREATE TRIGGER trg_recording_ratings_converge
INSTEAD OF INSERT ON catalog_recording_ratings_converge
WHEN EXISTS (SELECT 1 FROM catalog_rating_sharing s WHERE s.user_id = NEW.user_id)
BEGIN
    INSERT INTO catalog_recording_ratings (user_id, recording_mbid, rating, rated_at)
    SELECT NEW.user_id, NEW.recording_mbid, r.rating, r.rated_at
      FROM library_track_recordings m
      CROSS JOIN catalog_user_ratings r
        ON r.user_id = NEW.user_id AND r.item_kind = 'track' AND r.item_id = m.local_track_id
     WHERE m.recording_mbid = NEW.recording_mbid
     ORDER BY r.rated_at DESC, r.rating DESC LIMIT 1
    ON CONFLICT (user_id, recording_mbid) DO UPDATE
       SET rating = excluded.rating, rated_at = excluded.rated_at
     WHERE (excluded.rated_at, excluded.rating)
         > (catalog_recording_ratings.rated_at, catalog_recording_ratings.rating);
END;

-- Fan-out: a recording rating reaches every verified copy.
CREATE TRIGGER trg_recording_ratings_insert AFTER INSERT ON catalog_recording_ratings
BEGIN
    INSERT INTO catalog_user_ratings_share (user_id, local_track_id, rating, rated_at)
    SELECT NEW.user_id, m.local_track_id, NEW.rating, NEW.rated_at
      FROM library_track_recordings m WHERE m.recording_mbid = NEW.recording_mbid;
END;
CREATE TRIGGER trg_recording_ratings_update
AFTER UPDATE OF rating, rated_at ON catalog_recording_ratings
WHEN OLD.rating IS NOT NEW.rating OR OLD.rated_at IS NOT NEW.rated_at
BEGIN
    INSERT INTO catalog_user_ratings_share (user_id, local_track_id, rating, rated_at)
    SELECT NEW.user_id, m.local_track_id, NEW.rating, NEW.rated_at
      FROM library_track_recordings m WHERE m.recording_mbid = NEW.recording_mbid;
END;

-- A copy became verified: converge the people who rated this file, then
-- give it every sharing person's recording rating.
CREATE TRIGGER trg_track_recordings_rating_insert AFTER INSERT ON library_track_recordings
BEGIN
    INSERT INTO catalog_recording_ratings_converge (user_id, recording_mbid)
    SELECT r.user_id, NEW.recording_mbid FROM catalog_user_ratings r
     WHERE r.item_kind = 'track' AND r.item_id = NEW.local_track_id;
    INSERT INTO catalog_user_ratings_share (user_id, local_track_id, rating, rated_at)
    SELECT rr.user_id, NEW.local_track_id, rr.rating, rr.rated_at
      FROM catalog_recording_ratings rr WHERE rr.recording_mbid = NEW.recording_mbid;
END;

-- Re-identified to another recording: put back, then join the new one.
CREATE TRIGGER trg_track_recordings_rating_update
AFTER UPDATE OF recording_mbid ON library_track_recordings
WHEN OLD.recording_mbid IS NOT NEW.recording_mbid
BEGIN
    INSERT INTO catalog_user_ratings_unshare (local_track_id) VALUES (NEW.local_track_id);
    INSERT INTO catalog_recording_ratings_converge (user_id, recording_mbid)
    SELECT r.user_id, NEW.recording_mbid FROM catalog_user_ratings r
     WHERE r.item_kind = 'track' AND r.item_id = NEW.local_track_id;
    INSERT INTO catalog_user_ratings_share (user_id, local_track_id, rating, rated_at)
    SELECT rr.user_id, NEW.local_track_id, rr.rating, rr.rated_at
      FROM catalog_recording_ratings rr WHERE rr.recording_mbid = NEW.recording_mbid;
END;

-- No longer verified (detach, undo, custom edition, other release, retired,
-- unplaced, forgotten).
CREATE TRIGGER trg_track_recordings_rating_delete AFTER DELETE ON library_track_recordings
WHEN EXISTS (SELECT 1 FROM catalog_user_ratings
              WHERE item_kind = 'track' AND item_id = OLD.local_track_id AND shared = 1)
BEGIN
    INSERT INTO catalog_user_ratings_unshare (local_track_id) VALUES (OLD.local_track_id);
END;

PRAGMA user_version = 223;
