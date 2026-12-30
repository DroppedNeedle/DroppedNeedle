-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Mastering Lab v2 schema additions:
-- 1. Persisted 68-band spectral profiles on library_loudness_measurements and
--    acquire_held_files, plus stored plr_db for SQL Smart Playlist filtering.
-- 2. library_audio_health_dismissals for per-track / per-album admin
--    dismissals (known lo-fi / accepted master) and timestamped playback
--    failure clears.
-- 3. Sparse and covering indexes for upsampled hi-res Audio Health, smart
--    playback failure recovery checks, and Mastering Smart Playlist rules.
-- 4. Widen catalog_smart_playlists.sort to include dynamic_range.

CREATE TEMP TABLE mastering_lab_v2_guard_keys (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO mastering_lab_v2_guard_keys
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE mastering_lab_v2_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO mastering_lab_v2_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 248;

CREATE TEMP TABLE mastering_lab_v2_orphans (child TEXT, child_rowid INTEGER, parent TEXT);
INSERT INTO mastering_lab_v2_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX mastering_lab_v2_orphans_key
    ON mastering_lab_v2_orphans (child, child_rowid, parent);

ALTER TABLE library_loudness_measurements ADD COLUMN spectral_profile BLOB
    CHECK (spectral_profile IS NULL OR (outcome = 'measured' AND length(spectral_profile) <= 68));
ALTER TABLE library_loudness_measurements ADD COLUMN plr_db REAL
    CHECK (plr_db IS NULL OR (outcome = 'measured' AND plr_db >= -12.0 AND plr_db <= 100.0));

ALTER TABLE acquire_held_files ADD COLUMN spectral_profile BLOB
    CHECK (spectral_profile IS NULL OR length(spectral_profile) <= 68);

CREATE TABLE library_audio_health_dismissals (
    id INTEGER PRIMARY KEY,
    local_track_id TEXT REFERENCES local_tracks(id) ON DELETE CASCADE,
    local_album_id TEXT REFERENCES local_albums(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (category IN (
        'suspect_transcode', 'padded_bit_depth', 'upsampled_hires', 'playback_failed'
    )),
    dismissed_at INTEGER NOT NULL,
    CHECK (
        (local_track_id IS NOT NULL AND local_album_id IS NULL)
        OR (local_track_id IS NULL AND local_album_id IS NOT NULL)
    )
) STRICT;

CREATE UNIQUE INDEX idx_audio_health_dismissals_track
    ON library_audio_health_dismissals(local_track_id, category)
    WHERE local_track_id IS NOT NULL;

CREATE UNIQUE INDEX idx_audio_health_dismissals_album
    ON library_audio_health_dismissals(local_album_id, category)
    WHERE local_album_id IS NOT NULL;

CREATE INDEX idx_loudness_issues_upsampled
    ON library_loudness_measurements(measured_at DESC, local_track_id DESC, stat_revision)
    WHERE transcode_verdict = 'upsampled_hires';

CREATE INDEX idx_loudness_dr
    ON library_loudness_measurements(dr_score, local_track_id, stat_revision, measure_version, outcome)
    WHERE measure_version >= 3 AND outcome = 'measured' AND dr_score IS NOT NULL;

CREATE INDEX idx_loudness_lra
    ON library_loudness_measurements(lra_lu, local_track_id, stat_revision, measure_version, outcome)
    WHERE measure_version >= 3 AND outcome = 'measured' AND lra_lu IS NOT NULL;

CREATE INDEX idx_loudness_true_peak
    ON library_loudness_measurements(true_peak_dbtp, local_track_id, stat_revision, measure_version, outcome)
    WHERE measure_version >= 3 AND outcome = 'measured' AND true_peak_dbtp IS NOT NULL;

CREATE INDEX idx_loudness_plr
    ON library_loudness_measurements(plr_db, local_track_id, stat_revision, measure_version, outcome)
    WHERE measure_version >= 3 AND outcome = 'measured' AND plr_db IS NOT NULL;

CREATE INDEX idx_local_tracks_non_indexed
    ON local_tracks(id)
    WHERE availability != 'indexed';

CREATE INDEX idx_media_playback_events_finished_track
    ON media_playback_events(local_track_id, ended_at DESC)
    WHERE ended_by = 'finished' AND local_track_id IS NOT NULL;

CREATE TABLE catalog_smart_playlists_new (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    rules_json TEXT NOT NULL CHECK (json_valid(rules_json)),
    sort TEXT NOT NULL DEFAULT 'title'
        CHECK (sort IN ('title', 'date_added', 'artist', 'album',
                        'random', 'play_count', 'rating', 'last_played',
                        'dynamic_range')),
    sort_order TEXT NOT NULL DEFAULT 'asc'
        CHECK (sort_order IN ('asc', 'desc')),
    item_limit INTEGER
        CHECK (item_limit IS NULL OR item_limit BETWEEN 1 AND 10000)
) STRICT;

INSERT INTO catalog_smart_playlists_new
    (rowid, id, user_id, name, revision, rules_json, sort, sort_order, item_limit)
SELECT rowid, id, user_id, name, revision, rules_json, sort, sort_order, item_limit
FROM catalog_smart_playlists;

DROP TABLE catalog_smart_playlists;
ALTER TABLE catalog_smart_playlists_new RENAME TO catalog_smart_playlists;

CREATE INDEX idx_catalog_smart_playlists_owner
    ON catalog_smart_playlists(user_id, name COLLATE NOCASE, id);

CREATE TEMP TABLE mastering_lab_v2_guard_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO mastering_lab_v2_guard_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM mastering_lab_v2_orphans saved
        WHERE saved.child = now.child AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent)
);

DROP TABLE mastering_lab_v2_guard_keys;
DROP TABLE mastering_lab_v2_guard_version;
DROP TABLE mastering_lab_v2_orphans;
DROP TABLE mastering_lab_v2_guard_orphans;

PRAGMA user_version = 248;

COMMIT;

PRAGMA foreign_keys=ON;
