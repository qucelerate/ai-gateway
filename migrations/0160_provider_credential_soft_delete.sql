-- Deleting a provider credential is soft: `deleted_at` hides the row from
-- lists, reads and provider resolution, and `deleted_by` records who
-- deleted it. The sealed secret is kept, and still re-sealed when the data
-- key changes; destroying our copy would never revoke the key with the
-- provider, which the admin is told to do. Setting the credential again
-- brings the row back with the new secret, as a rotation replaces one
-- (there is one row per organization and adapter instance key, whose id is
-- derived from both).
--
-- Every request that resolves a provider reads this table, so the ALTER
-- fails fast rather than queueing traffic behind its lock, and is tried
-- again (see operations.md, Rate limits).
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.provider_credential
    ADD COLUMN deleted_at TIMESTAMPTZ,
    ADD COLUMN deleted_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    ADD CONSTRAINT provider_credential_deleted_by_ck
        CHECK (deleted_by IS NULL OR deleted_at IS NOT NULL);
