-- Audio (D-038), step 2 of 3: a reservation records the audio prices it was
-- held at (audio input and output tokens, seconds, characters), which
-- settlement charges and the catalog provenance check verifies.
--
-- `accounting_reservation` only, the one busy table this migration locks
-- (see 0150). Constant defaults change only the catalog, however many
-- reservations there are. The price snapshot keeps no copy, as for the
-- per-image price (0163).
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.accounting_reservation
    ADD COLUMN audio_input_price_minor BIGINT NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_audio_input_price_ck
        CHECK (audio_input_price_minor >= 0),
    ADD COLUMN audio_output_price_minor BIGINT NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_audio_output_price_ck
        CHECK (audio_output_price_minor >= 0),
    ADD COLUMN second_price_minor BIGINT NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_second_price_ck CHECK (second_price_minor >= 0),
    ADD COLUMN character_price_minor BIGINT NOT NULL DEFAULT 0
        CONSTRAINT accounting_reservation_character_price_ck CHECK (character_price_minor >= 0);

-- As in 0163, the audio prices immutable too.
CREATE OR REPLACE FUNCTION gateway.prevent_price_snapshot_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.organization_id IS DISTINCT FROM NEW.organization_id
       OR OLD.team_id IS DISTINCT FROM NEW.team_id
       OR OLD.service_account_id IS DISTINCT FROM NEW.service_account_id
       OR OLD.idempotency_key IS DISTINCT FROM NEW.idempotency_key
       OR OLD.fingerprint IS DISTINCT FROM NEW.fingerprint
       OR OLD.reserved_minor IS DISTINCT FROM NEW.reserved_minor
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
    THEN RAISE EXCEPTION 'accounting reservation fields are immutable'; END IF;
    IF OLD.settlement_fingerprint IS NOT NULL
       AND OLD.settlement_fingerprint IS DISTINCT FROM NEW.settlement_fingerprint
    THEN RAISE EXCEPTION 'settlement fingerprint is immutable'; END IF;
    IF NOT ((OLD.state='reserved' AND NEW.state IN ('reserved','claimed','expired'))
        -- A claimed attempt the provider refused before any work is
        -- released when the request fails over to another deployment.
        OR (OLD.state='claimed' AND NEW.state IN ('claimed','unknown','settled','released'))
        OR (OLD.state='unknown' AND NEW.state IN ('unknown','settled'))
        OR (OLD.state IN ('settled','expired','released') AND NEW.state=OLD.state))
    THEN RAISE EXCEPTION 'invalid accounting reservation transition'; END IF;
    RETURN NEW;
END;
$$;

-- As in 0163, with the audio prices checked too.
CREATE OR REPLACE FUNCTION gateway.validate_accounting_reservation_catalog_provenance()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    expected_digest BYTEA;
    expected_deployment_id UUID;
    expected_price_id UUID;
    expected_deployment TEXT;
    expected_model TEXT;
    expected_operation TEXT;
    expected_family TEXT;
    expected_source TEXT;
    expected_source_version TEXT;
    expected_confidence TEXT;
    expected_currency CHAR(3);
    expected_input BIGINT;
    expected_output BIGINT;
    expected_cached_input BIGINT;
    expected_reasoning BIGINT;
    expected_other BIGINT;
    expected_image_prices JSONB;
    expected_image BIGINT;
    expected_audio_input BIGINT;
    expected_audio_output BIGINT;
    expected_second BIGINT;
    expected_character BIGINT;
    override_row gateway.catalog_price_override;
BEGIN
    IF NEW.catalog_release_id IS NULL THEN
        RETURN NEW;
    END IF;

    SELECT cr.digest, r.deployment_id, r.price_id, d.name, d.model,
           r.operation, p.family, pr.source, pr.source_version,
           pr.confidence, pr.currency, pr.input_minor_per_token,
           pr.output_minor_per_token, pr.cached_input_minor_per_token,
           pr.reasoning_minor_per_token, pr.other_minor_per_token, pr.image_prices,
           pr.audio_input_minor_per_token, pr.audio_output_minor_per_token,
           pr.minor_per_second, pr.minor_per_character
      INTO expected_digest, expected_deployment_id, expected_price_id,
           expected_deployment, expected_model, expected_operation,
           expected_family, expected_source, expected_source_version,
           expected_confidence, expected_currency, expected_input,
           expected_output, expected_cached_input, expected_reasoning,
           expected_other, expected_image_prices, expected_audio_input,
           expected_audio_output, expected_second, expected_character
      FROM gateway.catalog_route r
      JOIN gateway.catalog_release cr
        ON cr.organization_id = r.organization_id
       AND cr.id = r.release_id
      JOIN gateway.catalog_deployment d
        ON d.organization_id = r.organization_id
       AND d.release_id = r.release_id
       AND d.id = r.deployment_id
      JOIN gateway.catalog_provider_account p
        ON p.organization_id = d.organization_id
       AND p.release_id = d.release_id
       AND p.id = d.provider_account_id
       AND p.adapter_instance_key = d.adapter_instance_key
      JOIN gateway.catalog_price pr
        ON pr.organization_id = r.organization_id
       AND pr.release_id = r.release_id
       AND pr.id = r.price_id
      WHERE r.organization_id = NEW.organization_id
        AND r.release_id = NEW.catalog_release_id
        AND r.id = NEW.catalog_route_id;

    -- The per-image price (D-037) is the catalog's for the reservation's size
    -- and quality; none where the deployment is priced by tokens. A size and
    -- quality it does not price matches nothing, and overrides never replace
    -- per-image prices.
    IF expected_image_prices IS NULL THEN
        expected_image := 0;
    ELSE
        SELECT (e ->> 'minor_per_image')::BIGINT INTO expected_image
          FROM jsonb_array_elements(expected_image_prices) e
         WHERE e ->> 'size' = NEW.image_size AND e ->> 'quality' = NEW.image_quality
         LIMIT 1;
        IF NEW.catalog_price_override_id IS NOT NULL THEN
            RAISE EXCEPTION 'catalog reservation provenance does not match catalog rows';
        END IF;
    END IF;

    -- The audio prices (D-038) are the catalog's; overrides never replace a
    -- price that has one.
    IF NEW.catalog_price_override_id IS NOT NULL
       AND (expected_audio_input <> 0 OR expected_audio_output <> 0
            OR expected_second <> 0 OR expected_character <> 0) THEN
        RAISE EXCEPTION 'catalog reservation provenance does not match catalog rows';
    END IF;

    IF NEW.catalog_price_override_id IS NOT NULL THEN
        override_row := gateway.catalog_price_override_for(
            NEW.organization_id, NEW.catalog_price_override_id, expected_deployment,
            expected_operation, expected_family);
        IF override_row.id IS NULL THEN
            RAISE EXCEPTION 'catalog reservation provenance does not match catalog rows';
        END IF;
        expected_source := 'override';
        expected_source_version := override_row.version;
        expected_confidence := override_row.confidence;
        expected_currency := override_row.currency;
        expected_input := override_row.input_minor_per_token;
        expected_output := override_row.output_minor_per_token;
        expected_cached_input := override_row.cached_input_minor_per_token;
        expected_reasoning := override_row.reasoning_minor_per_token;
        expected_other := override_row.other_minor_per_token;
    END IF;

    IF expected_digest IS NULL
       OR expected_digest IS DISTINCT FROM NEW.catalog_digest
       OR expected_deployment_id IS DISTINCT FROM NEW.catalog_deployment_id
       OR expected_price_id IS DISTINCT FROM NEW.catalog_price_id
       OR expected_deployment IS DISTINCT FROM NEW.deployment
       OR expected_model IS DISTINCT FROM NEW.model
       OR expected_operation IS DISTINCT FROM NEW.catalog_operation
       OR expected_family IS DISTINCT FROM NEW.catalog_family
       OR expected_source IS DISTINCT FROM NEW.catalog_price_source
       OR expected_source_version IS DISTINCT FROM NEW.price_version
       OR expected_confidence IS DISTINCT FROM NEW.pricing_confidence
       OR expected_currency IS DISTINCT FROM NEW.currency
       OR expected_input IS DISTINCT FROM NEW.input_price_minor
       OR expected_output IS DISTINCT FROM NEW.output_price_minor
       OR expected_cached_input IS DISTINCT FROM NEW.cached_input_price_minor
       OR expected_reasoning IS DISTINCT FROM NEW.reasoning_price_minor
       OR expected_other IS DISTINCT FROM NEW.other_price_minor
       OR expected_image IS DISTINCT FROM NEW.image_price_minor
       OR expected_audio_input IS DISTINCT FROM NEW.audio_input_price_minor
       OR expected_audio_output IS DISTINCT FROM NEW.audio_output_price_minor
       OR expected_second IS DISTINCT FROM NEW.second_price_minor
       OR expected_character IS DISTINCT FROM NEW.character_price_minor
    THEN
        RAISE EXCEPTION 'catalog reservation provenance does not match catalog rows';
    END IF;
    RETURN NEW;
END;
$$;

-- As 0062 set it: the check reads the catalog as the application role.
ALTER FUNCTION gateway.validate_accounting_reservation_catalog_provenance()
    SECURITY DEFINER SET search_path = pg_catalog, pg_temp;
