-- Keep how a person's album pages mark popular tracks on their appearance row.
ALTER TABLE app_user_appearances ADD COLUMN track_popularity_flames TEXT NOT NULL
    DEFAULT 'all' CHECK (track_popularity_flames IN ('off', 'standouts', 'all'));

PRAGMA user_version = 199;
