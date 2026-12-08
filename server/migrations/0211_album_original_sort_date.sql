-- Index the normalized original release date used by album views, Decades, and Home.
ALTER TABLE local_albums ADD COLUMN release_sort_date TEXT GENERATED ALWAYS AS (
    CASE
        WHEN substr(trim(original_release_date), 1, 4) <> '0000'
             AND trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]'
             AND substr(trim(original_release_date), 6, 2) BETWEEN '01' AND '12'
             AND substr(trim(original_release_date), 9, 2) BETWEEN '01' AND '31'
            THEN trim(original_release_date)
        WHEN substr(trim(original_release_date), 1, 4) <> '0000'
             AND trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]'
             AND substr(trim(original_release_date), 6, 2) BETWEEN '01' AND '12'
            THEN trim(original_release_date)
        WHEN substr(trim(original_release_date), 1, 4) <> '0000'
             AND (
                 trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]'
                 OR trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]'
                 OR trim(original_release_date) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'
             )
            THEN substr(trim(original_release_date), 1, 4)
        WHEN year BETWEEN 1 AND 9999
            THEN printf('%04d', year)
    END
) VIRTUAL;

DROP INDEX IF EXISTS idx_local_albums_latest_release;

CREATE INDEX idx_local_albums_release_sort_newest
ON local_albums (COALESCE(release_sort_date, '') DESC, created_at DESC, id DESC);

CREATE INDEX idx_local_albums_release_sort_oldest
ON local_albums (COALESCE(release_sort_date, '~') ASC, created_at ASC, id ASC);

PRAGMA user_version = 211;
