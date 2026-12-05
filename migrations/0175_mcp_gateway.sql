-- The MCP gateway, milestone 1 (Phase 15, D-043): an `mcp` API key scope,
-- MCP servers in catalog releases, their credentials in the provider
-- credential store, discovery snapshots and approvals, the gateway's own
-- sessions, and a record of every tool call.

-- A key with `mcp` reaches the MCP gateway and nothing else.
ALTER TABLE gateway.api_key
    DROP CONSTRAINT api_key_scopes_vocabulary_ck,
    ADD CONSTRAINT api_key_scopes_vocabulary_ck CHECK (
        scopes <@ ARRAY['inference', 'embeddings', 'catalog-read', 'admin-read', 'mcp']::TEXT[]
    );

-- An MCP server's secret is set like a provider's and sealed under
-- associated data of its own; `mcp` marks the row.
ALTER TABLE gateway.provider_credential
    DROP CONSTRAINT provider_credential_family_check,
    ADD CONSTRAINT provider_credential_family_check CHECK (
        family IN ('openai', 'anthropic', 'gemini', 'bedrock', 'azure-openai',
                   'azure-ai-foundry', 'openai-compatible', 'mcp')
    );

-- A release's MCP servers, sealed with the rest of its graph.
CREATE TABLE gateway.catalog_mcp_server (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL,
    release_id UUID NOT NULL,
    name TEXT NOT NULL CHECK (name ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
    auth TEXT NOT NULL CHECK (auth IN ('none', 'bearer', 'header')),
    header_name TEXT CHECK (header_name IS NULL OR length(header_name) BETWEEN 1 AND 128),
    credential TEXT CHECK (credential IS NULL OR length(credential) BETWEEN 1 AND 128),
    CONSTRAINT catalog_mcp_server_name_uq UNIQUE (organization_id, release_id, name),
    CONSTRAINT catalog_mcp_server_release_fk FOREIGN KEY (organization_id, release_id)
        REFERENCES gateway.catalog_release (organization_id, id) ON DELETE CASCADE,
    CONSTRAINT catalog_mcp_server_auth_ck CHECK (
        ((auth = 'none') = (credential IS NULL))
        AND ((auth = 'header') = (header_name IS NOT NULL))
    )
);
CREATE INDEX catalog_mcp_server_credential_idx
    ON gateway.catalog_mcp_server (organization_id, credential)
    WHERE credential IS NOT NULL;
CREATE TRIGGER catalog_mcp_server_immutable
    BEFORE UPDATE OR DELETE ON gateway.catalog_mcp_server
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_catalog_mutation();
CREATE TRIGGER catalog_mcp_server_active_insert
    BEFORE INSERT ON gateway.catalog_mcp_server
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_catalog_active_insert();

-- Snapshots, approvals and call records are never changed; a deleted
-- organization takes them with it.
CREATE OR REPLACE FUNCTION gateway.prevent_mcp_record_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' AND pg_trigger_depth() > 1 THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'MCP snapshots, approvals and call records are never changed';
END;
$$;

-- What one discovery of a server found: each tool's name, description and
-- input schema digest. A new discovery adds a row.
CREATE TABLE gateway.mcp_tool_snapshot (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    server TEXT NOT NULL CHECK (length(server) BETWEEN 1 AND 63),
    -- The URL it was discovered at: an approval applies only while the
    -- served release names the same one.
    url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
    release_id UUID NOT NULL,
    protocol_version TEXT CHECK (length(protocol_version) <= 64),
    server_info JSONB NOT NULL DEFAULT '{}'::JSONB,
    tools JSONB NOT NULL CHECK (jsonb_typeof(tools) = 'array'),
    tool_count INTEGER NOT NULL CHECK (tool_count >= 0),
    digest TEXT NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    discovered_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    discovered_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX mcp_tool_snapshot_server_idx
    ON gateway.mcp_tool_snapshot (organization_id, server, discovered_at DESC, id DESC);
CREATE TRIGGER mcp_tool_snapshot_immutable
    BEFORE UPDATE OR DELETE ON gateway.mcp_tool_snapshot
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_mcp_record_change();

-- Each approval of a snapshot; a server's latest approval is in force.
CREATE TABLE gateway.mcp_tool_approval (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    server TEXT NOT NULL CHECK (length(server) BETWEEN 1 AND 63),
    snapshot_id UUID NOT NULL REFERENCES gateway.mcp_tool_snapshot (id) ON DELETE CASCADE,
    approved_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    approved_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX mcp_tool_approval_server_idx
    ON gateway.mcp_tool_approval (organization_id, server, approved_at DESC, id DESC);
CREATE TRIGGER mcp_tool_approval_immutable
    BEFORE UPDATE OR DELETE ON gateway.mcp_tool_approval
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_mcp_record_change();

-- The gateway's own MCP sessions: its session id (by digest only), the
-- upstream's, and the key that opened it, so any replica serves it. Ended
-- sessions are kept with why they ended.
CREATE TABLE gateway.mcp_session (
    id UUID PRIMARY KEY,
    token_digest BYTEA NOT NULL UNIQUE CHECK (octet_length(token_digest) = 32),
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    service_account_id UUID NOT NULL,
    api_key_id UUID NOT NULL,
    server TEXT NOT NULL CHECK (length(server) BETWEEN 1 AND 63),
    -- The server's URL when the session opened: a release that moves the
    -- server elsewhere ends the session's use, so its upstream session id
    -- never reaches another host.
    url TEXT NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
    upstream_session_id TEXT CHECK (length(upstream_session_id) BETWEEN 1 AND 1024),
    -- Approved tools this session's listings showed with another schema.
    drifted_tools TEXT[] NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    ended_at TIMESTAMPTZ,
    end_reason TEXT CHECK (end_reason IN ('deleted', 'expired', 'upstream_ended')),
    CONSTRAINT mcp_session_end_ck CHECK ((ended_at IS NULL) = (end_reason IS NULL))
);
CREATE INDEX mcp_session_open_idx
    ON gateway.mcp_session (organization_id, last_used_at)
    WHERE ended_at IS NULL;

-- Every `tools/call`, without arguments or results.
CREATE TABLE gateway.mcp_tool_call (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    service_account_id UUID NOT NULL,
    team_id UUID,
    api_key_id UUID,
    end_user TEXT CHECK (length(end_user) BETWEEN 1 AND 256),
    session_id UUID,
    server TEXT NOT NULL CHECK (length(server) BETWEEN 1 AND 63),
    tool TEXT NOT NULL CHECK (length(tool) <= 256),
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 128),
    started_at TIMESTAMPTZ NOT NULL,
    latency_ms BIGINT NOT NULL CHECK (latency_ms >= 0),
    outcome TEXT NOT NULL
        CHECK (outcome IN ('ok', 'tool_error', 'refused', 'upstream_failure', 'timeout')),
    error_code TEXT CHECK (length(error_code) BETWEEN 1 AND 128)
);
CREATE INDEX mcp_tool_call_started_idx
    ON gateway.mcp_tool_call (organization_id, started_at DESC);
CREATE TRIGGER mcp_tool_call_immutable
    BEFORE UPDATE OR DELETE ON gateway.mcp_tool_call
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_mcp_record_change();

-- A new admin resource and audit target type: discovery and approval of a
-- server's tools. The lists are extended in place rather than restated, so
-- a type another migration added is kept.
DO $$
DECLARE
    added CONSTANT TEXT := ', ''mcp_server''::text]';
    def TEXT;
BEGIN
    SELECT pg_get_constraintdef(oid) INTO STRICT def FROM pg_constraint
    WHERE conname = 'audit_event_entity_type_ck'
      AND conrelid = 'gateway.audit_event'::regclass;
    def := regexp_replace(def, '\s*NOT VALID\s*$', '');
    IF def !~ '\]\)\)\)$' THEN
        RAISE EXCEPTION 'unexpected audit_event_entity_type_ck: %', def;
    END IF;
    def := regexp_replace(def, '\]\)\)\)$', added || ')))');
    EXECUTE 'ALTER TABLE gateway.audit_event DROP CONSTRAINT audit_event_entity_type_ck, '
        || 'ADD CONSTRAINT audit_event_entity_type_ck ' || def || ' NOT VALID';

    SELECT pg_get_constraintdef(oid) INTO STRICT def FROM pg_constraint
    WHERE conname = 'admin_resource_version_type_ck'
      AND conrelid = 'gateway.admin_resource_version'::regclass;
    def := regexp_replace(def, '\s*NOT VALID\s*$', '');
    IF def !~ '\]\)\)\)$' THEN
        RAISE EXCEPTION 'unexpected admin_resource_version_type_ck: %', def;
    END IF;
    def := regexp_replace(def, '\]\)\)\)$', added || ')))');
    EXECUTE 'ALTER TABLE gateway.admin_resource_version '
        || 'DROP CONSTRAINT admin_resource_version_type_ck, '
        || 'ADD CONSTRAINT admin_resource_version_type_ck ' || def;
END
$$;
