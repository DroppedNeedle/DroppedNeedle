-- Unleash the Sound Engine: curated sound tags with covering Smart Playlist
-- lookup, serving/failed/backfill indexes on `library_sound_analyses`,
-- covering skip-learning index on `media_playback_events`, strictly private
-- Listening Clock Time-of-Day mixes (`catalog_time_mixes` and
-- `catalog_time_mix_tracks`), and per-user IANA timezone preference.

ALTER TABLE library_sound_analyses
    ADD COLUMN tags_indexed_version INTEGER NOT NULL DEFAULT 0
    CHECK (tags_indexed_version >= 0);

CREATE INDEX idx_library_sound_analyses_serving
    ON library_sound_analyses (analysis_version, outcome, local_track_id);

CREATE INDEX idx_library_sound_analyses_failed
    ON library_sound_analyses (analysis_version, analysed_at DESC, local_track_id)
    WHERE outcome <> 'analysed';

CREATE INDEX idx_library_sound_analyses_tags_due
    ON library_sound_analyses (analysis_version, tags_indexed_version, local_track_id)
    WHERE outcome = 'analysed';

CREATE TABLE library_track_sound_tags (
    local_track_id TEXT NOT NULL REFERENCES local_tracks(id) ON DELETE CASCADE,
    analysis_version INTEGER NOT NULL CHECK (analysis_version >= 1),
    tag_slug TEXT NOT NULL CHECK (tag_slug IN (
        'mellow', 'chill', 'ambient', 'sad', 'happy', 'party', 'dance',
        'experimental', 'acoustic', 'instrumental', 'guitar', 'electronic',
        'female_vocals', 'male_vocals'
    )),
    score INTEGER NOT NULL CHECK (score BETWEEN 0 AND 255),
    stat_revision TEXT NOT NULL,
    PRIMARY KEY (local_track_id, analysis_version, tag_slug)
) STRICT, WITHOUT ROWID;

CREATE INDEX idx_library_track_sound_tags_lookup
    ON library_track_sound_tags (analysis_version, tag_slug, local_track_id, stat_revision);

CREATE INDEX idx_media_playback_events_user_skip
    ON media_playback_events (
        user_id, ended_at, local_track_id, ended_by, client, listened_ms, duration_ms
    )
    WHERE local_track_id IS NOT NULL;

CREATE TABLE catalog_time_mixes (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    slot TEXT NOT NULL CHECK (slot IN ('morning', 'afternoon', 'evening', 'late_night')),
    day TEXT NOT NULL,
    timezone TEXT NOT NULL,
    built_at INTEGER NOT NULL,
    name TEXT NOT NULL,
    top_tags TEXT NOT NULL,
    track_count INTEGER NOT NULL CHECK (track_count >= 0),
    UNIQUE (user_id, slot)
) STRICT;

CREATE TABLE catalog_time_mix_tracks (
    mix_id TEXT NOT NULL REFERENCES catalog_time_mixes(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('history', 'sound')),
    local_track_id TEXT NOT NULL,
    title TEXT NOT NULL,
    artist_name TEXT NOT NULL,
    artist_mbid TEXT,
    album_title TEXT,
    release_group_mbid TEXT,
    PRIMARY KEY (mix_id, position)
) STRICT;

ALTER TABLE user_listening_prefs
    ADD COLUMN timezone TEXT
    CHECK (timezone IS NULL OR (length(timezone) BETWEEN 1 AND 64));

PRAGMA user_version = 244;
