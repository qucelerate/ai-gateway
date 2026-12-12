-- Bedrock's OpenAI-compatible endpoint, Mantle, is a provider family of its
-- own (#618): `bedrock-mantle`, with the same AWS credentials as `bedrock`.
-- Every table that names a family accepts it.

ALTER TABLE gateway.catalog_provider_account DROP CONSTRAINT catalog_provider_account_family_check;
ALTER TABLE gateway.catalog_provider_account ADD CONSTRAINT catalog_provider_account_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle']));

ALTER TABLE gateway.provider_credential DROP CONSTRAINT provider_credential_family_check;
ALTER TABLE gateway.provider_credential ADD CONSTRAINT provider_credential_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle', 'mcp']));

ALTER TABLE gateway.catalog_sync_job DROP CONSTRAINT catalog_sync_job_family_check;
ALTER TABLE gateway.catalog_sync_job ADD CONSTRAINT catalog_sync_job_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle']));

ALTER TABLE gateway.catalog_discovered_model DROP CONSTRAINT catalog_discovered_model_family_check;
ALTER TABLE gateway.catalog_discovered_model ADD CONSTRAINT catalog_discovered_model_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle']));

ALTER TABLE gateway.price_source DROP CONSTRAINT price_source_family_check;
ALTER TABLE gateway.price_source ADD CONSTRAINT price_source_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle']));

ALTER TABLE gateway.catalog_model_evidence DROP CONSTRAINT catalog_model_evidence_family_check;
ALTER TABLE gateway.catalog_model_evidence ADD CONSTRAINT catalog_model_evidence_family_check
    CHECK (family = ANY (ARRAY['openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai', 'azure-ai-foundry', 'openai-compatible', 'bedrock-mantle']));
