-- Gemini and Amazon voice (Phase 14 milestone 5). The family guard
-- (otherwise as in 0168) now admits:
-- * realtime on Gemini (Live) and Bedrock (Nova Sonic): adapters
--   translate OpenAI's Realtime events (D-039);
-- * transcription and speech on Gemini and Bedrock (Amazon Transcribe and
--   Polly through the AWS connection), and audio in chat on Bedrock
--   (Converse's audio block, Nova 2 Omni) (D-038). Which Bedrock models
--   serve which audio operation is the catalog's check
--   (`domain::aws_audio`).
-- Only the guard function changes: no table is touched and stored
-- releases keep their digests. A later migration that redefines it must
-- start from this one.
SET LOCAL lock_timeout = '3s';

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
       AND family_name NOT IN ('openai', 'azure-openai', 'gemini', 'bedrock') THEN
        RAISE EXCEPTION '% transcription is unsupported', family_name;
    END IF;
    IF NEW.operation = 'speech'
       AND family_name NOT IN ('openai', 'azure-openai', 'gemini', 'bedrock') THEN
        RAISE EXCEPTION '% speech is unsupported', family_name;
    END IF;
    IF NEW.operation = 'realtime'
       AND family_name NOT IN ('openai', 'azure-openai', 'gemini', 'bedrock') THEN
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
        IF NEW.audio_input AND family_name = 'anthropic' THEN
            RAISE EXCEPTION '% audio input is unsupported', family_name;
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
