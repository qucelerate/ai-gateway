-- no-transaction
-- The original-namespace index for 0186's guard, built concurrently so live
-- admission and settlement keep running. A single statement, as 0159.
CREATE INDEX CONCURRENTLY accounting_native_root_namespace ON gateway.accounting_reservation
 (organization_id, service_account_id, native_root_idempotency_key)
 WHERE native_root_idempotency_key IS NOT NULL
