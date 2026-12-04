-- Keep the red flame switch and cutoff on the person's appearance row.
ALTER TABLE app_user_appearances ADD COLUMN red_flames_enabled INTEGER
    NOT NULL DEFAULT 1 CHECK (red_flames_enabled IN (0, 1));
ALTER TABLE app_user_appearances ADD COLUMN red_flame_min_listeners INTEGER
    NOT NULL DEFAULT 10000 CHECK (red_flame_min_listeners BETWEEN 1 AND 4294967295);

PRAGMA user_version = 197;
