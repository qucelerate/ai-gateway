-- The MCP gateway, milestone 2 (Phase 15, D-044), step 1 of 2: a
-- reservation may hold an MCP tool call at the price an administrator set
-- per call, which settlement charges.
--
-- `calls` is the tool calls the reservation holds for (one, or none for
-- every other request) and `call_price_minor` what each costs, zero where
-- the tool is unpriced: such a call is still reserved and settled, at zero.
--
-- `accounting_reservation` only, the one busy table this migration locks
-- (see 0150). Constant defaults change only the catalog, however many
-- reservations there are. The price snapshot keeps no copy, as for the
-- per-image price (0163).
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_reservation
    ADD COLUMN calls INTEGER NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_calls_ck CHECK (calls BETWEEN 0 AND 1),
    ADD COLUMN call_price_minor BIGINT NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_call_price_ck CHECK (call_price_minor >= 0);

-- As in 0169, the call and its price immutable too; and an MCP tool
-- call's reservation may go from unknown to released, when the call's
-- record proves it was never sent.
CREATE OR REPLACE FUNCTION gateway.prevent_price_snapshot_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.organization_id IS DISTINCT FROM NEW.organization_id
       OR OLD.team_id IS DISTINCT FROM NEW.team_id
       OR OLD.service_account_id IS DISTINCT FROM NEW.service_account_id
       OR OLD.idempotency_key IS DISTINCT FROM NEW.idempotency_key
       OR OLD.fingerprint IS DISTINCT FROM NEW.fingerprint
       OR (OLD.reserved_minor IS DISTINCT FROM NEW.reserved_minor
           AND NOT (OLD.realtime_session_id IS NOT NULL
                    AND OLD.state IN ('reserved', 'claimed') AND NEW.state = OLD.state
                    AND NEW.reserved_minor > OLD.reserved_minor))
       OR OLD.expires_at IS DISTINCT FROM NEW.expires_at
       OR OLD.output_token_cap IS DISTINCT FROM NEW.output_token_cap
       OR OLD.input_price_minor IS DISTINCT FROM NEW.input_price_minor
       OR OLD.output_price_minor IS DISTINCT FROM NEW.output_price_minor
       OR OLD.cached_input_price_minor IS DISTINCT FROM NEW.cached_input_price_minor
       OR OLD.reasoning_price_minor IS DISTINCT FROM NEW.reasoning_price_minor
       OR OLD.other_price_minor IS DISTINCT FROM NEW.other_price_minor
       OR OLD.price_version IS DISTINCT FROM NEW.price_version
       OR OLD.pricing_confidence IS DISTINCT FROM NEW.pricing_confidence
       OR OLD.currency IS DISTINCT FROM NEW.currency
       OR OLD.deployment IS DISTINCT FROM NEW.deployment
       OR OLD.model IS DISTINCT FROM NEW.model
       OR OLD.trace_id IS DISTINCT FROM NEW.trace_id
       OR OLD.catalog_release_id IS DISTINCT FROM NEW.catalog_release_id
       OR OLD.catalog_deployment_id IS DISTINCT FROM NEW.catalog_deployment_id
       OR OLD.catalog_price_id IS DISTINCT FROM NEW.catalog_price_id
       OR OLD.catalog_digest IS DISTINCT FROM NEW.catalog_digest
       OR OLD.failover_of IS DISTINCT FROM NEW.failover_of
       OR OLD.attempt IS DISTINCT FROM NEW.attempt
       OR OLD.image_price_minor IS DISTINCT FROM NEW.image_price_minor
       OR OLD.images IS DISTINCT FROM NEW.images
       OR OLD.image_size IS DISTINCT FROM NEW.image_size
       OR OLD.image_quality IS DISTINCT FROM NEW.image_quality
       OR OLD.audio_input_price_minor IS DISTINCT FROM NEW.audio_input_price_minor
       OR OLD.audio_output_price_minor IS DISTINCT FROM NEW.audio_output_price_minor
       OR OLD.second_price_minor IS DISTINCT FROM NEW.second_price_minor
       OR OLD.character_price_minor IS DISTINCT FROM NEW.character_price_minor
       OR OLD.realtime_session_id IS DISTINCT FROM NEW.realtime_session_id
       OR OLD.realtime_response IS DISTINCT FROM NEW.realtime_response
       OR OLD.calls IS DISTINCT FROM NEW.calls
       OR OLD.call_price_minor IS DISTINCT FROM NEW.call_price_minor
    THEN RAISE EXCEPTION 'accounting reservation fields are immutable'; END IF;
    IF OLD.settlement_fingerprint IS NOT NULL
       AND OLD.settlement_fingerprint IS DISTINCT FROM NEW.settlement_fingerprint
    THEN RAISE EXCEPTION 'settlement fingerprint is immutable'; END IF;
    IF NOT ((OLD.state='reserved' AND NEW.state IN ('reserved','claimed','expired'))
        -- A claimed attempt the provider refused before any work is
        -- released when the request fails over to another deployment.
        OR (OLD.state='claimed' AND NEW.state IN ('claimed','unknown','settled','released'))
        OR (OLD.state='unknown' AND NEW.state IN ('unknown','settled'))
        -- An MCP tool call whose record proves it was never sent is
        -- released at nothing even after expiry made it unknown (D-044).
        OR (OLD.state='unknown' AND NEW.state='released' AND OLD.calls=1)
        OR (OLD.state IN ('settled','expired','released') AND NEW.state=OLD.state))
    THEN RAISE EXCEPTION 'invalid accounting reservation transition'; END IF;
    RETURN NEW;
END;
$$;

