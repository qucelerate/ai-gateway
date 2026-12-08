-- Semantic caching (Phase 16, D-045): an organization's cache policy, the
-- answers it caches, and the hits they serve.
--
-- Nothing here is ever deleted by the gateway: an entry that expires, is
-- invalidated, is marked wrong or loses its alias to a policy change is
-- marked deleted with a reason, and its sealed answer and key are cleared
-- in the same statement, so what was cached is unreadable from then on
-- while the row (who, when, how often it answered) stays. A deleted
-- organization takes its rows with it.

-- The policy (D-045), one per organization, replaced whole and versioned
-- like the trace policy. `aliases` is the list of opted-in aliases with
-- their settings; the application checks its shape.
CREATE TABLE gateway.organization_cache_policy (
    organization_id UUID PRIMARY KEY
        REFERENCES gateway.organization (id) ON DELETE CASCADE,
    -- The versioned admin resource id; stable per organization.
    id UUID NOT NULL UNIQUE,
    enabled BOOLEAN NOT NULL DEFAULT false,
    embedding_alias TEXT CHECK (length(embedding_alias) BETWEEN 1 AND 255),
    aliases JSONB NOT NULL DEFAULT '[]'::JSONB CHECK (jsonb_typeof(aliases) = 'array'),
    updated_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- One cached answer. `partition` is the scope it is shared in (the
-- organization, one service account, or one end user of one); the
-- digests are keyed HMACs of the request (`exact_key`) and of the request
-- without its last user message (`prefix_key`), never the prompt.
-- `embedding` is the last user message's vector, for semantic aliases.
-- `sealed_content` is the answer, AES-256-GCM under `sealed_key`, which
-- the credential keyring sealed (`key_id`).
CREATE TABLE gateway.semantic_cache_entry (
    id UUID PRIMARY KEY,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    alias TEXT NOT NULL CHECK (length(alias) BETWEEN 1 AND 255),
    release_id UUID NOT NULL,
    partition TEXT NOT NULL CHECK (length(partition) BETWEEN 1 AND 600),
    exact_key BYTEA NOT NULL CHECK (length(exact_key) = 32),
    prefix_key BYTEA NOT NULL CHECK (length(prefix_key) = 32),
    embedding_alias TEXT CHECK (length(embedding_alias) BETWEEN 1 AND 255),
    embedding REAL[] CHECK (embedding IS NULL OR cardinality(embedding) BETWEEN 1 AND 16384),
    sealed_content BYTEA,
    key_id TEXT,
    sealed_key BYTEA,
    content_bytes INTEGER NOT NULL CHECK (content_bytes >= 0),
    service_account_id UUID,
    -- The request id (correlation id) of the request whose answer this is.
    source_request_id UUID NOT NULL,
    hits BIGINT NOT NULL DEFAULT 0 CHECK (hits >= 0),
    last_hit_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMPTZ NOT NULL,
    deleted_at TIMESTAMPTZ,
    deleted_reason TEXT CHECK (deleted_reason IN
        ('expired', 'invalidated', 'marked_wrong', 'policy')),
    deleted_by UUID REFERENCES gateway.user_account (id) ON DELETE SET NULL,
    CONSTRAINT semantic_cache_entry_expiry_ck CHECK (expires_at > created_at),
    CONSTRAINT semantic_cache_entry_embedding_ck
        CHECK ((embedding IS NULL) = (embedding_alias IS NULL)),
    -- Live entries hold their sealed answer; deleted ones never do.
    CONSTRAINT semantic_cache_entry_content_ck CHECK (
        (deleted_at IS NULL AND deleted_reason IS NULL
         AND sealed_content IS NOT NULL AND key_id IS NOT NULL AND sealed_key IS NOT NULL)
        OR (deleted_at IS NOT NULL AND deleted_reason IS NOT NULL
            AND sealed_content IS NULL AND key_id IS NULL AND sealed_key IS NULL)
    )
);

-- Exact lookups, and the newest candidates of one prefix for semantic ones.
CREATE INDEX semantic_cache_entry_exact_idx
    ON gateway.semantic_cache_entry (organization_id, alias, partition, exact_key)
    WHERE deleted_at IS NULL;
CREATE INDEX semantic_cache_entry_prefix_idx
    ON gateway.semantic_cache_entry
       (organization_id, alias, partition, prefix_key, created_at DESC)
    WHERE deleted_at IS NULL AND embedding IS NOT NULL;
-- The console's list, and the worker's expiry sweep.
CREATE INDEX semantic_cache_entry_listed_idx
    ON gateway.semantic_cache_entry (organization_id, created_at DESC, id DESC);
CREATE INDEX semantic_cache_entry_expiry_idx
    ON gateway.semantic_cache_entry (expires_at)
    WHERE deleted_at IS NULL;

-- A request answered from the cache (D-045), written in the commit that
-- settles it at zero: which entry answered, how it matched, and what the
-- answer first cost in tokens. Append-only, but purged with its trace when
-- the organization's retention period removes the trace (as trace content
-- is).
CREATE TABLE gateway.semantic_cache_hit (
    trace_id UUID PRIMARY KEY
        REFERENCES gateway.inference_trace (id) ON DELETE CASCADE,
    organization_id UUID NOT NULL REFERENCES gateway.organization (id) ON DELETE CASCADE,
    reservation_id UUID NOT NULL,
    entry_id UUID NOT NULL REFERENCES gateway.semantic_cache_entry (id) ON DELETE CASCADE,
    match TEXT NOT NULL CHECK (match IN ('exact', 'semantic')),
    similarity REAL CHECK (similarity IS NULL OR (similarity >= -1 AND similarity <= 1)),
    original_input_tokens BIGINT CHECK (original_input_tokens >= 0),
    original_output_tokens BIGINT CHECK (original_output_tokens >= 0),
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT semantic_cache_hit_similarity_ck
        CHECK ((match = 'semantic') = (similarity IS NOT NULL))
);
CREATE INDEX semantic_cache_hit_entry_idx
    ON gateway.semantic_cache_hit (entry_id);
CREATE INDEX semantic_cache_hit_recorded_idx
    ON gateway.semantic_cache_hit (organization_id, recorded_at DESC);

CREATE OR REPLACE FUNCTION gateway.prevent_semantic_cache_hit_change()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' AND pg_trigger_depth() > 1 THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'semantic cache hits are append-only';
END
$$;
CREATE TRIGGER semantic_cache_hit_immutable
    BEFORE UPDATE OR DELETE ON gateway.semantic_cache_hit
    FOR EACH ROW EXECUTE FUNCTION gateway.prevent_semantic_cache_hit_change();

-- New admin resource and audit target types: the policy, and the entries
-- invalidated or marked wrong as one resource. The lists are extended in
-- place rather than restated, so a type another migration added is kept.
DO $$
DECLARE
    added CONSTANT TEXT := ', ''cache_policy''::text, ''cache_entries''::text]';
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
