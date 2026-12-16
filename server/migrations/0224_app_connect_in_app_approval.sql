-- An App Connect device session approved from another signed-in device of
-- the same app records its approver's session id so it can never approve
-- further devices and revoking the approver revokes its children.
ALTER TABLE auth_tokens ADD COLUMN approved_by TEXT
    CHECK (approved_by IS NULL OR (app_connect_key IS NOT NULL AND approved_by <> id));

CREATE INDEX idx_auth_tokens_approved_by ON auth_tokens(user_id, approved_by)
    WHERE approved_by IS NOT NULL AND revoked = 0;

PRAGMA user_version = 224;
