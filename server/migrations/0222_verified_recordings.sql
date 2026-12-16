-- Verified recordings: which tracks are a MusicBrainz recording on proof,
-- kept by triggers so readers join one table and never recompute the rule.
-- Also an index for playlist entries that name a recording but no file.

-- A download's track rows never stored the release they were placed on.
-- Rows an import placed on a release track of an accepted album take the
-- album's release, so the rule below can see them.
UPDATE local_track_external_identities AS ti
SET release_mbid = ae.release_mbid
FROM local_tracks t
JOIN local_albums a ON a.id = t.local_album_id
JOIN local_album_external_identities ae
  ON ae.local_album_id = t.local_album_id AND ae.provider = 'musicbrainz'
WHERE t.id = ti.local_track_id
  AND ti.provider = 'musicbrainz'
  AND ti.decision_source = 'automatic'
  AND trim(COALESCE(ti.release_mbid, '')) = ''
  AND trim(COALESCE(ti.release_track_mbid, '')) <> ''
  AND a.retired_into_album_id IS NULL
  AND trim(COALESCE(ae.release_mbid, '')) <> ''
  AND NOT EXISTS (SELECT 1 FROM library_album_match_state s
                  WHERE s.local_album_id = t.local_album_id)
  AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active c
                  WHERE c.local_album_id = t.local_album_id);

-- A track whose recording is verified: an accepted MusicBrainz match on a
-- live album, and the track placed on that same release with a release
-- track and a well-formed recording. File tags never count. Kept by the
-- trg_track_recordings_* triggers only. Availability is not part of the
-- rule (a root outage writes nothing): readers that list or warn about
-- playable copies add t.availability = 'indexed'.
CREATE TABLE library_track_recordings (
    local_track_id TEXT NOT NULL PRIMARY KEY
        REFERENCES local_tracks(id) ON DELETE CASCADE,
    recording_mbid TEXT NOT NULL
        CHECK (length(recording_mbid) = 36 AND recording_mbid = lower(recording_mbid))
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_library_track_recordings_recording
    ON library_track_recordings(recording_mbid);

-- The rule, once. The accepted tier is spelled as accepted!() in
-- library/src/identity/sql.rs; the upgrade test keeps the two equal.
CREATE VIEW library_track_recordings_rule (local_track_id, local_album_id, recording_mbid) AS
SELECT ti.local_track_id, t.local_album_id, lower(ti.recording_mbid)
FROM local_track_external_identities ti
JOIN local_tracks t ON t.id = ti.local_track_id
JOIN local_albums a ON a.id = t.local_album_id
JOIN local_album_external_identities ae
  ON ae.local_album_id = t.local_album_id AND ae.provider = 'musicbrainz'
WHERE ti.provider = 'musicbrainz'
  AND lower(ti.recording_mbid) GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
  AND trim(COALESCE(ti.release_track_mbid, '')) <> ''
  AND trim(COALESCE(ae.release_mbid, '')) <> ''
  AND lower(trim(COALESCE(ti.release_mbid, ''))) = lower(trim(COALESCE(ae.release_mbid, '')))
  AND a.retired_into_album_id IS NULL
  AND NOT EXISTS (SELECT 1 FROM library_album_match_state s
                  WHERE s.local_album_id = t.local_album_id)
  AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active c
                  WHERE c.local_album_id = t.local_album_id);

INSERT INTO library_track_recordings (local_track_id, recording_mbid)
SELECT local_track_id, recording_mbid FROM library_track_recordings_rule;

-- Inserting (track, NULL) recomputes one track, (NULL, album) every track
-- of one album. Unchanged rows are not written.
CREATE VIEW library_track_recordings_refresh (local_track_id, local_album_id) AS
    SELECT NULL, NULL WHERE 0;
CREATE TRIGGER trg_track_recordings_refresh
INSTEAD OF INSERT ON library_track_recordings_refresh
BEGIN
    DELETE FROM library_track_recordings
    WHERE NEW.local_track_id IS NOT NULL AND local_track_id = NEW.local_track_id
      AND NOT EXISTS (SELECT 1 FROM library_track_recordings_rule r
                      WHERE r.local_track_id = NEW.local_track_id);
    INSERT INTO library_track_recordings (local_track_id, recording_mbid)
    SELECT r.local_track_id, r.recording_mbid FROM library_track_recordings_rule r
    WHERE NEW.local_track_id IS NOT NULL AND r.local_track_id = NEW.local_track_id
    ON CONFLICT (local_track_id) DO UPDATE SET recording_mbid = excluded.recording_mbid
    WHERE library_track_recordings.recording_mbid IS NOT excluded.recording_mbid;
    DELETE FROM library_track_recordings
    WHERE NEW.local_album_id IS NOT NULL
      AND local_track_id IN (SELECT t.id FROM local_tracks t
                             WHERE t.local_album_id = NEW.local_album_id)
      AND NOT EXISTS (SELECT 1 FROM library_track_recordings_rule r
                      WHERE r.local_track_id = library_track_recordings.local_track_id);
    INSERT INTO library_track_recordings (local_track_id, recording_mbid)
    SELECT r.local_track_id, r.recording_mbid FROM library_track_recordings_rule r
    WHERE NEW.local_album_id IS NOT NULL AND r.local_album_id = NEW.local_album_id
    ON CONFLICT (local_track_id) DO UPDATE SET recording_mbid = excluded.recording_mbid
    WHERE library_track_recordings.recording_mbid IS NOT excluded.recording_mbid;
END;

-- Track identity rows.
CREATE TRIGGER trg_track_recordings_track_identity_insert
AFTER INSERT ON local_track_external_identities
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NEW.local_track_id, NULL);
END;

CREATE TRIGGER trg_track_recordings_track_identity_update
AFTER UPDATE OF local_track_id, provider, recording_mbid, release_mbid, release_track_mbid
ON local_track_external_identities
WHEN OLD.local_track_id IS NOT NEW.local_track_id
  OR OLD.provider IS NOT NEW.provider
  OR OLD.recording_mbid IS NOT NEW.recording_mbid
  OR OLD.release_mbid IS NOT NEW.release_mbid
  OR OLD.release_track_mbid IS NOT NEW.release_track_mbid
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (OLD.local_track_id, NULL);
    INSERT INTO library_track_recordings_refresh
    SELECT NEW.local_track_id, NULL WHERE NEW.local_track_id IS NOT OLD.local_track_id;
END;

CREATE TRIGGER trg_track_recordings_track_identity_delete
AFTER DELETE ON local_track_external_identities
WHEN EXISTS (SELECT 1 FROM library_track_recordings m
             WHERE m.local_track_id = OLD.local_track_id)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (OLD.local_track_id, NULL);
END;

-- A track moved to another album.
CREATE TRIGGER trg_track_recordings_track_move
AFTER UPDATE OF local_album_id ON local_tracks
WHEN OLD.local_album_id IS NOT NEW.local_album_id
  AND EXISTS (SELECT 1 FROM local_track_external_identities ti
              WHERE ti.local_track_id = NEW.id)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NEW.id, NULL);
END;

-- An album retired or brought back.
CREATE TRIGGER trg_track_recordings_album_retire
AFTER UPDATE OF retired_into_album_id ON local_albums
WHEN (OLD.retired_into_album_id IS NULL) IS NOT (NEW.retired_into_album_id IS NULL)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.id);
END;

-- Album identity rows.
CREATE TRIGGER trg_track_recordings_album_identity_insert
AFTER INSERT ON local_album_external_identities
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.local_album_id);
END;

CREATE TRIGGER trg_track_recordings_album_identity_update
AFTER UPDATE OF local_album_id, provider, release_mbid ON local_album_external_identities
WHEN OLD.local_album_id IS NOT NEW.local_album_id
  OR OLD.provider IS NOT NEW.provider
  OR OLD.release_mbid IS NOT NEW.release_mbid
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
    INSERT INTO library_track_recordings_refresh
    SELECT NULL, NEW.local_album_id WHERE NEW.local_album_id IS NOT OLD.local_album_id;
END;

CREATE TRIGGER trg_track_recordings_album_identity_delete
AFTER DELETE ON local_album_external_identities
WHEN EXISTS (SELECT 1 FROM local_tracks t
             JOIN library_track_recordings m ON m.local_track_id = t.id
             WHERE t.local_album_id = OLD.local_album_id)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
END;

-- Match flags: any flag takes an album out of the accepted tier.
CREATE TRIGGER trg_track_recordings_flag_insert
AFTER INSERT ON library_album_match_state
WHEN EXISTS (SELECT 1 FROM local_tracks t
             JOIN library_track_recordings m ON m.local_track_id = t.id
             WHERE t.local_album_id = NEW.local_album_id)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.local_album_id);
END;

CREATE TRIGGER trg_track_recordings_flag_delete
AFTER DELETE ON library_album_match_state
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
END;

CREATE TRIGGER trg_track_recordings_flag_move
AFTER UPDATE OF local_album_id ON library_album_match_state
WHEN OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.local_album_id);
END;

-- Custom editions: an active one takes an album out of the accepted tier.
CREATE TRIGGER trg_track_recordings_custom_insert
AFTER INSERT ON library_custom_edition_active
WHEN EXISTS (SELECT 1 FROM local_tracks t
             JOIN library_track_recordings m ON m.local_track_id = t.id
             WHERE t.local_album_id = NEW.local_album_id)
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.local_album_id);
END;

CREATE TRIGGER trg_track_recordings_custom_delete
AFTER DELETE ON library_custom_edition_active
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
END;

-- No writer moves an active custom edition today; kept so a future one
-- cannot drift the map.
CREATE TRIGGER trg_track_recordings_custom_move
AFTER UPDATE OF local_album_id ON library_custom_edition_active
WHEN OLD.local_album_id IS NOT NEW.local_album_id
BEGIN
    INSERT INTO library_track_recordings_refresh VALUES (NULL, OLD.local_album_id);
    INSERT INTO library_track_recordings_refresh VALUES (NULL, NEW.local_album_id);
END;

-- Playlist entries that name a recording but no file, for the
-- add-to-playlist check.
CREATE INDEX idx_catalog_playlist_tracks_unlinked_recording
    ON catalog_playlist_tracks(lower(recording_mbid))
    WHERE library_file_id IS NULL AND recording_mbid IS NOT NULL;

PRAGMA user_version = 222;
