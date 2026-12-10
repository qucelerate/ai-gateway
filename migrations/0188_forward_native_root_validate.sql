-- Validate 0186's lineage pairing without blocking reads or writes: VALIDATE
-- takes SHARE UPDATE EXCLUSIVE. Bounded wait; the runner retries 55P03.
SET LOCAL lock_timeout = '3s';
ALTER TABLE gateway.accounting_reservation VALIDATE CONSTRAINT accounting_native_root_complete;
