-- An alias's default batch route (Phase 7, D-021): a batch line whose
-- alias has no `chat_batch` or `embeddings_batch` route of its own goes to
-- the deployments of the alias's single route (`chat` or `embeddings`)
-- that have a batch capability and a batch price in the release, under
-- that route's id, weight and priority. A deployment without both is left
-- out, and an alias none of whose deployments has them, or whose batch
-- prices are in more than one currency, still has no batch route (its
-- lines run emulated where the organization allows it). A declared batch
-- route always wins. Stored releases are not rewritten.
SET LOCAL lock_timeout = '3s';

-- A release's routes as it serves them: those it declares, and the batch
-- routes its aliases default to. A defaulted route keeps its single
-- route's id; its operation, capability and price are the batch ones.
CREATE FUNCTION gateway.catalog_served_routes(p_organization UUID, p_release UUID)
RETURNS TABLE (id UUID, alias TEXT, operation TEXT, deployment_id UUID,
               capability_id UUID, price_id UUID, weight INTEGER, priority INTEGER)
LANGUAGE sql STABLE AS $$
    WITH defaulted AS (
        SELECT x.id, x.alias, b.operation, x.deployment_id, bc.id AS capability_id,
               bp.id AS price_id, x.weight, x.priority, bp.currency
        FROM gateway.catalog_route x
        JOIN (VALUES ('chat', 'chat_batch'), ('embeddings', 'embeddings_batch'))
            AS b (single, operation) ON b.single = x.operation
        JOIN gateway.catalog_capability bc
          ON bc.organization_id = x.organization_id AND bc.release_id = x.release_id
         AND bc.deployment_id = x.deployment_id AND bc.operation = b.operation
        JOIN gateway.catalog_price bp
          ON bp.organization_id = x.organization_id AND bp.release_id = x.release_id
         AND bp.deployment_id = x.deployment_id AND bp.operation = b.operation
        WHERE x.organization_id = p_organization AND x.release_id = p_release
          AND NOT EXISTS (
              SELECT 1 FROM gateway.catalog_route e
              WHERE e.organization_id = x.organization_id AND e.release_id = x.release_id
                AND e.alias = x.alias AND e.operation = b.operation)
    )
    SELECT x.id, x.alias, x.operation, x.deployment_id, x.capability_id, x.price_id,
           x.weight, x.priority
    FROM gateway.catalog_route x
    WHERE x.organization_id = p_organization AND x.release_id = p_release
    UNION ALL
    -- A route's deployments share one currency, as a declared route's must:
    -- an alias whose batch prices are in several has no default.
    SELECT d.id, d.alias, d.operation, d.deployment_id, d.capability_id, d.price_id,
           d.weight, d.priority
    FROM defaulted d
    WHERE NOT EXISTS (
        SELECT 1 FROM defaulted o
        WHERE o.alias = d.alias AND o.operation = d.operation AND o.currency <> d.currency)
$$;

-- Configuration versions carry the served routes to data planes. A
-- document with no defaulted route is unchanged and keeps its digest.
-- Otherwise as in 0172.
CREATE OR REPLACE FUNCTION gateway.publish_config_version(organization UUID)
RETURNS UUID LANGUAGE plpgsql AS $$
DECLARE
    active UUID;
    doc JSONB;
    doc_digest BYTEA;
    newest_id UUID;
    newest_digest BYTEA;
    created UUID;
    policy_providers TEXT[];
    policy_locations TEXT[];
BEGIN
    -- Taken before the inputs are read and held until commit: concurrent
    -- publishers then build their documents one after another, each seeing
    -- the changes committed before it, and number their entries in commit
    -- order.
    PERFORM pg_advisory_xact_lock(hashtextextended('config:feed', 0));

    SELECT release_id INTO active
    FROM gateway.catalog_active_release WHERE organization_id = organization;
    SELECT p.providers, p.locations INTO policy_providers, policy_locations
    FROM gateway.routing_policy p WHERE p.organization_id = organization;

    doc := jsonb_build_object(
        'schema', 1,
        'release', (
            SELECT jsonb_build_object('id', r.id, 'digest', encode(r.digest, 'hex'))
            FROM gateway.catalog_release r
            WHERE r.organization_id = organization AND r.id = active
        ),
        'routes', COALESCE((
            SELECT jsonb_agg((jsonb_build_object(
                'route_id', r.id,
                'alias', r.alias,
                'operation', r.operation,
                'deployment_id', d.id,
                'deployment', d.name,
                'model', d.model,
                'adapter_instance_key', d.adapter_instance_key,
                'family', p.family,
                'price', jsonb_build_object(
                    'id', pr.id,
                    'input_minor_per_token', pr.input_minor_per_token,
                    'output_minor_per_token', pr.output_minor_per_token,
                    'cached_input_minor_per_token', pr.cached_input_minor_per_token,
                    'reasoning_minor_per_token', pr.reasoning_minor_per_token,
                    'other_minor_per_token', pr.other_minor_per_token,
                    'currency', pr.currency::TEXT,
                    'source', pr.source,
                    'source_version', pr.source_version,
                    'confidence', pr.confidence
                ) || CASE WHEN pr.image_prices IS NOT NULL
                          THEN jsonb_build_object('image_prices', pr.image_prices)
                          ELSE '{}'::JSONB END
                  || CASE WHEN pr.audio_input_minor_per_token <> 0
                          THEN jsonb_build_object('audio_input_minor_per_token',
                                                  pr.audio_input_minor_per_token)
                          ELSE '{}'::JSONB END
                  || CASE WHEN pr.audio_output_minor_per_token <> 0
                          THEN jsonb_build_object('audio_output_minor_per_token',
                                                  pr.audio_output_minor_per_token)
                          ELSE '{}'::JSONB END
                  || CASE WHEN pr.minor_per_second <> 0
                          THEN jsonb_build_object('minor_per_second', pr.minor_per_second)
                          ELSE '{}'::JSONB END
                  || CASE WHEN pr.minor_per_character <> 0
                          THEN jsonb_build_object('minor_per_character', pr.minor_per_character)
                          ELSE '{}'::JSONB END,
                'capability', jsonb_build_object(
                    'max_input_bytes', c.max_input_bytes,
                    'max_output_tokens', c.max_output_tokens,
                    'max_tokens_per_byte', c.max_tokens_per_byte,
                    'tokenizer', c.tokenizer,
                    'reservation_ttl_seconds', c.reservation_ttl_seconds,
                    'chat_input_count_mode', c.chat_input_count_mode
                ) || CASE WHEN c.reasoning_allowance_tokens > 0
                          THEN jsonb_build_object('reasoning_allowance_tokens',
                                                  c.reasoning_allowance_tokens)
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.tools THEN jsonb_build_object('tools', true)
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.images THEN jsonb_build_object('images', true)
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.structured_output
                          THEN jsonb_build_object('structured_output', true)
                          ELSE '{}'::JSONB END
                  || CASE WHEN cardinality(c.reasoning_efforts) > 0
                          THEN jsonb_build_object('reasoning_efforts',
                                                  to_jsonb(c.reasoning_efforts))
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.image_options IS NOT NULL
                          THEN jsonb_build_object('image_options', c.image_options)
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.audio_input THEN jsonb_build_object('audio_input', true)
                          ELSE '{}'::JSONB END
                  || CASE WHEN c.realtime_session_seconds IS NOT NULL
                          THEN jsonb_build_object('realtime', jsonb_build_object(
                                   'max_session_seconds', c.realtime_session_seconds,
                                   'max_input_tokens', c.realtime_input_tokens))
                          ELSE '{}'::JSONB END
            ) || CASE WHEN r.weight <> 1 THEN jsonb_build_object('weight', r.weight)
                      ELSE '{}'::JSONB END
              || CASE WHEN r.priority <> 1 THEN jsonb_build_object('priority', r.priority)
                      ELSE '{}'::JSONB END
              || CASE WHEN policy_locations IS NOT NULL AND d.location IS NOT NULL
                      THEN jsonb_build_object('location', d.location)
                      ELSE '{}'::JSONB END
            ) ORDER BY r.alias, r.operation, r.id)
            FROM gateway.catalog_served_routes(organization, active) r
            JOIN gateway.catalog_deployment d
              ON d.organization_id = organization AND d.release_id = active
             AND d.id = r.deployment_id
            JOIN gateway.catalog_provider_account p
              ON p.organization_id = d.organization_id AND p.release_id = d.release_id
             AND p.id = d.provider_account_id AND p.adapter_instance_key = d.adapter_instance_key
            JOIN gateway.catalog_capability c
              ON c.organization_id = organization AND c.release_id = active
             AND c.id = r.capability_id AND c.deployment_id = r.deployment_id
             AND c.operation = r.operation
            JOIN gateway.catalog_price pr
              ON pr.organization_id = organization AND pr.release_id = active
             AND pr.id = r.price_id AND pr.deployment_id = r.deployment_id
             AND pr.operation = r.operation
        ), '[]'::JSONB),
        -- Windows are evaluated when a request is routed, so an override
        -- that starts or ends needs no new version.
        'overrides', COALESCE((
            SELECT jsonb_agg(jsonb_build_object(
                'id', o.id,
                'deployment', o.deployment,
                'operation', o.operation,
                'input_minor_per_token', o.input_minor_per_token,
                'output_minor_per_token', o.output_minor_per_token,
                'cached_input_minor_per_token', o.cached_input_minor_per_token,
                'reasoning_minor_per_token', o.reasoning_minor_per_token,
                'other_minor_per_token', o.other_minor_per_token,
                'currency', o.currency::TEXT,
                'confidence', o.confidence,
                'version', o.version,
                'effective_from', gateway.config_timestamp(o.effective_from),
                'effective_until', gateway.config_timestamp(o.effective_until),
                'created_at', gateway.config_timestamp(o.created_at)
            ) ORDER BY o.deployment, o.operation, o.effective_from, o.created_at, o.id)
            FROM gateway.catalog_price_override o
            WHERE o.organization_id = organization AND o.revoked_at IS NULL
              AND (o.effective_until IS NULL OR o.effective_until > now())
        ), '[]'::JSONB)
    ) || CASE WHEN policy_providers IS NULL AND policy_locations IS NULL THEN '{}'::JSONB
              ELSE jsonb_build_object('routing_policy',
                       jsonb_strip_nulls(jsonb_build_object(
                           'providers', to_jsonb(policy_providers),
                           'locations', to_jsonb(policy_locations))))
         END;
    doc_digest := sha256(convert_to(doc::TEXT, 'UTF8'));

    SELECT v.id, v.digest INTO newest_id, newest_digest
    FROM gateway.config_feed f
    JOIN gateway.config_version v ON v.organization_id = f.organization_id AND v.id = f.version_id
    WHERE f.organization_id = organization AND f.kind = 'version'
    ORDER BY f.sequence DESC LIMIT 1;
    IF newest_digest = doc_digest THEN
        RETURN newest_id;
    END IF;

    created := gen_random_uuid();
    INSERT INTO gateway.config_version (id, organization_id, digest, document, release_id)
    VALUES (created, organization, doc_digest, doc, active);
    INSERT INTO gateway.config_feed (entry_id, organization_id, kind, version_id)
    VALUES (gen_random_uuid(), organization, 'version', created);
    RETURN created;
END;
$$;

-- A reservation or trace on a defaulted route names its single route's id
-- with the batch operation, deployment and price; the checks read the
-- served route of that id and operation. Otherwise as in 0166 and 0041.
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
      FROM gateway.catalog_served_routes(NEW.organization_id, NEW.catalog_release_id) r
      JOIN gateway.catalog_release cr
        ON cr.organization_id = NEW.organization_id
       AND cr.id = NEW.catalog_release_id
      JOIN gateway.catalog_deployment d
        ON d.organization_id = NEW.organization_id
       AND d.release_id = NEW.catalog_release_id
       AND d.id = r.deployment_id
      JOIN gateway.catalog_provider_account p
        ON p.organization_id = d.organization_id
       AND p.release_id = d.release_id
       AND p.id = d.provider_account_id
       AND p.adapter_instance_key = d.adapter_instance_key
      JOIN gateway.catalog_price pr
        ON pr.organization_id = NEW.organization_id
       AND pr.release_id = NEW.catalog_release_id
       AND pr.id = r.price_id
      WHERE r.id = NEW.catalog_route_id
        AND r.operation = NEW.catalog_operation;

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

CREATE OR REPLACE FUNCTION gateway.validate_inference_trace_catalog_provenance()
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
    override_row gateway.catalog_price_override;
BEGIN
    IF NEW.catalog_release_id IS NULL THEN
        RETURN NEW;
    END IF;

    SELECT cr.digest, r.deployment_id, r.price_id, d.name, d.model, r.operation,
           p.family, pr.source, pr.source_version, pr.confidence, pr.currency
      INTO expected_digest, expected_deployment_id, expected_price_id,
           expected_deployment, expected_model, expected_operation,
           expected_family, expected_source, expected_source_version,
           expected_confidence, expected_currency
      FROM gateway.catalog_served_routes(NEW.organization_id, NEW.catalog_release_id) r
      JOIN gateway.catalog_release cr
        ON cr.organization_id = NEW.organization_id
       AND cr.id = NEW.catalog_release_id
      JOIN gateway.catalog_deployment d
        ON d.organization_id = NEW.organization_id
       AND d.release_id = NEW.catalog_release_id
       AND d.id = r.deployment_id
      JOIN gateway.catalog_provider_account p
        ON p.organization_id = d.organization_id
       AND p.release_id = d.release_id
       AND p.id = d.provider_account_id
       AND p.adapter_instance_key = d.adapter_instance_key
      JOIN gateway.catalog_price pr
        ON pr.organization_id = NEW.organization_id
       AND pr.release_id = NEW.catalog_release_id
       AND pr.id = r.price_id
      WHERE r.id = NEW.catalog_route_id
        AND r.operation = NEW.catalog_operation;

    IF NEW.catalog_price_override_id IS NOT NULL THEN
        override_row := gateway.catalog_price_override_for(
            NEW.organization_id, NEW.catalog_price_override_id, expected_deployment,
            expected_operation, expected_family);
        IF override_row.id IS NULL THEN
            RAISE EXCEPTION 'catalog trace provenance does not match catalog rows';
        END IF;
        expected_source := 'override';
        expected_source_version := override_row.version;
        expected_confidence := override_row.confidence;
        expected_currency := override_row.currency;
    END IF;

    IF expected_digest IS NULL
       OR expected_digest IS DISTINCT FROM NEW.catalog_digest
       OR expected_deployment_id IS DISTINCT FROM NEW.catalog_deployment_id
       OR expected_price_id IS DISTINCT FROM NEW.catalog_price_id
       OR expected_model IS DISTINCT FROM NEW.model
       OR expected_operation IS DISTINCT FROM NEW.catalog_operation
       OR expected_family IS DISTINCT FROM NEW.catalog_family
       OR expected_source IS DISTINCT FROM NEW.catalog_price_source
       OR expected_source_version IS DISTINCT FROM NEW.price_version
       OR expected_confidence IS DISTINCT FROM NEW.pricing_confidence
       OR expected_currency IS DISTINCT FROM NEW.currency
    THEN
        RAISE EXCEPTION 'catalog trace provenance does not match catalog rows';
    END IF;
    RETURN NEW;
END;
$$;

ALTER FUNCTION gateway.validate_inference_trace_catalog_provenance()
    SECURITY DEFINER SET search_path = pg_catalog, pg_temp;

-- The chat input count mode is the served route's capability's: a
-- defaulted route's is the batch capability's. Otherwise as in 0018.
CREATE OR REPLACE FUNCTION gateway.validate_catalog_chat_count_mode()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    expected_mode TEXT;
BEGIN
    IF NEW.catalog_release_id IS NULL THEN
        RETURN NEW;
    END IF;

    SELECT c.chat_input_count_mode
    INTO expected_mode
    FROM gateway.catalog_served_routes(NEW.organization_id, NEW.catalog_release_id) r
    JOIN gateway.catalog_capability c
      ON c.organization_id = NEW.organization_id
     AND c.release_id = NEW.catalog_release_id
     AND c.id = r.capability_id
     AND c.deployment_id = r.deployment_id
     AND c.operation = r.operation
    WHERE r.id = NEW.catalog_route_id
    -- The route of the row's operation where the id has one; otherwise
    -- the id's declared route, as before: a row whose operation matches
    -- none is left to the provenance check to refuse.
    ORDER BY r.operation = NEW.catalog_operation DESC, r.operation
    LIMIT 1;

    -- Even historical rows must continue to resolve against a real,
    -- matching catalog graph. Only the provenance marker is exempted from
    -- capability equality, and only when it was already historical.
    IF expected_mode IS NULL THEN
        RAISE EXCEPTION 'catalog chat input count mode does not match capability';
    END IF;
    IF NEW.catalog_chat_input_count_mode = 'historical_unverified' THEN
        IF TG_OP = 'UPDATE'
           AND OLD.catalog_chat_input_count_mode = 'historical_unverified'
        THEN
            RETURN NEW;
        END IF;
        RAISE EXCEPTION 'historical catalog chat input count mode is persistence-only';
    END IF;
    IF expected_mode IS DISTINCT FROM NEW.catalog_chat_input_count_mode THEN
        RAISE EXCEPTION 'catalog chat input count mode does not match capability';
    END IF;
    RETURN NEW;
END;
$$;

ALTER FUNCTION gateway.validate_catalog_chat_count_mode()
    SECURITY DEFINER SET search_path = pg_catalog, pg_temp;

-- An organization whose release defaults a batch route serves it now;
-- no other organization gets a new version.
SELECT gateway.publish_config_version(a.organization_id)
FROM gateway.catalog_active_release a
ORDER BY a.organization_id;
