-- Sharing and admin moderation for CSS themes. A theme stays private until
-- its owner shares it; an admin can disable a shared theme without touching
-- anyone's current CSS. Phase 1 rows carry over as private, not disabled.

ALTER TABLE app_css_themes
    ADD COLUMN visibility TEXT NOT NULL DEFAULT 'private'
    CHECK (visibility IN ('private', 'shared'));

ALTER TABLE app_css_themes ADD COLUMN disabled_at INTEGER;

CREATE INDEX app_css_themes_shared
    ON app_css_themes (name_folded, id)
    WHERE visibility = 'shared';

PRAGMA user_version = 237;
