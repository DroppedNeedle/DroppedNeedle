-- Remember whether each person counts imported ListenBrainz listens in Your
-- year. Existing rows default to off (0).

ALTER TABLE user_listening_prefs
    ADD COLUMN year_review_include_listens INTEGER NOT NULL DEFAULT 0
    CHECK (year_review_include_listens IN (0, 1));

PRAGMA user_version = 196;
