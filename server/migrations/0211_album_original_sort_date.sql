-- Index the same normalized original date used by album views and Home.
ALTER TABLE local_albums ADD COLUMN release_sort_date TEXT GENERATED ALWAYS AS (
    CASE WHEN substr(trim(original_release_date), 1, 4) <> '0000' AND (
        trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]'
        OR trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]'
        OR trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]')
        THEN trim(original_release_date) WHEN year BETWEEN 1 AND 9999
        THEN printf('%04d', year) END
) VIRTUAL;

CREATE INDEX idx_local_albums_release_sort_newest
ON local_albums ((release_sort_date IS NULL), COALESCE(release_sort_date, '') DESC, created_at DESC, id DESC);

CREATE INDEX idx_local_albums_release_sort_oldest
ON local_albums ((release_sort_date IS NULL), COALESCE(release_sort_date, '') ASC, created_at ASC, id ASC);

PRAGMA user_version = 211;
