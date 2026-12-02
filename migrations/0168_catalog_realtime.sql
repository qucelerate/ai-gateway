-- Realtime voice (D-039, Phase 14 milestone 4): a catalog operation of its
-- own, `realtime` (OpenAI and Azure OpenAI only), with no batch operation;
-- a realtime capability's session limits (the longest session, and the
-- input bound each response is held at); and the audio token prices on it.
--
-- Catalog tables only, none of them busy: the reservation's columns and the
-- client secret table are 0169's. Stored releases are not rewritten and
-- keep their digests.
SET LOCAL lock_timeout = '3s';

ALTER TABLE gateway.catalog_capability
    DROP CONSTRAINT catalog_capability_operation_check,
    ADD CONSTRAINT catalog_capability_operation_check CHECK (
        operation IN ('chat', 'chat_stream', 'embeddings', 'chat_batch', 'embeddings_batch',
                      'image_generation', 'transcription', 'speech', 'realtime'));

ALTER TABLE gateway.catalog_price
    DROP CONSTRAINT catalog_price_operation_check,
    ADD CONSTRAINT catalog_price_operation_check CHECK (
        operation IN ('chat', 'chat_stream', 'embeddings', 'chat_batch', 'embeddings_batch',
                      'image_generation', 'transcription', 'speech', 'realtime'));

ALTER TABLE gateway.catalog_route
    DROP CONSTRAINT catalog_route_operation_check,
    ADD CONSTRAINT catalog_route_operation_check CHECK (
        operation IN ('chat', 'chat_stream', 'embeddings', 'chat_batch', 'embeddings_batch',
                      'image_generation', 'transcription', 'speech', 'realtime'));

ALTER TABLE gateway.catalog_price_override
    DROP CONSTRAINT catalog_price_override_operation_check,
    ADD CONSTRAINT catalog_price_override_operation_check CHECK (
        operation IN ('chat', 'chat_stream', 'embeddings', 'chat_batch', 'embeddings_batch',
                      'image_generation', 'transcription', 'speech', 'realtime'));

-- Discovery and deployable-model listing may name the operation; auto-offer
-- never offers it (an admin sets its audio prices).
ALTER TABLE gateway.catalog_discovered_model
    DROP CONSTRAINT catalog_discovered_model_operations_ck,
    ADD CONSTRAINT catalog_discovered_model_operations_ck CHECK (
        operations IS NULL
        OR (cardinality(operations) BETWEEN 1 AND 9
            AND operations <@ ARRAY['chat', 'chat_stream', 'embeddings', 'chat_batch',
                                    'embeddings_batch', 'image_generation',
                                    'transcription', 'speech', 'realtime']::text[])
    );
ALTER TABLE gateway.catalog_deployable_model
    DROP CONSTRAINT catalog_deployable_model_operations_check,
    ADD CONSTRAINT catalog_deployable_model_operations_check CHECK (
        operations IS NULL
        OR (cardinality(operations) BETWEEN 1 AND 7
            AND operations <@ ARRAY['chat', 'chat_stream', 'embeddings',
                                    'image_generation', 'transcription', 'speech', 'realtime']::text[])
    );

-- A model master record may be a realtime model.
ALTER TABLE gateway.model_master
    DROP CONSTRAINT model_master_modality_check,
    ADD CONSTRAINT model_master_modality_check CHECK (
        modality IN ('chat', 'embeddings', 'image_generation', 'transcription', 'speech', 'realtime'));

-- A realtime session may call function tools, as chat may.
ALTER TABLE gateway.catalog_capability
    DROP CONSTRAINT catalog_capability_tools_ck,
    ADD CONSTRAINT catalog_capability_tools_ck
        CHECK (NOT tools OR operation IN ('chat', 'chat_stream', 'chat_batch', 'realtime'));

-- A realtime capability's limits, both set or neither, and only on a
-- realtime capability: the longest session in seconds (the gateway closes
-- it then), and the most input tokens one response is held at. Unset, the
-- gateway's defaults (1800 s, 32768 tokens) apply.
ALTER TABLE gateway.catalog_capability
    ADD COLUMN realtime_session_seconds INTEGER,
    ADD COLUMN realtime_input_tokens INTEGER,
    ADD CONSTRAINT catalog_capability_realtime_ck CHECK (
        (realtime_session_seconds IS NULL AND realtime_input_tokens IS NULL)
        OR (operation = 'realtime'
            AND realtime_session_seconds BETWEEN 1 AND 3600
            AND realtime_input_tokens BETWEEN 1 AND 2000000));

-- A realtime response hears and speaks audio, each at its own token price.
ALTER TABLE gateway.catalog_price
    DROP CONSTRAINT catalog_price_audio_input_ck,
    ADD CONSTRAINT catalog_price_audio_input_ck
        CHECK (audio_input_minor_per_token = 0
               OR (audio_input_minor_per_token > 0
                   AND operation IN ('chat', 'chat_stream', 'chat_batch', 'transcription',
                                     'realtime'))),
    DROP CONSTRAINT catalog_price_audio_output_ck,
    ADD CONSTRAINT catalog_price_audio_output_ck
        CHECK (audio_output_minor_per_token = 0
               OR (audio_output_minor_per_token > 0 AND operation IN ('speech', 'realtime')));

-- As in 0165, and realtime only where the family's adapter serves it.
CREATE OR REPLACE FUNCTION gateway.prevent_anthropic_embeddings()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE family_name TEXT;
BEGIN
    SELECT p.family INTO family_name
      FROM gateway.catalog_deployment d
      JOIN gateway.catalog_provider_account p
        ON p.organization_id=d.organization_id AND p.release_id=d.release_id
       AND p.id=d.provider_account_id
       AND p.adapter_instance_key=d.adapter_instance_key
     WHERE d.organization_id=NEW.organization_id
       AND d.release_id=NEW.release_id AND d.id=NEW.deployment_id;
    IF (family_name = 'anthropic' AND NEW.operation IN ('embeddings', 'embeddings_batch'))
       OR (family_name = 'bedrock' AND NEW.operation = 'embeddings_batch') THEN
        RAISE EXCEPTION '% embeddings capability is unsupported', family_name;
    END IF;
    IF NEW.operation = 'image_generation'
       AND family_name NOT IN ('openai', 'azure-openai', 'gemini', 'bedrock') THEN
        RAISE EXCEPTION '% image generation is unsupported', family_name;
    END IF;
    IF NEW.operation = 'transcription'
       AND family_name NOT IN ('openai', 'azure-openai') THEN
        RAISE EXCEPTION '% transcription is unsupported', family_name;
    END IF;
    IF NEW.operation = 'speech'
       AND family_name NOT IN ('openai', 'azure-openai', 'gemini') THEN
        RAISE EXCEPTION '% speech is unsupported', family_name;
    END IF;
    IF NEW.operation = 'realtime'
       AND family_name NOT IN ('openai', 'azure-openai') THEN
        RAISE EXCEPTION '% realtime is unsupported', family_name;
    END IF;
    -- Columns of one table are read only for its rows (see 0029), and
    -- PL/pgSQL does not short-circuit one condition.
    IF TG_TABLE_NAME = 'catalog_price' THEN
        IF family_name IN ('anthropic', 'bedrock') AND NEW.reasoning_minor_per_token <> 0 THEN
            RAISE EXCEPTION '% unsupported usage prices must be zero', family_name;
        END IF;
    END IF;
    IF TG_TABLE_NAME = 'catalog_capability' THEN
        IF NEW.audio_input AND family_name IN ('anthropic', 'bedrock') THEN
            RAISE EXCEPTION '% audio input is unsupported', family_name;
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

-- Configuration versions carry the realtime limits to data planes, the key
-- present only when set, so documents for catalogs without them keep their
-- digest. Otherwise as in 0165.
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
            FROM gateway.catalog_route r
            JOIN gateway.catalog_deployment d
              ON d.organization_id = r.organization_id AND d.release_id = r.release_id
             AND d.id = r.deployment_id
            JOIN gateway.catalog_provider_account p
              ON p.organization_id = d.organization_id AND p.release_id = d.release_id
             AND p.id = d.provider_account_id AND p.adapter_instance_key = d.adapter_instance_key
            JOIN gateway.catalog_capability c
              ON c.organization_id = r.organization_id AND c.release_id = r.release_id
             AND c.id = r.capability_id AND c.deployment_id = r.deployment_id
             AND c.operation = r.operation
            JOIN gateway.catalog_price pr
              ON pr.organization_id = r.organization_id AND pr.release_id = r.release_id
             AND pr.id = r.price_id AND pr.deployment_id = r.deployment_id
             AND pr.operation = r.operation
            WHERE r.organization_id = organization AND r.release_id = active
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
