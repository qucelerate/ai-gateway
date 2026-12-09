-- Retain financial/usage records and the service-account-scoped ID tombstone.
-- Revocation is irreversible through end-user plan writes.
ALTER TABLE gateway.end_user ADD COLUMN revoked_at TIMESTAMPTZ;
