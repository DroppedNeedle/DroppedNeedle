-- Add a covering index for expired metadata snapshot pruning by
-- (provider, entity_kind, expires_at, payload_sha256) and drop the unused
-- (expires_at, id) index.

CREATE INDEX IF NOT EXISTS idx_management_metadata_provider_kind_expiry
    ON library_management_metadata_snapshots(provider, entity_kind, expires_at, payload_sha256);

DROP INDEX IF EXISTS idx_management_metadata_expiry;

PRAGMA user_version = 189;
