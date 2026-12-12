-- A guest's songs in a Jam. A guest joins through the Jam's guest link and
-- has no account, so their song names them by the link's guest id, with no
-- foreign key (a guest goes with their link), and keeps the name they gave.
ALTER TABLE media_jam_items ADD COLUMN guest_id INTEGER;
ALTER TABLE media_jam_items ADD COLUMN guest_name TEXT;

PRAGMA user_version = 217;
