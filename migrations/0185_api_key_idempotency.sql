-- Keys that generate a missing Idempotency-Key (D-048). The official OpenAI
-- SDKs never send the header, so a key may opt in to the gateway making one
-- (`auto-<uuid>`) when a request has none. A key the client sends is always
-- honored. Every existing key keeps `required`; the value is set when a key is
-- created and copied on rotation, never changed in place.
SET LOCAL lock_timeout = '3s';
ALTER TABLE gateway.api_key
    ADD COLUMN idempotency TEXT NOT NULL DEFAULT 'required',
    ADD CONSTRAINT api_key_idempotency_ck CHECK (idempotency IN ('required', 'generated'));

-- The admin audit snapshot of a key records its setting. The allowlists only
-- gain a value, so every recorded event still satisfies them.
ALTER TABLE gateway.audit_event
    DROP CONSTRAINT audit_event_before_metadata_ck,
    DROP CONSTRAINT audit_event_after_metadata_ck,
    ADD CONSTRAINT audit_event_before_metadata_ck CHECK (
        before_metadata IS NULL OR (
            jsonb_typeof(before_metadata) = 'object'
            AND (before_metadata - ARRAY[
                'status', 'enabled', 'role', 'scopes', 'expires_at',
                'public_prefix', 'version', 'idempotency'
            ]) = '{}'::JSONB
            AND NOT (before_metadata ?| ARRAY[
                'bearer', 'secret', 'digest', 'pepper', 'plaintext_key',
                'idempotency_key'
            ]::TEXT[])
        )
    ),
    ADD CONSTRAINT audit_event_after_metadata_ck CHECK (
        after_metadata IS NULL OR (
            jsonb_typeof(after_metadata) = 'object'
            AND (after_metadata - ARRAY[
                'status', 'enabled', 'role', 'scopes', 'expires_at',
                'public_prefix', 'version', 'idempotency'
            ]) = '{}'::JSONB
            AND NOT (after_metadata ?| ARRAY[
                'bearer', 'secret', 'digest', 'pepper', 'plaintext_key',
                'idempotency_key'
            ]::TEXT[])
        )
    );

-- No grant changes: the data plane's table-wide SELECT on gateway.api_key
-- (granted on every migrate) already covers the new column, which
-- verify_bearer_key reads.
