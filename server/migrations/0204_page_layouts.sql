-- Per-user customizable page layouts and the shared admin house layout.
-- Both tables are owned by [app].
--
-- Semantics:
--   * No row in app_page_layouts means the user inherits the built-in default
--     (when personalization.mode = 'allow') or the shared house layout
--     (when personalization.mode = 'house_default').
--   * When personalization.mode = 'force', every viewer sees the shared house
--     layout read-only; existing app_page_layouts rows stay untouched so
--     switching back to 'allow' or 'house_default' restores them immediately.

CREATE TABLE app_page_layouts (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    page TEXT NOT NULL CHECK (page IN ('home')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    document_json TEXT NOT NULL CHECK (json_valid(document_json) AND octet_length(document_json) <= 65536),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, page)
) STRICT;

CREATE TABLE app_shared_page_layouts (
    page TEXT PRIMARY KEY CHECK (page IN ('home')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    document_json TEXT NOT NULL CHECK (json_valid(document_json) AND octet_length(document_json) <= 65536),
    updated_at INTEGER NOT NULL,
    updated_by_user_id TEXT REFERENCES auth_users(id) ON DELETE SET NULL
) STRICT;

-- Required by foreign-key index coverage (partial index leaving out NULLs).
-- app_page_layouts(user_id, page) PK already indexes user_id as its leading column.
CREATE INDEX idx_app_shared_page_layouts_updated_by
    ON app_shared_page_layouts(updated_by_user_id)
    WHERE updated_by_user_id IS NOT NULL;

-- One-time seed from legacy app_section_prefs (page = 'home').
--
-- Covers all 18 legacy Home keys:
--   * 4 board entry cards + 13 Page::Home shelves in default Home order.
--   * year_in_review_card -> top-level boolean show_year_in_review (never in hidden).
--
-- Only users who switched off at least one known Home key receive a personal
-- row; untouched users stay rowless so house_default applies cleanly.
WITH home_defaults(ord, key, width, rows) AS (
    VALUES
        ( 1, 'your_music_card',       'three_quarter', NULL),
        ( 2, 'import_card',           'quarter',       NULL),
        ( 3, 'now_playing_card',      'full',          NULL),
        ( 4, 'popular_albums',        'full',          NULL),
        ( 5, 'trending_artists',      'full',          NULL),
        ( 6, 'discover_preview_card', 'full',          NULL),
        ( 7, 'weekly_exploration',    'full',          NULL),
        ( 8, 'your_top_albums',       'full',          NULL),
        ( 9, 'recently_played',       'full',          NULL),
        (10, 'recently_added',        'full',          NULL),
        (11, 'new_from_your_artists', 'full',          NULL),
        (12, 'genre_list',            'full',          2),
        (13, 'favorite_artists',      'full',          NULL),
        (14, 'library_artists',       'full',          NULL),
        (15, 'library_albums',        'full',          NULL),
        (16, 'latest_releases',       'full',          NULL),
        (17, 'anniversaries',         'full',          NULL)
),
known_home_keys(key) AS (
    SELECT key FROM home_defaults
    UNION ALL
    SELECT 'year_in_review_card'
),
users_with_home_overrides(user_id, max_updated_at) AS (
    SELECT p.user_id, MAX(p.updated_at)
    FROM app_section_prefs p
    INNER JOIN auth_users u ON u.id = p.user_id
    INNER JOIN known_home_keys k ON k.key = p.section_key
    WHERE p.page = 'home' AND p.enabled = 0
    GROUP BY p.user_id
)
INSERT INTO app_page_layouts (user_id, page, revision, document_json, updated_at)
SELECT
    u.user_id,
    'home',
    1,
    json_object(
        'version', 1,
        'show_year_in_review',
            json(CASE WHEN EXISTS (
                SELECT 1
                FROM app_section_prefs y
                WHERE y.user_id = u.user_id
                  AND y.page = 'home'
                  AND y.section_key = 'year_in_review_card'
                  AND y.enabled = 0
            ) THEN 'false' ELSE 'true' END),
        'items',
            json(COALESCE((
                SELECT json_group_array(
                    json(CASE WHEN d.rows IS NOT NULL THEN
                        json_object(
                            'id', 'bi_' || d.key,
                            'kind', 'builtin',
                            'widget', d.key,
                            'width', d.width,
                            'rows', d.rows
                        )
                    ELSE
                        json_object(
                            'id', 'bi_' || d.key,
                            'kind', 'builtin',
                            'widget', d.key,
                            'width', d.width
                        )
                    END)
                    ORDER BY d.ord
                )
                FROM home_defaults d
                WHERE NOT EXISTS (
                    SELECT 1
                    FROM app_section_prefs p
                    WHERE p.user_id = u.user_id
                      AND p.page = 'home'
                      AND p.section_key = d.key
                      AND p.enabled = 0
                )
            ), '[]')),
        'hidden',
            json(COALESCE((
                SELECT json_group_array(d.key ORDER BY d.ord)
                FROM home_defaults d
                WHERE EXISTS (
                    SELECT 1
                    FROM app_section_prefs p
                    WHERE p.user_id = u.user_id
                      AND p.page = 'home'
                      AND p.section_key = d.key
                      AND p.enabled = 0
                )
            ), '[]'))
    ),
    u.max_updated_at
FROM users_with_home_overrides u;

-- Remove migrated Home rows from app_section_prefs; Discover and Sidebar stay intact.
DELETE FROM app_section_prefs WHERE page = 'home';

PRAGMA user_version = 204;
