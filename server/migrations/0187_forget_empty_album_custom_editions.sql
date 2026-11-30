-- Allow forgetting an empty album that previously had a custom edition sealed.
-- UPDATE immutability triggers remain in place; forget_album_in_tx refuses if
-- any surviving album's custom edition manifest still references its tracks.
DROP TRIGGER IF EXISTS trg_custom_edition_manifest_immutable_delete;
DROP TRIGGER IF EXISTS trg_custom_edition_tracks_immutable_delete;

PRAGMA user_version = 187;
