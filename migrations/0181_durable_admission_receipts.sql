-- Accepted decisions only. Independent of financial, identity and trace retention.
-- No foreign keys: deleting accounting/identity records cannot erase this binding.
CREATE TABLE gateway.end_user_admission_receipt (
    organization_id UUID NOT NULL,
    service_account_id UUID NOT NULL,
    idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) > 0 AND octet_length(idempotency_key) <= 255),
    receipt_version SMALLINT NOT NULL DEFAULT 1 CHECK (receipt_version = 1),
    reservation_id UUID NOT NULL,
    end_user_id UUID NOT NULL,
    -- Gateway-internal HMAC fingerprint, not an SDK wire-body or Radar intent SHA.
    request_fingerprint BYTEA NOT NULL CHECK (octet_length(request_fingerprint) = 32),
    expected_version BIGINT NOT NULL CHECK (expected_version BETWEEN 1 AND 9007199254740991),
    deadline_ms BIGINT NOT NULL CHECK (deadline_ms BETWEEN 1 AND 9007199254740991),
    accepted_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (organization_id, service_account_id, idempotency_key),
    UNIQUE (reservation_id)
);

CREATE FUNCTION gateway.retain_end_user_admission_receipt() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    RAISE EXCEPTION 'admission_receipt_immutable' USING ERRCODE = '23514';
END
$$;
CREATE TRIGGER end_user_admission_receipt_immutable
    BEFORE UPDATE OR DELETE ON gateway.end_user_admission_receipt
    FOR EACH ROW EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
CREATE TRIGGER end_user_admission_receipt_no_truncate
    BEFORE TRUNCATE ON gateway.end_user_admission_receipt
    FOR EACH STATEMENT EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
REVOKE ALL ON FUNCTION gateway.retain_end_user_admission_receipt() FROM PUBLIC;

-- Operational storage bounds, not subscription quotas. Capacity is never freed
-- by deleting acceptance evidence. No data-plane privileges on these tables.
CREATE TABLE gateway.admission_receipt_global_capacity (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    receipts BIGINT NOT NULL CHECK (receipts BETWEEN 0 AND 100000)
);
INSERT INTO gateway.admission_receipt_global_capacity VALUES (TRUE, 0);
CREATE TABLE gateway.admission_receipt_org_capacity (
    organization_id UUID PRIMARY KEY,
    receipts BIGINT NOT NULL CHECK (receipts BETWEEN 1 AND 10000)
);

CREATE FUNCTION gateway.guard_admission_receipt_global_capacity() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND pg_trigger_depth() = 2 THEN
        IF NEW.singleton IS NOT DISTINCT FROM OLD.singleton AND NEW.receipts = OLD.receipts + 1 THEN RETURN NEW; END IF;
    END IF;
    RAISE EXCEPTION 'admission_receipt_capacity_immutable' USING ERRCODE = '23514';
END
$$;
CREATE FUNCTION gateway.guard_admission_receipt_org_capacity() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF pg_trigger_depth() = 2 THEN
        IF TG_OP = 'INSERT' THEN
            IF NEW.receipts = 1 THEN RETURN NEW; END IF;
        ELSIF TG_OP = 'UPDATE' THEN
            IF NEW.organization_id = OLD.organization_id AND NEW.receipts = OLD.receipts + 1 THEN RETURN NEW; END IF;
        END IF;
    END IF;
    RAISE EXCEPTION 'admission_receipt_capacity_immutable' USING ERRCODE = '23514';
END
$$;
CREATE TRIGGER admission_receipt_global_capacity_guard BEFORE INSERT OR UPDATE OR DELETE
    ON gateway.admission_receipt_global_capacity FOR EACH ROW EXECUTE FUNCTION gateway.guard_admission_receipt_global_capacity();
CREATE TRIGGER admission_receipt_org_capacity_guard BEFORE INSERT OR UPDATE OR DELETE
    ON gateway.admission_receipt_org_capacity FOR EACH ROW EXECUTE FUNCTION gateway.guard_admission_receipt_org_capacity();
CREATE TRIGGER admission_receipt_global_capacity_no_truncate BEFORE TRUNCATE
    ON gateway.admission_receipt_global_capacity FOR EACH STATEMENT EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();
CREATE TRIGGER admission_receipt_org_capacity_no_truncate BEFORE TRUNCATE
    ON gateway.admission_receipt_org_capacity FOR EACH STATEMENT EXECUTE FUNCTION gateway.retain_end_user_admission_receipt();

CREATE FUNCTION gateway.bound_admission_receipt_capacity() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE global_count BIGINT; org_count BIGINT;
BEGIN
    -- The only new locks after budget/user admission: global then organization.
    -- The caller acquires no later resource locks, only its final clock check.
    SELECT receipts INTO global_count FROM gateway.admission_receipt_global_capacity WHERE singleton FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'admission_receipt_capacity_unavailable'; END IF;
    -- Do not create an organization counter when the global bound is reached.
    IF global_count >= 100000 THEN RAISE EXCEPTION 'admission_receipt_capacity'; END IF;
    SELECT receipts INTO org_count FROM gateway.admission_receipt_org_capacity WHERE organization_id = NEW.organization_id FOR UPDATE;
    IF FOUND THEN
        IF org_count > global_count THEN RAISE EXCEPTION 'admission_receipt_capacity_unavailable'; END IF;
        IF org_count >= 10000 THEN RAISE EXCEPTION 'admission_receipt_capacity'; END IF;
        UPDATE gateway.admission_receipt_org_capacity SET receipts = receipts + 1 WHERE organization_id = NEW.organization_id;
    ELSE
        IF EXISTS (SELECT 1 FROM gateway.end_user_admission_receipt WHERE organization_id = NEW.organization_id) THEN
            RAISE EXCEPTION 'admission_receipt_capacity_unavailable';
        END IF;
        INSERT INTO gateway.admission_receipt_org_capacity VALUES (NEW.organization_id, 1);
    END IF;
    UPDATE gateway.admission_receipt_global_capacity SET receipts = receipts + 1 WHERE singleton;
    RETURN NEW;
END
$$;
CREATE TRIGGER end_user_admission_receipt_capacity BEFORE INSERT
    ON gateway.end_user_admission_receipt FOR EACH ROW EXECUTE FUNCTION gateway.bound_admission_receipt_capacity();
REVOKE ALL ON FUNCTION gateway.guard_admission_receipt_global_capacity() FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.guard_admission_receipt_org_capacity() FROM PUBLIC;
REVOKE ALL ON FUNCTION gateway.bound_admission_receipt_capacity() FROM PUBLIC;
