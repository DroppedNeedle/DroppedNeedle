-- Remember whether each person keeps the desktop sidebar expanded, alongside
-- their theme and custom CSS. Existing rows default to collapsed (0).

ALTER TABLE app_user_appearances
    ADD COLUMN sidebar_expanded INTEGER NOT NULL DEFAULT 0 CHECK (sidebar_expanded IN (0, 1));

PRAGMA user_version = 188;
