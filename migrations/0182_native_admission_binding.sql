SET LOCAL lock_timeout = '3s';
-- Nullable means legacy/unbound. Never backfill wire evidence from the HMAC.
ALTER TABLE gateway.end_user_admission_receipt
    ADD COLUMN native_binding_version SMALLINT,
    ADD COLUMN native_operation TEXT,
    ADD COLUMN native_issuer TEXT,
    ADD COLUMN native_api_key_id UUID,
    ADD COLUMN native_body_sha256 BYTEA,
    ADD COLUMN native_frame_sha256 BYTEA,
    ADD CONSTRAINT end_user_admission_receipt_native_ck CHECK (
        num_nonnulls(native_binding_version,native_operation,native_issuer,native_api_key_id,native_body_sha256,native_frame_sha256)=0 OR
        (num_nonnulls(native_binding_version,native_operation,native_issuer,native_api_key_id,native_body_sha256,native_frame_sha256)=6
         AND native_binding_version=1 AND native_operation='chat.stream'
         AND native_issuer ~ '^[a-z][a-z0-9-]{0,63}$'
         AND octet_length(native_body_sha256)=32 AND octet_length(native_frame_sha256)=32)
    );
