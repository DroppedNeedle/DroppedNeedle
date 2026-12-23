-- Store probed audio properties on held files so people can judge quality
-- before importing or discarding, without reading files from disk on list loads.
ALTER TABLE acquire_held_files ADD COLUMN sample_rate INTEGER;
ALTER TABLE acquire_held_files ADD COLUMN bit_depth INTEGER;
ALTER TABLE acquire_held_files ADD COLUMN bit_rate INTEGER;

PRAGMA user_version = 239;
