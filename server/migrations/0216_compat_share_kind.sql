-- What a share was made from: one song, album or playlist, so its page and
-- its link preview can show that thing. A share of songs picked in an app,
-- and every share made before, has none.
ALTER TABLE compat_shares ADD COLUMN kind TEXT CHECK (kind IN ('track', 'album', 'playlist'));

PRAGMA user_version = 216;
